use super::*;

const LIMIT: u64 = 1 << 20;
const NO_LINKS: &str = "The playlist file contains no links.";

fn url(s: &str) -> bool {
    ["http://", "https://", "icy://"]
        .iter()
        .any(|prefix| s.starts_with(prefix))
}
fn reference(id: &str, title: Option<&str>, probe_info: Option<&'static str>) -> Detection {
    Detection::Reference {
        identifier: id.to_owned(),
        title: title.map(str::to_owned),
        probe_info,
    }
}

pub(super) fn probe(name: &str, s: &mut Stream<'_>, info: TrackInfo) -> io::Result<Detection> {
    let n = match name {
        "pls" => 10,
        "plain" => 6,
        _ => 7,
    };
    let mut data = sized(s, n, n)?;
    require(match name {
        "pls" => data[0] == b'[' && &data[2..] == b"laylist]",
        "plain" => matches!(&data[..], b"http:/" | b"https:" | b"icy://"),
        _ => matches!(&data[..], b"#EXTM3U" | b"#EXTINF"),
    })?;
    s.take(LIMIT + 1 - n as u64).read_to_end(&mut data)?;
    require(data.len() as u64 <= LIMIT)?;
    let text = String::from_utf8_lossy(&data);
    let lines = || {
        text.split('\n')
            .map(|l| l.trim_matches(|c: char| c.is_ascii_whitespace()))
            .filter(|l| !l.is_empty())
    };
    let valid = |s: &str| !s.contains(['\r', '\u{85}', '\u{2028}', '\u{2029}']);
    if name == "plain" {
        require(url(&text))?;
        return lines()
            .find(|l| url(l) && valid(l))
            .map(|l| reference(l, None, None))
            .ok_or_else(|| refused(NO_LINKS));
    }
    if name == "pls" {
        let mut file = None;
        for l in lines().filter(|l| valid(l)) {
            if let Some((key, value)) = l.strip_prefix("File").and_then(|s| s.split_once('='))
                && !key.is_empty()
                && key.bytes().all(|b| b.is_ascii_digit())
                && url(value)
                && file.is_none_or(|(old, _)| old == key || key == "1")
            {
                file = Some((key, value));
            }
        }
        let (key, value) = file.ok_or_else(|| refused(NO_LINKS))?;
        let title = lines()
            .filter(|l| valid(l))
            .filter_map(|l| l.strip_prefix("Title")?.split_once('='))
            .filter(|(k, _)| *k == key)
            .map(|(_, v)| v)
            .next_back()
            .unwrap_or(TITLE);
        return Ok(reference(value, Some(title), None));
    }
    // EXTINF alone is also used for radios. An explicit HLS marker or a TS segment
    // distinguishes a segment list from a link list (PL-004).
    let hls = lines().any(|l| l.starts_with("#EXT-X-"));
    let mut entry = false;
    let mut title = None;
    let mut link = None;
    for l in lines() {
        if l.starts_with('#') {
            if l.starts_with("#EXTINF") {
                title = l.split_once(',').map(|(_, v)| v)
            }
            entry |= l.starts_with("#EXTINF:") || l.starts_with("#EXT-X-STREAM-INF:");
            continue;
        }
        if entry
            && (hls
                || l.split(['?', '#'])
                    .next()
                    .is_some_and(|v| v.ends_with(".ts")))
        {
            return Ok(if url(&info.identifier) {
                Detection::Track {
                    probe: "m3u",
                    parameters: Some("hls-outer"),
                    info,
                }
            } else {
                reference(l, Some(&info.title), Some("m3u|hls-inner"))
            });
        }
        if link.is_none() && url(l) {
            link = Some((l, title))
        }
        title = None;
        entry = false;
    }
    link.map(|(l, t)| reference(l, t, None))
        .ok_or_else(|| refused(NO_LINKS))
}
