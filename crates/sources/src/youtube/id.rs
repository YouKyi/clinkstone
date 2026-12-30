use super::*;

#[derive(Debug, PartialEq)]
pub(super) enum Target {
    Empty,
    Video(String),
    Search(String),
    Videos(String),
    Playlist(String, Option<String>),
    Mix(String, String),
}

fn valid(s: &str) -> bool {
    s.bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}
pub(super) fn video_id(s: &str) -> bool {
    s.len() == 11 && valid(s)
}

fn watch(v: &str, list: Option<String>) -> Target {
    let Some(id) = v.get(..11).filter(|s| video_id(s)) else {
        return Target::Empty;
    };
    match list {
        Some(list) if list.starts_with("RD") => Target::Mix(list, id.into()),
        Some(list) if !["LL", "WL", "LM"].iter().any(|p| list.starts_with(p)) => {
            Target::Playlist(list, Some(id.into()))
        }
        _ => Target::Video(id.into()),
    }
}

pub(super) fn parse(raw: &str, options: &Options) -> Result<Option<Target>, TrackError> {
    if raw.len() > http::MAX_IDENTIFIER {
        return Err(fail("Not a valid URL."));
    }
    if let Some(q) = raw
        .strip_prefix("ytsearch:")
        .or_else(|| raw.strip_prefix("ytmsearch:"))
    {
        let q = q.trim_matches(|c| c <= '\u{20}');
        return Ok(options.allow_search.then(|| {
            if q.is_empty() {
                Target::Empty
            } else {
                Target::Search(q.into())
            }
        }));
    }
    if raw.contains(['\n', '\r', '\u{85}', '\u{2028}', '\u{2029}']) {
        return Ok(None);
    }
    if options.allow_direct_video_ids && video_id(raw) {
        return Ok(Some(Target::Video(raw.into())));
    }
    if options.allow_direct_playlist_ids
        && (raw.starts_with("PL")
            || raw.starts_with("UU")
            || options.builtin && (raw.starts_with("LL") || raw.starts_with("FL")))
        && raw.len() > 2
        && valid(raw)
    {
        return Ok(Some(Target::Playlist(raw.into(), None)));
    }
    let rest = raw
        .strip_prefix("https://")
        .or_else(|| raw.strip_prefix("http://"))
        .unwrap_or(raw);
    let Some((domain, path)) = rest.split_once('/') else {
        return Ok(None);
    };
    if matches!(domain, "youtu.be" | "www.youtu.be") {
        return Ok(Some(watch(path, None)));
    }
    if !matches!(
        domain,
        "youtube.com" | "www.youtube.com" | "m.youtube.com" | "music.youtube.com"
    ) {
        return Ok(None);
    }
    let full = if rest == raw {
        format!("https://{raw}")
    } else {
        raw.to_owned()
    };
    let absolute = http::resolve("https://www.youtube.com/", &full).map_err(|_| {
        let safe = if full.contains('?')
            && !full.split_once('?').is_some_and(|(_, q)| {
                q.starts_with("v=")
                    && q[2..]
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b" -_".contains(&b))
            }) {
            "<redacted>"
        } else {
            &full
        };
        fail(format!("Not a valid URL: {safe}"))
    })?;
    let url = Url::parse(&absolute).map_err(|_| fail("Not a valid URL."))?;
    let param = |name: &str| {
        url.query()?
            .split(['&', ';'])
            .filter(|p| p.contains('='))
            .flat_map(|p| url::form_urlencoded::parse(p.as_bytes()))
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.into_owned())
    };
    let target = match url.path() {
        "/watch" => param("v").map(|v| watch(&v, param("list"))),
        "/playlist" => param("list").map(|id| match id.strip_prefix("RD") {
            Some(video) => Target::Mix(id.clone(), video.into()),
            None => Target::Playlist(id, None),
        }),
        "/watch_videos" => param("video_ids").map(Target::Videos),
        _ => ["shorts/", "live/", "embed/"]
            .into_iter()
            .find_map(|p| path.strip_prefix(p))
            .map(|s| watch(s, None)),
    };
    Ok(target)
}

#[cfg(test)]
mod tests {
    use super::{Target::*, *};
    #[test]
    fn precedence() {
        let mut opt = Options::default();
        for (s, target) in [
            ("ytsearch:\t ab\n", Some(Search("ab".into()))),
            ("ytmsearch:", Some(Empty)),
            ("YTSEARCH:abc", None),
            ("PLabcdefghi", Some(Video("PLabcdefghi".into()))),
            ("PLx", Some(Playlist("PLx".into(), None))),
            ("youtu.be/", Some(Empty)),
            (
                "youtu.be/0123456789A?list=x",
                Some(Video("0123456789A".into())),
            ),
            (
                "youtube.com/embed/videoseries?list=PLx",
                Some(Video("videoseries".into())),
            ),
            (
                "youtube.com/watch?v=0123456789AB;v=xx&list&list=PL%2B+xx",
                Some(Playlist("PL+ xx".into(), Some("0123456789A".into()))),
            ),
            (
                "m.youtube.com/watch?v=0123456789A&list=LLx",
                Some(Video("0123456789A".into())),
            ),
            (
                "music.youtube.com/playlist?list=RDMMabc",
                Some(Mix("RDMMabc".into(), "MMabc".into())),
            ),
            ("HTTPS://youtube.com/watch?v=0123456789A", None),
            ("youtube.com/watch?list=x", None),
            ("youtube.com/watch?v=0123456789é", Some(Empty)),
            (
                "youtube.com/playlist?list=",
                Some(Playlist(String::new(), None)),
            ),
        ] {
            assert_eq!(parse(s, &opt).expect("id"), target, "{s}")
        }
        assert_eq!(
            parse("youtube.com/watch?v=a b", &opt)
                .expect_err("space")
                .message,
            "Not a valid URL: https://youtube.com/watch?v=a b"
        );
        assert_eq!(parse("FLlegacy", &opt).expect("plugin"), None);
        opt.builtin = true;
        for raw in ["LLlegacy", "FLlegacy"] {
            assert_eq!(
                parse(raw, &opt).expect("embedded"),
                Some(Playlist(raw.into(), None))
            );
        }
        opt.allow_direct_video_ids = false;
        assert!(matches!(parse("PLabcdefghi", &opt), Ok(Some(Playlist(..)))));
        opt.allow_search = false;
        assert_eq!(parse("ytsearch:x", &opt).expect("off"), None);
    }
}
