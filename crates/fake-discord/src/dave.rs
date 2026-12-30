use crate::{Packet, Peer, SILENCE};
use anyhow::{Context, Result, ensure};
use davey::{DaveSession, MediaType, ProposalsOperationType};
use openmls::prelude::{tls_codec::Serialize, *};
use openmls_basic_credential::SignatureKeyPair;
use openmls_rust_crypto::OpenMlsRustCrypto;
use serde_json::json;
use std::num::NonZeroU16;

const SUITE: Ciphersuite = Ciphersuite::MLS_128_DHKEMP256_AES128GCM_SHA256_P256;

pub struct Authority {
    signer: SignatureKeyPair,
    pub channel: u64,
}

impl Authority {
    pub fn new(channel: u64) -> Result<Self> {
        Ok(Self {
            signer: SignatureKeyPair::new(SUITE.signature_algorithm())?,
            channel,
        })
    }
    pub fn external_sender(&self) -> Result<Vec<u8>> {
        let credential = BasicCredential::new(vec![0, 1, 1, 0]);
        Ok(
            ExternalSender::new(self.signer.public().into(), credential.into())
                .tls_serialize_detached()?,
        )
    }
    pub fn member(&self, id: u64) -> Result<DaveSession> {
        let mut session = DaveSession::new(NonZeroU16::MIN, id, self.channel, None)?;
        session.set_external_sender(&self.external_sender()?)?;
        Ok(session)
    }
    fn group(&self) -> GroupId {
        GroupId::from_slice(&self.channel.to_be_bytes())
    }
    pub fn add(&self, epoch: u64, user: u64, package: &[u8]) -> Result<Vec<u8>> {
        let package = validate_package(user, package)?;
        let proposal = ExternalProposal::new_add::<OpenMlsRustCrypto>(
            package,
            self.group(),
            epoch.into(),
            &self.signer,
            SenderExtensionIndex::new(0),
        )?;
        Ok(proposal.tls_serialize_detached()?)
    }
    pub fn remove(&self, epoch: u64, leaf: u32) -> Result<Vec<u8>> {
        let proposal = ExternalProposal::new_remove::<OpenMlsRustCrypto>(
            LeafNodeIndex::new(leaf),
            self.group(),
            epoch.into(),
            &self.signer,
            SenderExtensionIndex::new(0),
        )?;
        Ok(proposal.tls_serialize_detached()?)
    }

    /// The proposal is signed and valid in MLS, but its type is forbidden by DAVE.
    pub fn change_extensions(&self, epoch: u64) -> Result<Vec<u8>> {
        let proposal = ExternalProposal::new_group_context_extensions::<OpenMlsRustCrypto>(
            Extensions::empty(),
            self.group(),
            epoch.into(),
            &self.signer,
            SenderExtensionIndex::new(0),
        )?;
        Ok(proposal.tls_serialize_detached()?)
    }

    /// Forms a group of two and prepares the member to receive packets.
    /// The scenario keeps control over sending op 22.
    pub async fn prepare(
        &self,
        peer: &mut Peer,
        bot: u64,
        user: u64,
        creator: Creator,
        transition: u16,
        announce: bool,
    ) -> Result<Member> {
        let op26 = peer.wait(26).await?;
        let key = &op26.bytes[1..];
        let mut session = self.member(user)?;
        peer.binary(1, 25, &self.external_sender()?).await?;
        if announce {
            peer.json(json!({"op":11,"seq":2,"d":{"user_ids":[user.to_string()]}}))
                .await?;
        }
        let roster = [bot, user];
        match creator {
            Creator::Bot => {
                validate_package(bot, key)?;
                let add = self.add(0, user, &session.create_key_package()?)?;
                peer.binary(3, 27, &proposals(false, &[add])?).await?;
                let op28 = peer.wait(28).await?;
                let (commit, welcome) = split_commit(&op28.bytes[1..])?;
                session.process_welcome(welcome, Some(&roster))?;
                peer.transition(4, 29, transition, commit).await?;
            }
            Creator::Member => {
                let add = self.add(0, bot, key)?;
                let proposals = proposals(false, &[add])?;
                let result = session
                    .process_proposals(
                        ProposalsOperationType::APPEND,
                        &proposals[1..],
                        Some(&roster),
                    )?
                    .context("commit missing")?;
                ensure!(session.process_commit(&result.commit)?, "commit ignored");
                peer.transition(
                    4,
                    30,
                    transition,
                    &result.welcome.context("welcome missing")?,
                )
                .await?;
            }
        }
        Member::joined(session, bot)
    }
}

/// The AuthenticatedContent of a public external proposal starts
/// right after the MLS version and has no membership_tag (RFC 9420 § 12.4).
pub fn proposal_reference(proposal: &[u8]) -> Result<Vec<u8>> {
    ensure!(
        proposal.starts_with(&[0, 1, 0, 1]),
        "public proposal expected"
    );
    let provider = OpenMlsRustCrypto::default();
    let reference = openmls::ciphersuite::hash_ref::make_proposal_ref(
        &proposal[2..],
        SUITE,
        provider.crypto(),
    )?;
    Ok(reference.as_slice().to_vec())
}

pub fn validate_package(user: u64, bytes: &[u8]) -> Result<KeyPackage> {
    ensure!(bytes.len() <= 16 * 1024, "KeyPackage too large");
    let provider = OpenMlsRustCrypto::default();
    let package = KeyPackageIn::tls_deserialize_exact_bytes(bytes)?
        .validate(provider.crypto(), ProtocolVersion::Mls10)?;
    let credential = package.leaf_node().credential();
    ensure!(
        package.ciphersuite() == SUITE
            && credential.credential_type() == CredentialType::Basic
            && credential.serialized_content() == user.to_be_bytes(),
        "KeyPackage suite or identity"
    );
    Ok(package)
}

/// Body of op 27. For a revocation, each reference has its own prefix.
pub fn proposals(revoke: bool, items: &[Vec<u8>]) -> Result<Vec<u8>> {
    let mut list = Vec::new();
    for item in items {
        if revoke {
            list.extend(VLBytes::new(item.clone()).tls_serialize_detached()?);
        } else {
            list.extend(item);
        }
    }
    let mut bytes = vec![u8::from(revoke)];
    bytes.extend(VLBytes::new(list).tls_serialize_detached()?);
    Ok(bytes)
}

pub fn split_commit(body: &[u8]) -> Result<(&[u8], &[u8])> {
    ensure!(body.len() <= 2 << 20, "op 28 too large");
    let (msg, rest) = MlsMessageIn::tls_deserialize_bytes(body)?;
    let protocol = msg.try_into_protocol_message()?;
    ensure!(
        matches!(protocol, ProtocolMessage::PublicMessage(_))
            && protocol.content_type() == ContentType::Commit,
        "MLS commit expected"
    );
    Ok(body.split_at(body.len() - rest.len()))
}

impl Peer {
    pub async fn transition(&self, seq: u16, op: u8, id: u16, body: &[u8]) -> Result<()> {
        let mut bytes = id.to_be_bytes().to_vec();
        bytes.extend(body);
        self.binary(seq, op, &bytes).await
    }

    pub async fn execute(&mut self, transition: u16) -> Result<()> {
        if transition == 0 {
            return Ok(());
        }
        let ack = self.wait(23).await?.json().context("op 23")?;
        ensure!(
            ack == json!({"op":23,"d":{"transition_id":transition}}),
            "unexpected op 23"
        );
        self.json(json!({"op":22,"seq":5,"d":{"transition_id":transition}}))
            .await
    }
}

pub enum Creator {
    Bot,
    Member,
}

pub struct Member {
    pub session: DaveSession,
    bot: u64,
    epoch: u64,
    counter: u32,
}

impl Member {
    pub fn joined(mut session: DaveSession, bot: u64) -> Result<Self> {
        session.prepare_transition(0, 1)?;
        let epoch = session.epoch().context("MLS group missing")?.as_u64();
        ensure!(epoch > 0, "MLS group not established");
        Ok(Self {
            session,
            bot,
            epoch,
            counter: 0,
        })
    }

    pub fn decrypt(&mut self, packet: &mut Packet) -> Result<()> {
        if packet.opus == SILENCE {
            return Ok(());
        }
        let frame = &packet.opus;
        ensure!(
            frame.len() >= 13 && frame.ends_with(&[0xfa, 0xfa]),
            "DAVE marker missing"
        );
        let size = frame[frame.len() - 3] as usize;
        ensure!(
            (12..=16).contains(&size) && frame.len() > size,
            "invalid DAVE size"
        );
        // Frames from the old epoch may still leave the queue after the commit.
        let epoch = self.session.epoch().context("MLS group missing")?.as_u64();
        let new_epoch = epoch > self.epoch && size == 12 && frame[frame.len() - 4] == 1;
        let n = if new_epoch {
            1
        } else {
            self.counter.checked_add(1).context("DAVE frame limit")?
        };
        let mut remaining = n;
        for &byte in &frame[frame.len() - size + 8..frame.len() - 3] {
            let expected = (remaining as u8 & 127) | if remaining > 127 { 128 } else { 0 };
            ensure!(
                remaining != 0 && byte == expected,
                "discontinuous DAVE counter, expected {n}"
            );
            remaining >>= 7;
        }
        ensure!(remaining == 0, "truncated DAVE counter");
        packet.opus = self.session.decrypt(self.bot, MediaType::AUDIO, frame)?;
        if new_epoch {
            self.epoch = epoch;
        }
        self.counter = n;
        packet.dave = Some(n);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn revoke_external_add() -> Result<()> {
        let auth = Authority::new(42)?;
        let mut bot = auth.member(1)?;
        let mut guest = auth.member(2)?;
        let add = auth.add(0, 2, &guest.create_key_package()?)?;
        let reference = proposal_reference(&add)?;
        let batch = proposals(false, &[add])?;
        let commit =
            bot.process_proposals(ProposalsOperationType::APPEND, &batch[1..], Some(&[1, 2]))?;
        assert!(commit.is_some());
        let batch = proposals(true, &[reference])?;
        assert!(
            bot.process_proposals(ProposalsOperationType::REVOKE, &batch[1..], None)?
                .is_none()
        );
        Ok(())
    }

    #[test]
    fn queued_audio_then_new_epoch() -> Result<()> {
        let auth = Authority::new(42)?;
        let mut bot = auth.member(1)?;
        let mut guest = auth.member(2)?;
        let batch = proposals(false, &[auth.add(0, 2, &guest.create_key_package()?)?])?;
        let result = bot
            .process_proposals(ProposalsOperationType::APPEND, &batch[1..], Some(&[1, 2]))?
            .context("commit")?;
        guest.process_welcome(&result.welcome.context("welcome")?, Some(&[1, 2]))?;
        assert!(bot.process_commit(&result.commit)?);
        bot.prepare_transition(0, 1)?;
        let mut member = Member::joined(guest, 1)?;
        let encrypt = |sender: &mut DaveSession| -> Result<Packet> {
            Ok(Packet {
                sequence: 0,
                timestamp: 0,
                ssrc: 0,
                counter: None,
                dave: None,
                opus: sender.encrypt_opus(&crate::marker(42))?.into_owned(),
            })
        };
        let mut first = encrypt(&mut bot)?;
        let mut late = encrypt(&mut bot)?;
        member.decrypt(&mut first)?;
        let batch = proposals(
            false,
            &[auth.add(1, 3, &auth.member(3)?.create_key_package()?)?],
        )?;
        let commit = bot
            .process_proposals(
                ProposalsOperationType::APPEND,
                &batch[1..],
                Some(&[1, 2, 3]),
            )?
            .context("commit")?
            .commit;
        member.session.process_proposals(
            ProposalsOperationType::APPEND,
            &batch[1..],
            Some(&[1, 2, 3]),
        )?;
        for session in [&mut bot, &mut member.session] {
            assert!(session.process_commit(&commit)?);
            session.prepare_transition(0, 1)?;
        }
        member.decrypt(&mut late)?;
        let mut fresh = encrypt(&mut bot)?;
        let saved = fresh.opus.clone();
        member.decrypt(&mut fresh)?;
        assert_eq!(
            (first.dave, late.dave, fresh.dave),
            (Some(1), Some(2), Some(1))
        );
        assert_eq!(fresh.opus, crate::marker(42));
        fresh.opus = saved;
        assert!(member.decrypt(&mut fresh).is_err());
        Ok(())
    }
}
