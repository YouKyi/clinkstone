use super::*;
use base64ct::{Base64, Base64Unpadded, Encoding};
use track::CodecError;

#[derive(Default)]
pub(super) struct Details {
    pub album: Option<String>,
    pub album_url: Option<String>,
    pub artist_url: Option<String>,
    pub artist_art: Option<String>,
    pub preview_url: Option<String>,
    pub preview: bool,
}

// Temporary stream URLs must not become durable data of the track.
pub(super) fn public_url(raw: Option<String>) -> Option<String> {
    raw.filter(|s| {
        if s.len() > http::MAX_IDENTIFIER {
            return false;
        }
        let Ok(url) = Url::parse(s) else {
            return !s.contains(['?', '@', '#']);
        };
        url.username().is_empty()
            && url.password().is_none()
            && !url
                .query_pairs()
                .chain(url::form_urlencoded::parse(
                    url.fragment().unwrap_or("").as_bytes(),
                ))
                .any(|(k, _)| {
                    let k = k.to_ascii_lowercase();
                    k.contains("token")
                        || k.contains("cookie")
                        || k.contains("signature")
                        || k.contains("secret")
                        || k.contains("credential")
                        || k.contains("authorization")
                        || matches!(
                            k.as_str(),
                            "key"
                                | "sig"
                                | "auth"
                                | "access_key"
                                | "arl"
                                | "sp_dc"
                                | "policy"
                                | "session"
                                | "sid"
                                | "hdnea"
                                | "jwt"
                                | "hdnts"
                        )
                })
    })
}

impl Details {
    pub fn track(self, source: &str, mut info: TrackInfo) -> Option<Track> {
        // A concatenation of artist names can exceed writeUTF even if each name fits.
        if info.author.len() > http::MAX_IDENTIFIER
            || info.title.len() > http::MAX_IDENTIFIER
            || info.identifier.len() > http::MAX_IDENTIFIER
        {
            return None;
        }
        info.uri = public_url(info.uri);
        info.artwork_url = public_url(info.artwork_url);
        let mut track = sites::track(source, info);
        for value in [
            self.album,
            public_url(self.album_url),
            public_url(self.artist_url),
            public_url(self.artist_art),
            public_url(self.preview_url),
        ] {
            track.source_data.push(u8::from(value.is_some()));
            if let Some(s) = value {
                track.source_data.extend(Track::probe_data(&s).ok()?);
            }
        }
        track.source_data.push(u8::from(self.preview));
        Some(track)
    }

    pub fn read(mut data: &[u8]) -> std::result::Result<Self, CodecError> {
        if data.is_empty() {
            return Ok(Self::default());
        }
        let res = Self {
            album: field(&mut data)?,
            album_url: field(&mut data)?,
            artist_url: field(&mut data)?,
            artist_art: field(&mut data)?,
            preview_url: field(&mut data)?,
            preview: data.split_off_first().ok_or(CodecError::EndOfInput)? != &0,
        };
        if !data.is_empty() {
            return Err(CodecError::EndOfInput);
        }
        Ok(res)
    }
}

// DataInput's modified UTF reads UTF-16 units, including surrogate pairs.
fn field(data: &mut &[u8]) -> std::result::Result<Option<String>, CodecError> {
    if *data.split_off_first().ok_or(CodecError::EndOfInput)? == 0 {
        return Ok(None);
    }
    let n = u16::from_be_bytes(
        data.split_off(..2)
            .and_then(|b| b.try_into().ok())
            .ok_or(CodecError::EndOfInput)?,
    ) as usize;
    let mut s = data.split_off(..n).ok_or(CodecError::EndOfInput)?;
    let mut units = Vec::with_capacity(n);
    while let Some(&c) = s.split_off_first() {
        let (mut value, count) = match c {
            0..=127 => (c as u16, 0),
            192..=223 => ((c & 31) as u16, 1),
            224..=239 => ((c & 15) as u16, 2),
            _ => return Err(CodecError::InvalidUtf(n - s.len() - 1)),
        };
        for _ in 0..count {
            let b = *s.split_off_first().ok_or(CodecError::PartialUtf)?;
            if b & 192 != 128 {
                return Err(CodecError::InvalidUtf(n - s.len()));
            }
            value = (value << 6) | u16::from(b & 63);
        }
        units.push(value);
    }
    Ok(Some(String::from_utf16_lossy(&units)))
}

fn extended(t: &Track) -> bool {
    matches!(
        t.source_name.as_str(),
        "spotify"
            | "applemusic"
            | "deezer"
            | "tidal"
            | "yandexmusic"
            | "qobuz"
            | "vkmusic"
            | "jiosaavn"
    ) || (t.source_name == "youtube" && !t.source_data.is_empty())
}

pub fn plugin_info(t: &Track) -> std::result::Result<Value, CodecError> {
    if !extended(t) {
        return Ok(json!({}));
    }
    let d = Details::read(&t.source_data)?;
    let mut v = json!({"albumName":d.album,"albumUrl":public_url(d.album_url),"artistUrl":public_url(d.artist_url),
        "artistArtworkUrl":public_url(d.artist_art),"previewUrl":public_url(d.preview_url),"isPreview":d.preview});
    if t.source_name == "spotify" {
        v["isLocal"] = json!(t.info.identifier == "local");
    }
    Ok(v)
}

pub(crate) fn decode(mut t: Track, encoded: &str) -> std::result::Result<Track, CodecError> {
    // The common codec reads the position immediately after "youtube". Only yt-dlp
    // inserts the six zero bytes of ExtendedAudioSourceManager.
    if t.source_name == "youtube" && t.position.to_be_bytes()[..6] == [0; 6] {
        let bytes = Base64::decode_vec(encoded).or_else(|_| Base64Unpadded::decode_vec(encoded));
        if let Ok(b) = bytes
            && b.len() >= 27
            && let Some(prefix) = b.get(..4).and_then(|s| s.try_into().ok())
        {
            let end = (u32::from_be_bytes(prefix) as usize & 0x3fff_ffff) + 4;
            if let Some((payload, position)) = b.get(..end).and_then(|s| s.split_last_chunk::<8>())
                && payload.ends_with(b"\0\x07youtube\0\0\0\0\0\0")
            {
                t.source_data = vec![0; 6];
                t.position = i64::from_be_bytes(*position);
            }
        }
    }
    if extended(&t) {
        Details::read(&t.source_data)?;
    }
    Ok(t)
}
