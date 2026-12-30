use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};

pub fn examples() -> Result<[&'static str; 5]> {
    include_str!("../../../docs/inventory/30-sources.md")
        .lines()
        .filter_map(|s| {
            s.strip_prefix("Base64: ")
                .map(|s| s.trim_matches(char::from(96)))
        })
        .take(5)
        .collect::<Vec<_>>()
        .try_into()
        .map_err(|_| "examples A to E missing".into())
}

fn frame(data: &[u8], flags: u32) -> String {
    let header = (flags | data.len() as u32).to_be_bytes();
    STANDARD.encode([header.as_slice(), data].concat())
}

impl Client {
    pub async fn decode(&mut self, ids: &'static str, encoded: &str) -> Result<()> {
        let s = encoded
            .replace('+', "%2B")
            .replace('/', "%2F")
            .replace('=', "%3D");
        self.rest(
            ids,
            "GET",
            &format!("/v4/decodetrack?encodedTrack={s}&track=bad"),
            "",
        )
        .await
    }
    pub async fn tracks(&mut self) -> Result<()> {
        let examples = examples()?;
        for (s, ids) in examples.into_iter().zip([
            "CHG-007 CHG-008 TRK-003 TRK-010 TRK-030",
            "TRK-004 TRK-012",
            "TRK-013 TRK-015",
            "TRK-014 TRK-027",
            "TRK-010 TRK-011",
        ]) {
            self.decode(ids, s).await?
        }
        self.rest(
            "CHG-009 TRK-028",
            "GET",
            &format!("/v4/decodetrack?track={}", examples[3]),
            "",
        )
        .await?;
        self.rest(
            "CHG-010 TRK-027",
            "POST",
            "/v4/decodetracks",
            &json!(examples).to_string(),
        )
        .await?;
        self.rest(
            "CHG-010 TRK-027",
            "POST",
            "/v4/decodetracks",
            &json!([examples[0], "x-y"]).to_string(),
        )
        .await?;
        let a = STANDARD.decode(examples[0])?;
        let d = STANDARD.decode(examples[3])?;
        for v in [0, 1] {
            self.decode("TRK-015", &frame(&[&[v][..], &d[4..]].concat(), 1 << 30))
                .await?;
        }
        for v in [4, 9, 255] {
            let mut x = a.clone();
            x[4] = v;
            self.decode("TRK-016", &STANDARD.encode(x)).await?;
        }
        for mut x in [a.clone(), d] {
            x[0] |= 0x80;
            self.decode("TRK-017", &STANDARD.encode(x)).await?;
        }
        for s in ["AAAAAA==", "QAAAAA=="] {
            self.decode("TRK-018", s).await?
        }
        for s in [
            "-",
            "_a",
            "a",
            "AAAAA",
            "A===",
            "ab=",
            "abc===",
            "AA==x",
            examples[0].trim_end_matches('='),
        ] {
            self.decode("TRK-026", s).await?;
        }
        self.rest("TRK-026", "GET", "/v4/decodetrack?track=ab+c", "")
            .await?;
        let mut x = a.clone();
        x[7] = 255;
        self.decode("TRK-025", &STANDARD.encode(x)).await?;
        for bytes in [
            &[0xc0, 0x80][..],
            &[0xed, 0xa0, 0x80],
            &[0xe0, 0x20, 0xff],
            &[0xf0, 0x90, 0x80, 0x80],
        ] {
            let mut x = a.clone();
            x[7..7 + bytes.len()].copy_from_slice(bytes);
            self.decode("TRK-004 TRK-025", &STANDARD.encode(x)).await?;
        }
        self.decode("TRK-024", &STANDARD.encode(&a[..50])).await?;
        for size in [30, 110, 113, 114, 200] {
            let mut x = a.clone();
            x[3] = size;
            self.decode("TRK-024", &STANDARD.encode(x)).await?;
        }
        self.decode(
            "TRK-022",
            &frame(&[&a[4..], &[1, 2, 3, 4]].concat(), 1 << 30),
        )
        .await?;
        self.decode("TRK-023", &STANDARD.encode([&a[..], &[255, 255]].concat()))
            .await?;
        for probe in [
            "wav",
            "matroska/webm",
            "mp4",
            "flac",
            "ogg",
            "mp3",
            "adts",
            "mpegts-adts",
            "m3u|hls-inner",
            "m3u|x",
            "m3u",
            "pls",
            "plain",
            "mp3x",
        ] {
            let mut x = a[4..100].to_vec();
            x.extend((probe.len() as u16).to_be_bytes());
            x.extend(probe.as_bytes());
            x.extend(42_000i64.to_be_bytes());
            self.decode(
                if probe == "mp3x" {
                    "TRK-020"
                } else {
                    "TRK-011 TRK-021 TRK-013"
                },
                &frame(&x, 1 << 30),
            )
            .await?;
        }
        for source in [
            "youtube", "bandcamp", "twitch", "vimeo", "niconico", "local", "HTTP", "missing",
        ] {
            let mut x = a[4..94].to_vec();
            x.extend((source.len() as u16).to_be_bytes());
            x.extend(source.as_bytes());
            if source == "local" {
                x.extend(&a[100..105])
            }
            x.extend([0; 8]);
            self.decode("TRK-009 TRK-019 TRK-030", &frame(&x, 1 << 30))
                .await?;
        }
        let mut x = a[4..44].to_vec();
        x.extend(b"\0\x11http://127.0.0.1/\x01\x01\0\0\0\0");
        x.extend(&a[94..]);
        self.decode("TRK-007 TRK-029", &frame(&x, 1 << 30)).await?;
        Ok(())
    }
}
