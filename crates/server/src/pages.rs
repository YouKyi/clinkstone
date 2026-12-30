use crate::{
    api::{Fault, Result},
    audio::Audio,
    metrics::Metrics,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use hmac::{Hmac, Mac};
use serde_json::Value;
use sha2::Sha256;
use sources::{Cursor, Page};
use std::time::Instant;

const MAX: usize = 4096;
const TTL: u64 = 900;

pub struct Pages {
    key: [u8; 32],
    start: Instant,
}

impl Pages {
    pub fn new() -> std::io::Result<Self> {
        let mut key = [0; 32];
        getrandom::fill(&mut key)
            .map_err(|_| std::io::Error::other("Pagination key unavailable"))?;
        Ok(Self {
            key,
            start: Instant::now(),
        })
    }

    fn mac(&self, id: &str, data: &[u8]) -> Hmac<Sha256> {
        let mut mac = Hmac::<Sha256>::new_from_slice(&self.key).expect("32-byte HMAC key");
        mac.update(&(id.len() as u64).to_be_bytes());
        mac.update(id.as_bytes());
        mac.update(data);
        mac
    }

    fn sign(&self, id: &str, cursor: &Cursor) -> Option<String> {
        let mut data = self.start.elapsed().as_secs().to_be_bytes().to_vec();
        serde_json::to_writer(&mut data, cursor).ok()?;
        if data.len() + 32 > MAX * 3 / 4 {
            return None;
        }
        let tag = self.mac(id, &data).finalize().into_bytes();
        data.extend_from_slice(&tag);
        Some(URL_SAFE_NO_PAD.encode(data))
    }

    fn read(&self, id: &str, token: &str) -> Option<Cursor> {
        if token.len() > MAX {
            return None;
        }
        let raw = URL_SAFE_NO_PAD.decode(token).ok()?;
        let (data, tag) = raw.split_at(raw.len().checked_sub(32)?);
        self.mac(id, data).verify_slice(tag).ok()?;
        let issued = u64::from_be_bytes(data.get(..8)?.try_into().ok()?);
        if self.start.elapsed().as_secs().checked_sub(issued)? >= TTL {
            return None;
        }
        serde_json::from_slice(&data[8..]).ok()
    }
}

impl Audio {
    pub async fn page(
        &self,
        id: &str,
        size: &str,
        token: Option<&str>,
        metrics: Option<&Metrics>,
    ) -> Result<Value> {
        let size = size
            .parse::<usize>()
            .ok()
            .filter(|n| (1..=500).contains(n))
            .ok_or_else(|| Fault::new(400, "pageSize must be between 1 and 500"))?;
        let current = match token {
            Some(s) => self
                .pages
                .read(id, s)
                .ok_or_else(|| Fault::new(400, "Invalid or expired page"))?,
            None => Cursor::default(),
        };
        let mut page = Page {
            size,
            current,
            next: None,
        };
        let result = self.sources.load_with(id, Some(&mut page)).await;
        let mut value = Self::loaded(&result, metrics);
        if value["loadType"] == "playlist"
            && let Some(next) = page.next
        {
            let Some(token) = self.pages.sign(id, &next) else {
                return Ok(Self::loaded(
                    &Err(track::TrackError::new(
                        track::Severity::Fault,
                        "Playlist continuation too large",
                    )),
                    None,
                ));
            };
            value["data"]["info"]["next"] = token.into();
        }
        Ok(value)
    }
}

#[test]
fn signed_pages() {
    let mut keys = Pages::new().unwrap();
    let token = keys.sign("a", &Cursor::default()).unwrap();
    assert!(keys.read("a", &token).is_some());
    assert!(keys.read("b", &token).is_none());
    assert!(keys.read("a", &token[1..]).is_none());
    assert!(keys.read("a", &"A".repeat(MAX + 1)).is_none());
    let mut changed = token.clone();
    changed.replace_range(0..1, if token.starts_with('A') { "B" } else { "A" });
    assert!(keys.read("a", &changed).is_none());
    assert!(Pages::new().unwrap().read("a", &token).is_none());
    keys.start -= std::time::Duration::from_secs(TTL);
    assert!(keys.read("a", &token).is_none());
}
