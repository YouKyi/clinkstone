use crate::{Error, MAX_OPUS, Result};
use aes_gcm::{Aes128Gcm, Aes256Gcm, KeyInit, aead::AeadInPlace};
use chacha20poly1305::XChaCha20Poly1305;
use crypto_secretbox::XSalsa20Poly1305;
use hmac::{Hmac, Mac};
use rand::{RngCore, SeedableRng, rngs::StdRng};
use sha2::Sha256;
use std::time::{Duration, Instant};
use subtle::ConstantTimeEq;
use zeroize::Zeroizing;

pub(crate) const AES: &str = "aead_aes256_gcm_rtpsize";
pub(crate) const XCHACHA: &str = "aead_xchacha20_poly1305_rtpsize";
const GCM: &str = "aead_aes256_gcm";
const LITE: &str = "xsalsa20_poly1305_lite";
const LITE_SIZE: &str = "xsalsa20_poly1305_lite_rtpsize";
const SUFFIX: &str = "xsalsa20_poly1305_suffix";
const SALSA: &str = "xsalsa20_poly1305";
// RTP-027. With 960 samples per frame, the header timestamp and sequence
// are both back to their initial value after 2^26 sends.
const HEADER_PERIOD: u64 = 1 << 26;
const COUNTER_PERIOD: u64 = 1 << 32;
const MODES: [&str; 7] = [AES, GCM, XCHACHA, LITE_SIZE, LITE, SUFFIX, SALSA];

pub(crate) const HEADER: usize = 12;
pub(crate) const MTU: usize = HEADER + MAX_OPUS + 16 + 16 + 24;
pub(crate) const SILENCE: [u8; 3] = [0xf8, 0xff, 0xfe];

#[derive(Default, Clone)]
pub enum CipherPolicy {
    #[default]
    Heuristic,
    ServerOrder,
    Preferring(Vec<String>),
    Benchmark,
}

impl CipherPolicy {
    pub(crate) fn preferences(&self) -> Result<Vec<String>> {
        match self {
            Self::ServerOrder => Ok(vec![]),
            Self::Preferring(list) => Ok(list.clone()),
            Self::Heuristic => {
                #[cfg(any(target_arch = "x86_64", target_arch = "x86"))]
                let accelerated = std::is_x86_feature_detected!("aes");
                #[cfg(target_arch = "aarch64")]
                let accelerated = std::arch::is_aarch64_feature_detected!("aes");
                #[cfg(not(any(
                    target_arch = "x86_64",
                    target_arch = "x86",
                    target_arch = "aarch64"
                )))]
                let accelerated = false;
                Ok(if accelerated {
                    [AES, XCHACHA]
                } else {
                    [XCHACHA, AES]
                }
                .map(str::to_owned)
                .into())
            }
            Self::Benchmark => {
                let mut rates = Vec::new();
                for mode in MODES {
                    let mut cipher = Transport::new(mode, [0; 32])?;
                    let mut data = [0u8; MTU];
                    let start = Instant::now();
                    let mut count = 0u64;
                    while start.elapsed() < Duration::from_millis(100) {
                        cipher.seal(std::hint::black_box(&mut data), 160)?;
                        count += 1;
                    }
                    rates.push((std::cmp::Reverse(count), mode.to_owned()));
                }
                rates.sort();
                Ok(rates.into_iter().map(|(_, m)| m).collect())
            }
        }
    }
}

pub(crate) fn select<'a>(prefs: &[String], offered: &'a [&str]) -> Result<&'a str> {
    let offered = || offered.iter().copied().filter(|s| MODES.contains(s));
    prefs
        .iter()
        .find_map(|p| offered().find(|s| s == p))
        .or_else(|| offered().next())
        .ok_or(Error::Protocol)
}

enum Cipher {
    Aes(Box<Aes256Gcm>),
    ChaCha(XChaCha20Poly1305),
    Salsa(XSalsa20Poly1305),
}

pub(crate) struct Transport {
    cipher: Cipher,
    suffix: usize,
    count: u32,
    random: Option<StdRng>,
    sent: u64,
}

impl Transport {
    pub(crate) fn new(mode: &str, key: [u8; 32]) -> Result<Self> {
        let cipher = match mode {
            AES | GCM => Cipher::Aes(Box::new(Aes256Gcm::new((&key).into()))),
            XCHACHA => Cipher::ChaCha(XChaCha20Poly1305::new((&key).into())),
            LITE | LITE_SIZE | SUFFIX | SALSA => {
                Cipher::Salsa(XSalsa20Poly1305::new((&key).into()))
            }
            _ => return Err(Error::Protocol),
        };
        let suffix = match mode {
            SALSA => 0,
            SUFFIX => 24,
            _ => 4,
        };
        let count = if matches!(mode, LITE | LITE_SIZE) {
            0x80000000
        } else {
            rand::Rng::gen_range(&mut rand::thread_rng(), 1..=418)
        };
        Ok(Self {
            cipher,
            suffix,
            count,
            random: (mode == SUFFIX).then(StdRng::from_entropy),
            sent: 0,
        })
    }

    /// In place. The secretbox tag precedes the text, the AEAD tag follows it.
    pub(crate) fn seal(&mut self, data: &mut [u8; MTU], len: usize) -> Result<usize> {
        let limit = if self.suffix == 0 {
            HEADER_PERIOD
        } else {
            COUNTER_PERIOD
        };
        if len > MAX_OPUS + 16 || self.sent >= limit {
            return Err(Error::Protocol);
        }
        let mut nonce = [0; 24];
        let (header, buf) = data.split_at_mut(HEADER);
        if let Some(rng) = &mut self.random {
            rng.fill_bytes(&mut nonce);
        } else if self.suffix == 0 {
            nonce[..HEADER].copy_from_slice(header);
        } else {
            nonce[..4].copy_from_slice(&self.count.to_le_bytes());
        }
        let body = &mut buf[..len];
        let tag = match &self.cipher {
            Cipher::Aes(c) => c.encrypt_in_place_detached((&nonce[..12]).into(), header, body),
            Cipher::ChaCha(c) => c.encrypt_in_place_detached((&nonce).into(), header, body),
            Cipher::Salsa(c) => c.encrypt_in_place_detached((&nonce).into(), &[], body),
        }
        .map_err(|_| Error::Protocol)?;
        if matches!(self.cipher, Cipher::Salsa(_)) {
            buf.copy_within(..len, 16);
            buf[..16].copy_from_slice(&tag);
        } else {
            buf[len..len + 16].copy_from_slice(&tag);
        }
        buf[len + 16..len + 16 + self.suffix].copy_from_slice(&nonce[..self.suffix]);
        self.sent += 1;
        self.count = self.count.wrapping_add(1);
        Ok(HEADER + len + 16 + self.suffix)
    }
}

// DAVE-061. A single SHA-256 output is enough per label. The first PRK
// is 16 bytes, which Hkdf::from_prk rejects for SHA-256.
fn expand(secret: &[u8], label: &[u8], generation: u32, size: u16) -> Result<[u8; 32]> {
    let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(secret).map_err(|_| Error::Protocol)?;
    mac.update(&size.to_be_bytes());
    mac.update(&[(8 + label.len()) as u8]);
    mac.update(b"MLS 1.0 ");
    mac.update(label);
    mac.update(&[4]);
    mac.update(&generation.to_be_bytes());
    mac.update(&[1]);
    Ok(mac.finalize().into_bytes().into())
}

pub(crate) type Secret = Zeroizing<[u8; 16]>;
pub(crate) struct Ratchet {
    base: Secret,
    next: Zeroizing<[u8; 32]>,
    cipher: Aes128Gcm,
    generation: u32,
    counter: u32,
}

impl Ratchet {
    pub(crate) fn new(base: Secret) -> Result<Self> {
        let (cipher, next) = Self::derive(&base[..], 0)?;
        Ok(Self {
            base,
            next,
            cipher,
            generation: 0,
            counter: 0,
        })
    }
    pub(crate) fn same(&self, other: &Self) -> bool {
        bool::from(self.base.ct_eq(&other.base[..]))
    }
    fn derive(secret: &[u8], generation: u32) -> Result<(Aes128Gcm, Zeroizing<[u8; 32]>)> {
        let bytes = Zeroizing::new(expand(secret, b"key", generation, 16)?);
        Ok((
            Aes128Gcm::new((&bytes[..16]).into()),
            Zeroizing::new(expand(secret, b"secret", generation, 32)?),
        ))
    }
    pub(crate) fn seal(&mut self, frame: &mut [u8], len: usize) -> Result<usize> {
        if len > MAX_OPUS || frame.len() < len + 16 {
            return Err(Error::Protocol);
        }
        if frame[..len] == SILENCE {
            return Ok(len);
        }
        self.counter = self.counter.wrapping_add(1);
        if self.counter & 0x00ff_ffff == 0 {
            self.generation = self.generation.checked_add(1).ok_or(Error::Protocol)?;
            (self.cipher, self.next) = Self::derive(&self.next[..], self.generation)?;
        }
        let mut nonce = [0u8; 12];
        nonce[8..].copy_from_slice(&self.counter.to_le_bytes());
        let tag = self
            .cipher
            .encrypt_in_place_detached((&nonce).into(), &[], &mut frame[..len])
            .map_err(|_| Error::Protocol)?;
        let tail = &mut frame[len..];
        tail[..8].copy_from_slice(&tag[..8]);
        let mut n = self.counter;
        let mut i = 8;
        loop {
            let b = (n & 127) as u8;
            n >>= 7;
            tail[i] = if n == 0 { b } else { b | 128 };
            i += 1;
            if n == 0 {
                break;
            }
        }
        tail[i..i + 3].copy_from_slice(&[(i + 3) as u8, 0xfa, 0xfa]);
        Ok(len + i + 3)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    fn hex(input: &str) -> Vec<u8> {
        (0..input.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&input[i..i + 2], 16).expect("hex vector"))
            .collect()
    }
    #[test]
    fn koe_rtp_033() -> Result<()> {
        use aes_gcm::aead::Aead;
        let key = std::array::from_fn(|i| 0xa0 + i as u8);
        let mut counters = HashMap::<&str, usize>::new();
        for line in include_str!("../tests/rtp.txt")
            .lines()
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
        {
            let (mode, encoded) = line.split_once(' ').expect("vector line");
            let idx = counters.entry(mode).or_default();
            let i = *idx;
            *idx += 1;
            let expected = hex(encoded);
            let mut data = [0u8; MTU];
            data[..2].copy_from_slice(&[0x80, 120]);
            data[2..4].copy_from_slice(&0xfffeu16.wrapping_add(i as u16).to_be_bytes());
            data[4..8].copy_from_slice(&(0x01020304 + 960 * i as u32).to_be_bytes());
            data[8..12].copy_from_slice(&0xdeadbeefu32.to_be_bytes());
            let n = [200, 3, 1, 57, 200, 16, 2, 120][i];
            for (j, b) in data[HEADER..][..n].iter_mut().enumerate() {
                *b = (37 * i + 11 * j + 1) as u8;
            }
            assert_eq!(expected[..HEADER], data[..HEADER]);
            match mode {
                "plain" => {
                    assert!(Transport::new(mode, key).is_err());
                    assert_eq!(data[..HEADER + n], expected);
                }
                SUFFIX => {
                    let (msg, nonce) = expected.split_at(expected.len() - 24);
                    let body = XSalsa20Poly1305::new((&key).into())
                        .decrypt(nonce.into(), &msg[HEADER..])
                        .expect("suffix");
                    assert_eq!(body, data[HEADER..HEADER + n]);
                }
                _ => {
                    let mut cipher = Transport::new(mode, key)?;
                    cipher.count = 0xfffffffdu32.wrapping_add(i as u32);
                    let len = cipher.seal(&mut data, n)?;
                    assert_eq!(data[..len], expected, "{mode} {i}");
                }
            }
        }
        assert_eq!(counters.len(), 8);
        assert!(counters.values().all(|n| *n == 8));
        Ok(())
    }

    #[test]
    fn transport_limits() -> Result<()> {
        for (mode, limit) in [(SALSA, HEADER_PERIOD), (AES, COUNTER_PERIOD)] {
            let mut t = Transport::new(mode, [0; 32])?;
            let mut data = [0; MTU];
            t.sent = limit - 1;
            t.seal(&mut data, MAX_OPUS + 16)?;
            assert_eq!(t.seal(&mut data, 3), Err(Error::Protocol));
        }
        Ok(())
    }

    #[test]
    fn dave_generations() -> Result<()> {
        // Independent vectors computed by hmac.digest (SHA-256) on the
        // DAVE-061 labels, generation included in big-endian.
        let mut r = Ratchet::new(Zeroizing::new(std::array::from_fn(|i| i as u8)))?;
        let mut b = [0u8; 32];
        for g in 0u32..=256 {
            if g > 0 {
                r.counter = (g << 24).wrapping_sub(1);
            }
            b[..3].copy_from_slice(&[0xfc, 0xff, 0xfe]);
            let len = r.seal(&mut b, 3)?;
            assert_eq!(r.generation, g);
            if g == 0 {
                assert_eq!(b[11..len], [1, 12, 250, 250]);
            }
            if g == 256 {
                assert_eq!(b[11..len], [0, 12, 250, 250]);
            }
            let expected = match g {
                0 => "58fc013108dbf996ef651e3f01658bfb",
                1 => "9cddc08f0c8a7cfecabfe757dc33b039",
                2 => "ef2427778fb709d7d1e070846f920024",
                255 => "c15155122db6f2bc0941e75952c9f273",
                256 => "7b2a094d6139c0fac17726382fddcce0",
                _ => continue,
            };
            let mut nonce = [0u8; 12];
            nonce[8..].copy_from_slice(&r.counter.to_le_bytes());
            let mut frame = [0xfc, 0xff, 0xfe];
            let tag = Aes128Gcm::new(hex(expected).as_slice().into())
                .encrypt_in_place_detached((&nonce).into(), &[], &mut frame)
                .expect("AES-GCM");
            assert_eq!(&b[..3], &frame);
            assert_eq!(&b[3..11], &tag[..8]);
            let counter = r.counter;
            b[..3].copy_from_slice(&SILENCE);
            assert_eq!(r.seal(&mut b, 3)?, 3);
            assert_eq!(r.counter, counter);
        }
        Ok(())
    }
}
