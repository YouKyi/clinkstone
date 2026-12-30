use crate::{Error, Result, cadence::Key, crypto::Ratchet};
use davey::{DaveSession, ProposalsOperationType};
use openmls::prelude::{
    LeafNodeIndex, MlsGroup, MlsMessageIn, Sender, VLBytes,
    tls_codec::{DeserializeBytes, Serialize},
};
use openmls_rust_crypto::RustCrypto;
use serde_json::json;
use std::{
    collections::{HashMap, HashSet},
    num::NonZeroU16,
};
use tokio_tungstenite::tungstenite::Message;
use zeroize::Zeroizing;

pub(crate) const MAX_MEMBERS: usize = 1024;
const MAX_MLS: usize = 512 * 1024;
const MAX_EXTERNAL: usize = 4096;
const MAX_PENDING: usize = 128;
const MAX_TRANSITIONS: usize = 64;

pub(crate) enum Input {
    Description(u16),
    Prepare(u16, u16),
    Execute(u16),
    Epoch(u16),
    Binary(u8, Vec<u8>),
}
#[derive(Default)]
pub(crate) struct Output {
    pub rejected: Option<u8>,
    pub key: Option<Key>,
    pub messages: Vec<Message>,
}
impl Output {
    fn binary(&mut self, op: u8, body: &[u8]) -> Result<()> {
        if body.is_empty() || body.len() > MAX_MLS {
            return Err(Error::Protocol);
        }
        let mut bytes = Vec::with_capacity(body.len() + 1);
        bytes.push(op);
        bytes.extend_from_slice(body);
        self.messages.push(Message::binary(bytes));
        Ok(())
    }
    fn transition(&mut self, op: u8, id: u16) {
        self.messages.push(Message::text(
            json!({"op":op,"d":{"transition_id":id}}).to_string(),
        ));
    }
}

pub(crate) struct Dave {
    user: u64,
    channel: u64,
    version: u16,
    session: Option<DaveSession>,
    sender: Vec<u8>,
    pub members: HashSet<u64>,
    transitions: HashMap<u16, u16>,
    tainted: bool,
    logging: bool,
}

impl Dave {
    pub fn new(user: u64, channel: u64, logging: bool) -> Self {
        Self {
            user,
            channel,
            logging,
            version: 0,
            session: None,
            sender: vec![],
            members: HashSet::from([user]),
            transitions: HashMap::new(),
            tainted: false,
        }
    }
    pub fn identify(&mut self) {
        self.session = None;
        self.sender.clear();
        self.transitions.clear();
        self.tainted = false;
    }

    fn package(&mut self, out: &mut Output) -> Result<()> {
        let session = self.session.as_mut().ok_or(Error::Protocol)?;
        out.binary(
            26,
            &session.create_key_package().map_err(|_| Error::Protocol)?,
        )
    }

    fn init(&mut self, version: u16, out: &mut Output) -> Result<()> {
        self.tainted = false;
        self.session = None;
        self.version = version;
        if let Some(version) = NonZeroU16::new(version) {
            let mut session = DaveSession::new(version, self.user, self.channel, None)
                .map_err(|_| Error::Protocol)?;
            if !self.sender.is_empty() {
                session
                    .set_external_sender(&self.sender)
                    .map_err(|_| Error::Protocol)?;
            }
            self.session = Some(session);
            self.package(out)?;
        }
        Ok(())
    }

    fn apply(&mut self, version: u16, forget: bool, out: &mut Output) -> Result<()> {
        self.version = version;
        out.key = Some(if version == 0 {
            if forget {
                self.session = None;
            }
            Key::Off
        } else if let Some(group) = self
            .session
            .as_ref()
            .and_then(DaveSession::group)
            .filter(|g| g.epoch().as_u64() > 0)
        {
            let secret = Zeroizing::new(
                group
                    .export_secret(
                        &RustCrypto::default(),
                        "Discord Secure Frames v0",
                        &self.user.to_le_bytes(),
                        16,
                    )
                    .map_err(|_| Error::Protocol)?,
            );
            Key::Ready(Box::new(Ratchet::new(Zeroizing::new(
                secret.as_slice().try_into().map_err(|_| Error::Protocol)?,
            ))?))
        } else {
            Key::Waiting
        });
        Ok(())
    }
    fn prepare(&mut self, id: u16, version: u16, out: &mut Output) -> Result<()> {
        if id == 0 {
            return self.apply(version, false, out);
        }
        if self.transitions.len() >= MAX_TRANSITIONS && !self.transitions.contains_key(&id) {
            return Err(Error::Protocol);
        }
        self.transitions.insert(id, version);
        out.transition(23, id);
        Ok(())
    }

    fn binary(&mut self, op: u8, body: &[u8], out: &mut Output) -> Result<()> {
        if body.len() > MAX_MLS {
            return Err(Error::Protocol);
        }
        if op == 25 {
            if body.len() > MAX_EXTERNAL {
                return Err(Error::Protocol);
            }
            if self.sender == body
                || openmls::prelude::ExternalSender::tls_deserialize_exact_bytes(body).is_err()
            {
                return Ok(());
            }
            // The sender can precede op 4, even after a new IDENTIFY.
            if let Some(session) = &mut self.session
                && session.set_external_sender(body).is_err()
            {
                return Ok(());
            }
            self.sender = body.to_vec();
            self.tainted = false;
            return Ok(());
        }
        let Some(session) = self.session.as_mut() else {
            return Ok(());
        };
        let roster = Vec::from_iter(self.members.iter().copied());
        if op == 27 {
            let Some((&operation, list)) = body.split_first() else {
                return Ok(());
            };
            let kind = match operation {
                0 => ProposalsOperationType::APPEND,
                1 => ProposalsOperationType::REVOKE,
                _ => return Ok(()),
            };
            let Some(group) = session.group() else {
                return Ok(());
            };
            let before = references(group);
            if self.tainted || !bounded_list(list, operation == 1, &before) {
                return Ok(());
            }
            match session.process_proposals(kind, list, Some(&roster)) {
                Ok(Some(commit)) => {
                    let mut msg = commit.commit;
                    if let Some(w) = commit.welcome {
                        msg.extend(w);
                    }
                    out.binary(28, &msg)?;
                }
                Ok(None) => {}
                Err(_) => {
                    // DAVE-070. davey stores the adds as the batch goes. Cancel
                    // the accepted prefix before allowing another commit.
                    self.tainted = !rollback(session, &before);
                    out.rejected = Some(27);
                }
            }
        } else if matches!(op, 29 | 30) {
            let Some((id, data)) = body.split_at_checked(2) else {
                return Err(Error::Protocol);
            };
            let id = u16::from_be_bytes([id[0], id[1]]);
            let accepted = if self.tainted {
                false
            } else if op == 29 {
                match commit(session, data) {
                    Some(false) => return Ok(()),
                    Some(true) => true,
                    None => false,
                }
            } else {
                session.process_welcome(data, Some(&roster)).is_ok()
            };
            if accepted {
                if session
                    .group()
                    .is_some_and(|g| g.members().count() > MAX_MEMBERS)
                {
                    return Err(Error::Protocol);
                }
                let version = session.protocol_version().get();
                self.prepare(id, version, out)?;
            } else {
                out.rejected = Some(op);
                out.transition(31, id);
                if op == 29 || self.tainted || session.epoch().is_some_and(|e| e.as_u64() > 0) {
                    let version = session.protocol_version().get();
                    self.init(version, out)?;
                } else {
                    self.package(out)?;
                }
            }
        }
        Ok(())
    }
    pub fn handle(&mut self, input: Input) -> Result<Output> {
        // tls_codec triggers debug assertions on some truncated
        // vectors. In this case the connection and its MLS session are abandoned.
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.dispatch(input)))
            .map_err(|_| Error::Busy)?
    }
    fn dispatch(&mut self, input: Input) -> Result<Output> {
        let out = if self.logging {
            tracing::debug!(target: "moe.kyokobot.koe.internal.dave.DAVELogger", "Processing MLS message");
            self.process(input)
        } else {
            tracing::dispatcher::with_default(&tracing::Dispatch::none(), || self.process(input))
        }?;
        if let Some(op) = out.rejected {
            tracing::warn!(target: "moe.kyokobot.koe.internal.DAVEManager", "MLS Failure - Source: op {op}, Reason: rejected message");
        }
        Ok(out)
    }
    fn process(&mut self, input: Input) -> Result<Output> {
        let mut out = Output::default();
        match input {
            Input::Description(v) => {
                self.transitions.clear();
                self.init(v, &mut out)?;
                out.key = Some(if v == 0 { Key::Off } else { Key::Waiting });
            }
            Input::Prepare(id, version) => self.prepare(id, version, &mut out)?,
            Input::Execute(0) => self.apply(self.version, true, &mut out)?,
            Input::Execute(id) => {
                if let Some(version) = self.transitions.remove(&id) {
                    self.apply(version, true, &mut out)?;
                }
            }
            Input::Epoch(v) => self.init(v, &mut out)?,
            Input::Binary(op, body) => self.binary(op, &body, &mut out)?,
        }
        Ok(out)
    }
}

type References = HashSet<Vec<u8>>;

fn references(group: &MlsGroup) -> References {
    group
        .pending_proposals()
        .map(|p| p.proposal_reference_ref().as_slice().to_vec())
        .collect()
}

fn rollback(session: &mut DaveSession, before: &References) -> bool {
    let Some(group) = session.group() else {
        return false;
    };
    let now = references(group);
    if now == *before {
        return true;
    }
    if !now.is_superset(before) {
        return false;
    }
    let mut list = Vec::new();
    for added in now.difference(before) {
        if VLBytes::new(added.clone())
            .tls_serialize(&mut list)
            .is_err()
        {
            return false;
        }
    }
    let Ok(batch) = VLBytes::new(list).tls_serialize_detached() else {
        return false;
    };
    session
        .process_proposals(ProposalsOperationType::REVOKE, &batch, None)
        .is_ok()
}

// DAVE-073. The Commit references are not public in OpenMLS.
// Read only the RFC 9420 § 6 and § 12.4 prefix, then let MLS authenticate
// the whole message. The author must keep its identity after the merge.
fn author(mut refs: References, bytes: &[u8]) -> Option<LeafNodeIndex> {
    let content = bytes.strip_prefix(&[0, 1, 0, 1])?;
    let (_, rest) = VLBytes::tls_deserialize_bytes(content).ok()?;
    let (Sender::Member(id), rest) = Sender::tls_deserialize_bytes(rest.get(8..)?).ok()? else {
        return None;
    };
    let (_, rest) = VLBytes::tls_deserialize_bytes(rest).ok()?;
    let (list, _) = VLBytes::tls_deserialize_bytes(rest.strip_prefix(&[3])?).ok()?;
    let mut pending = list.as_slice();
    while !pending.is_empty() {
        let (r, rest) = VLBytes::tls_deserialize_bytes(pending.strip_prefix(&[2])?).ok()?;
        if !refs.remove(r.as_slice()) {
            return None;
        }
        pending = rest;
    }
    refs.is_empty().then_some(id)
}

fn commit(session: &mut DaveSession, data: &[u8]) -> Option<bool> {
    let Some(group) = session
        .group()
        .filter(|g| g.pending_proposals().next().is_some())
    else {
        return session.process_commit(data).ok();
    };
    let id = author(references(group), data)?;
    let identity = group.member(id)?.clone();
    if !session.process_commit(data).ok()? {
        return Some(false);
    }
    (session.group()?.member(id)? == &identity).then_some(true)
}

fn bounded_list(bytes: &[u8], revoke: bool, before: &References) -> bool {
    let Ok(items) = VLBytes::tls_deserialize_exact_bytes(bytes) else {
        return false;
    };
    let mut list = items.as_slice();
    let mut count = if revoke { 0 } else { before.len() };
    let mut removed = HashSet::new();
    while !list.is_empty() {
        count += 1;
        if count > MAX_PENDING {
            return false;
        }
        let next = if revoke {
            let Ok((id, next)) = VLBytes::tls_deserialize_bytes(list) else {
                return false;
            };
            if !before.contains(id.as_slice()) || !removed.insert(id.as_slice().to_vec()) {
                return false;
            }
            next
        } else {
            let Ok((_, next)) = MlsMessageIn::tls_deserialize_bytes(list) else {
                return false;
            };
            next
        };
        if next.len() >= list.len() {
            return false;
        }
        list = next;
    }
    true
}

/// An MLS session driven by `fuzz/`, through the same door as the gateway.
#[cfg(fuzzing)]
pub struct Fuzz(Dave);
#[cfg(fuzzing)]
impl Fuzz {
    pub fn new(user: u64, channel: u64) -> Self {
        Self(Dave::new(user, channel, false))
    }
    pub fn member(&mut self, id: u64, present: bool) {
        if present {
            self.0.members.insert(id);
        } else {
            self.0.members.remove(&id);
        }
    }
    /// Returns the binary messages to send, or None when the connection would be abandoned.
    pub fn step(&mut self, op: u8, a: u16, b: u16, body: Vec<u8>) -> Option<Vec<Vec<u8>>> {
        let input = match op {
            4 => Input::Description(a),
            21 => Input::Prepare(a, b),
            22 => Input::Execute(a),
            24 => Input::Epoch(a),
            _ => Input::Binary(op, body),
        };
        let out = self.0.handle(input).ok()?;
        assert!(self.0.transitions.len() <= MAX_TRANSITIONS);
        Some(
            out.messages
                .into_iter()
                .filter(Message::is_binary)
                .map(|m| m.into_data().into())
                .collect(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fake_discord::{Authority, proposals, split_commit};

    #[test]
    fn mutations() -> anyhow::Result<()> {
        let auth = Authority::new(1)?;
        let sender = auth.external_sender()?;
        let mut guest = auth.member(3)?;
        let list = proposals(false, &[auth.add(0, 3, &guest.create_key_package()?)?])?;
        let mut d = Dave::new(2, 1, false);
        d.members.insert(3);
        d.handle(Input::Description(1))?;
        d.handle(Input::Binary(25, sender.clone()))?;
        let out = d.handle(Input::Binary(27, list.clone()))?;
        let (commit, welcome) = split_commit(&out.messages[0].clone().into_data()[1..])
            .map(|(c, w)| (c.to_vec(), w.to_vec()))?;
        for (op, data) in [(25, sender), (27, list), (29, commit), (30, welcome)] {
            let body = if op >= 29 {
                [&[0, 1][..], &data].concat()
            } else {
                data
            };
            for i in (0..body.len()).step_by((body.len() / 24).max(1)) {
                let mut altered = body.clone();
                altered[i] ^= 0xff;
                for bytes in [altered, body[..i].to_vec()] {
                    if matches!(d.handle(Input::Binary(op, bytes)), Err(Error::Busy)) {
                        d = Dave::new(2, 1, false);
                        d.members.insert(3);
                        d.handle(Input::Description(1))?;
                        d.handle(Input::Binary(25, auth.external_sender()?))?;
                    }
                }
            }
            assert!(d.handle(Input::Binary(op, vec![0; MAX_MLS + 1])).is_err());
        }
        Ok(())
    }
}
