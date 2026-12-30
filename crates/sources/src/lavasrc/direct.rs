use super::*;

pub(super) fn flowery(id: &str) -> Outcome {
    let Some(rest) = id.strip_prefix("ftts://") else {
        return Ok(None);
    };
    let authority = rest.split(['?', '/', '#']).next().unwrap_or_default();
    if authority.is_empty() {
        return Ok(None);
    }
    if rest.contains([' ', '\n', '\r', '\t'])
        || pattern!(r"%(?:[^0-9a-fA-F]|[0-9a-fA-F](?:[^0-9a-fA-F]|$)|$)").is_match(rest)
    {
        return Err(fault("java.net.URISyntaxException: Invalid URI"));
    }
    let title = decode_url(&authority.replace('+', "%2B"));
    if extra::public_url(Some(id.into())).is_none() {
        return Err(TrackError::new(Severity::Common, "Not a valid URL."));
    }
    if title.encode_utf16().count() > 2048 {
        return Err(fault("java.lang.RuntimeException: java.lang.IllegalArgumentException: Character limit per request exceeded").caused_by("java.lang.IllegalArgumentException: Character limit per request exceeded"));
    }
    Ok(one(Some(sites::track(
        "flowery-tts",
        TrackInfo {
            identifier: id.into(),
            title,
            author: "flowery-tts".into(),
            is_stream: false,
            length: track::UNKNOWN_LENGTH,
            uri: None,
            artwork_url: None,
            isrc: None,
        },
    ))))
}

pub(super) fn decode_url(s: &str) -> String {
    let pair = format!("v={}", s.replace('&', "%26"));
    url::form_urlencoded::parse(pair.as_bytes())
        .next()
        .map(|(_, v)| v.into_owned())
        .unwrap_or_default()
}

impl Api {
    pub fn tts(&self, info: &TrackInfo) -> Result<(String, &'static str)> {
        if info.title.encode_utf16().count() > 2048 {
            return Err(fault(
                "java.lang.IllegalArgumentException: Character limit per request exceeded",
            ));
        }
        let mut u = Url::parse("https://api.flowery.pw/v1/tts").expect("fixed URL");
        let mut speed = self
            .option("speed", "")
            .parse::<f32>()
            .ok()
            .or_else(|| self.config["speed"].as_f64().map(|s| s as f32))
            .filter(|s| s.is_finite() && *s > 0.)
            .unwrap_or(1.);
        speed = speed.clamp(0.5, 10.);
        let mut args = [
            ("voice", self.option("voice", "").to_owned()),
            (
                "translate",
                boolean(&self.config["translate"], false).to_string(),
            ),
            (
                "silence",
                number(&self.config["silence"], 0)
                    .clamp(0, 10000)
                    .to_string(),
            ),
            ("speed", format!("{speed:?}")),
            ("audio_format", self.option("audioformat", "mp3").to_owned()),
        ];
        let query = info
            .identifier
            .split('#')
            .next()
            .and_then(|s| s.split_once('?'))
            .map_or("", |(_, q)| q);
        for (k, v) in url::form_urlencoded::parse(query.as_bytes()) {
            if let Some((_, arg)) = args.iter_mut().find(|(name, _)| *name == k) {
                *arg = v.into_owned();
            }
        }
        let format = match args[4].1.as_str() {
            "mp3" => "mp3",
            "ogg_opus" | "ogg_vorbis" => "ogg",
            "wav" => "wav",
            "aac" => "adts",
            "flac" => "flac",
            _ => {
                return Err(fault(
                    "java.lang.IllegalArgumentException: Invalid audio format",
                ));
            }
        };
        u.query_pairs_mut()
            .append_pair("text", &info.title)
            .extend_pairs(args);
        Ok((u.into(), format))
    }
}
#[cfg(test)]
#[test]
fn mutations() {
    sites::mutate("ftts://A%20B+C?voice=xx&speed=1.5", |s| {
        let _ = flowery(s);
    });
    assert!(flowery(&format!("ftts://{}", "😀".repeat(1025))).is_err());
    assert!(flowery("ftts://test?cookie=private").is_err());
}
