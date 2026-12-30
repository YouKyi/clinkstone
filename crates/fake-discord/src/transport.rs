use aes_gcm::{
    Aes256Gcm, KeyInit,
    aead::{Aead, Payload},
};
use anyhow::{Result, bail, ensure};
use chacha20poly1305::XChaCha20Poly1305;
use crypto_secretbox::XSalsa20Poly1305;
use std::collections::HashSet;

pub const AES: &str = "aead_aes256_gcm_rtpsize";
pub const XCHACHA: &str = "aead_xchacha20_poly1305_rtpsize";
const GCM: &str = "aead_aes256_gcm";
const LITE: &str = "xsalsa20_poly1305_lite";
const LITE_SIZE: &str = "xsalsa20_poly1305_lite_rtpsize";
const SUFFIX: &str = "xsalsa20_poly1305_suffix";
const SALSA: &str = "xsalsa20_poly1305";
pub const MODES: [&str; 8] = [AES, GCM, XCHACHA, LITE_SIZE, LITE, SUFFIX, SALSA, "plain"];
pub const SILENCE: [u8; 3] = [0xf8, 0xff, 0xfe];

/// Packet comparable after checking the random values. The body is
/// replaced by the member's Opus frame when DAVE is active.
#[derive(Debug, PartialEq, Eq)]
pub struct Packet {
    pub sequence: u16,
    pub timestamp: u32,
    pub ssrc: u32,
    pub counter: Option<u32>,
    pub dave: Option<u32>,
    pub opus: Vec<u8>,
}

pub struct Transport {
    pub mode: String,
    key: [u8; 32],
    ssrc: u32,
    start: Option<u16>,
    count: u32,
    timestamp: u32,
    first_nonce: Option<u32>,
    nonce_count: u32,
    nonces: HashSet<([u8; 32], [u8; 24])>,
}

impl Transport {
    pub fn new(mode: &str, key: [u8; 32], ssrc: u32) -> Result<Self> {
        ensure!(MODES.contains(&mode), "unknown transport mode");
        Ok(Self {
            mode: mode.into(),
            key,
            ssrc,
            start: None,
            count: 0,
            timestamp: 0,
            first_nonce: None,
            nonce_count: 0,
            nonces: HashSet::new(),
        })
    }

    pub fn rekey(&mut self, mode: &str, key: [u8; 32]) -> Result<()> {
        ensure!(MODES.contains(&mode), "unknown transport mode");
        self.mode = mode.into();
        self.key = key;
        self.first_nonce = None;
        self.nonce_count = 0;
        Ok(())
    }

    pub fn ready(&mut self, ssrc: u32) {
        self.ssrc = ssrc;
        self.start = None;
        self.count = 0;
    }

    /// RTP-046 and RTP-058. On a socket change, the reference's queue
    /// may still be draining or may have lost frames before the new key.
    pub fn skip_before_first(&mut self, frames: u32) -> Result<()> {
        ensure!(self.start.is_none(), "sequence already started");
        self.timestamp = self.timestamp.wrapping_add(frames.wrapping_mul(960));
        Ok(())
    }

    pub fn open(&mut self, bytes: &[u8]) -> Result<Packet> {
        ensure!(
            (13..=4096).contains(&bytes.len()) && bytes.starts_with(&[0x80, 120]),
            "invalid RTP header"
        );
        let (header, data) = bytes.split_at(12);
        let seq = u16::from_be_bytes(header[2..4].try_into()?);
        let timestamp = u32::from_be_bytes(header[4..8].try_into()?);
        let ssrc = u32::from_be_bytes(header[8..].try_into()?);
        let sequence = seq.wrapping_sub(self.start.unwrap_or(seq));
        ensure!(
            ssrc == self.ssrc,
            "SSRC received {ssrc}, expected {}",
            self.ssrc
        );
        ensure!(
            sequence == self.count as u16,
            "relative sequence {sequence}, expected {}",
            self.count as u16
        );
        ensure!(
            timestamp == self.timestamp,
            "timestamp {timestamp}, expected {}",
            self.timestamp
        );
        let mode = self.mode.as_str();
        let suffix = match mode {
            AES | GCM | XCHACHA | LITE | LITE_SIZE => 4,
            SUFFIX => 24,
            _ => 0,
        };
        ensure!(data.len() > suffix, "truncated nonce");
        let (msg, tail) = data.split_at(data.len() - suffix);
        let mut nonce = [0u8; 24];
        if mode == SALSA {
            nonce[..12].copy_from_slice(header);
        }
        nonce[..suffix].copy_from_slice(tail);
        let aad = Payload { msg, aad: header };
        let opus = match mode {
            AES | GCM => Aes256Gcm::new((&self.key).into()).decrypt((&nonce[..12]).into(), aad),
            XCHACHA => XChaCha20Poly1305::new((&self.key).into()).decrypt((&nonce).into(), aad),
            LITE | LITE_SIZE | SUFFIX | SALSA => {
                XSalsa20Poly1305::new((&self.key).into()).decrypt((&nonce).into(), msg)
            }
            "plain" => Ok(msg.to_vec()),
            _ => bail!("unknown mode"),
        }
        .map_err(|_| anyhow::anyhow!("RTP authentication failed, packet {}", self.count))?;
        ensure!(!opus.is_empty(), "empty RTP payload");
        let counter = if suffix == 4 {
            let n = u32::from_le_bytes(tail.try_into()?);
            if self.first_nonce.is_none() {
                if matches!(mode, LITE | LITE_SIZE) {
                    ensure!(n == 0x80000000, "nonce lite initial");
                } else {
                    ensure!((1..=418).contains(&n), "nonce AEAD initial {n}");
                }
            }
            let first = self.first_nonce.unwrap_or(n);
            let relative = n.wrapping_sub(first);
            ensure!(relative == self.nonce_count, "nonce discontinuity");
            Some(relative)
        } else {
            None
        };
        if mode != "plain" {
            ensure!(self.nonces.len() < 150_000, "nonce limit");
            ensure!(
                self.nonces.insert((self.key, nonce)),
                "transport nonce already used"
            );
        }
        if counter == Some(0) {
            self.first_nonce = Some(u32::from_le_bytes(tail.try_into()?));
        }
        self.nonce_count = self.nonce_count.wrapping_add(1);
        self.start.get_or_insert(seq);
        self.count = self.count.wrapping_add(1);
        self.timestamp = self.timestamp.wrapping_add(960);
        Ok(Packet {
            sequence,
            timestamp,
            ssrc,
            counter,
            dave: None,
            opus,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nonce_history_survives_ready_and_rekey() -> Result<()> {
        let key = [1u8; 32];
        let mut t = Transport::new(LITE, key, 1)?;
        let mut nonce = [0u8; 24];
        nonce[3] = 0x80;
        let body = XSalsa20Poly1305::new((&key).into())
            .encrypt((&nonce).into(), SILENCE.as_slice())
            .expect("test packet");
        let mut p = vec![0x80, 120, 0, 1, 0, 0, 0, 0, 0, 0, 0, 1];
        p.extend(body);
        p.extend(&nonce[..4]);
        assert_eq!(t.open(&p)?.counter, Some(0));
        t.ready(2);
        t.rekey(LITE, key)?;
        p[4..8].copy_from_slice(&960u32.to_be_bytes());
        p[11] = 2;
        assert_eq!(
            t.open(&p).unwrap_err().to_string(),
            "transport nonce already used"
        );
        Ok(())
    }

    #[test]
    fn short_packets_and_wrap() -> Result<()> {
        for mode in MODES {
            let mut t = Transport::new(mode, [1; 32], 1)?;
            let mut p = vec![0x80, 120, 255, 255, 0, 0, 0, 0, 0, 0, 0, 1];
            for i in 0..=12 {
                assert!(t.open(&p[..i]).is_err());
            }
            p.extend(SILENCE);
            if mode == "plain" {
                assert_eq!(t.open(&p)?.sequence, 0);
                assert!(t.open(&p).is_err());
                p[2..4].copy_from_slice(&0u16.to_be_bytes());
                p[4..8].copy_from_slice(&960u32.to_be_bytes());
                assert_eq!(t.open(&p)?.sequence, 1);
            } else {
                assert!(t.open(&p).is_err());
            }
        }
        Ok(())
    }
}
