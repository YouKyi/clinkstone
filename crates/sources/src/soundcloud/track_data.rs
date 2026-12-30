use super::*;
use track::TrackInfo;

const DRM: &str = "This track is DRM-protected by SoundCloud and cannot be played.";
const FORMATS: [(&str, &str, &str); 4] = [
    ("hls", "audio/ogg", "O:"),
    ("hls", "audio/mpeg", "U:"),
    ("progressive", "audio/mpeg", "M:"),
    ("hls", "audio/mp4", "A:"),
];

fn identifier(v: &Value) -> Result<String> {
    let mut chosen = None;
    let mut any = false;
    let mut encrypted = true;
    for t in data::values(&v["media"]["transcodings"]) {
        let f = &t["format"];
        let protocol = f["protocol"].as_str().unwrap_or_default();
        let mime = f["mime_type"].as_str().unwrap_or_default();
        let url = t["url"].as_str().unwrap_or_default();
        if protocol.is_empty() || mime.is_empty() || url.is_empty() {
            tracing::warn!(target: "com.sedmelluq.discord.lavaplayer.source.soundcloud.DefaultSoundCloudDataReader", "Incomplete SoundCloud transcoding.");
            continue;
        }
        any = true;
        encrypted &= protocol.contains("encrypted");
        let base = mime.split(';').next().unwrap_or_default();
        if let Some(index) = FORMATS
            .iter()
            .position(|&(p, m, _)| p == protocol && m == base)
            && chosen.is_none_or(|(best, _)| index < best)
        {
            chosen = Some((index, url));
        }
    }
    if let Some((index, url)) = chosen {
        if url.len() + 2 > MAX_IDENTIFIER {
            return Err(fault("java.io.IOException: URI too long"));
        }
        Ok(format!("{}{url}", FORMATS[index].2))
    } else if any && encrypted {
        Err(TrackError::new(Severity::Common, DRM).because(Reason::Denied))
    } else {
        Err(
            fault("java.lang.RuntimeException: Did not detect any supported formats").because(
                if v["policy"] == "BLOCK" || v["sharing"] == "private" {
                    Reason::Denied
                } else {
                    Reason::Changed
                },
            ),
        )
    }
}
pub(super) fn track(v: &Value) -> Result<Track> {
    let identifier = identifier(v)?;
    let duration = &v["full_duration"];
    if duration.is_null() {
        return Err(fault(
            "java.lang.NullPointerException: Cannot invoke \"java.lang.Integer.intValue()\" because the return value of \"com.sedmelluq.discord.lavaplayer.tools.JsonBrowser.as(java.lang.Class)\" is null",
        ));
    }
    let number = data::number(duration, i64::MAX);
    let duration = i32::try_from(number).map_err(|_| {
        runtime(fault(&format!(
            "com.fasterxml.jackson.core.exc.InputCoercionException: Numeric value ({number}) out of range of int (-2147483648 - 2147483647)"
        )))
    })?;
    let artwork_url = data::text(&v["artwork_url"])
        .or_else(|| data::text(&v["user"]["avatar_url"]))
        .ok_or_else(||fault(
            "java.lang.NullPointerException: Cannot invoke \"String.replace(java.lang.CharSequence, java.lang.CharSequence)\" because the return value of \"com.sedmelluq.discord.lavaplayer.tools.JsonBrowser.text()\" is null"
        ))?;
    Ok(Track {
        source_name: "soundcloud".into(),
        source_data: Vec::new(),
        position: 0,
        info: TrackInfo {
            identifier,
            title: data::text(&v["title"]).unwrap_or_default(),
            author: data::text(&v["user"]["username"]).unwrap_or_default(),
            length: duration.into(),
            is_stream: false,
            uri: data::text(&v["permalink_url"]),
            artwork_url: Some(artwork_url.replace("large.jpg", "original.jpg")),
            isrc: data::text(&v["publisher_metadata"]["isrc"]),
        },
    })
}
pub(super) fn playable(v: &Value, playlist: Option<&str>) -> Option<Track> {
    match track(v) {
        // Even in modified UTF, one UTF-8 byte gives at most two bytes (NUL).
        Ok(track)
            if crate::loads::track_size(&track) <= u16::MAX as usize / 2
                || track.encode().is_ok() =>
        {
            Some(track)
        }
        _ => {
            if let Some(name) = playlist {
                tracing::error!(target: "com.sedmelluq.discord.lavaplayer.source.soundcloud.DefaultSoundCloudPlaylistLoader", "In soundcloud playlist {}, failed to load track", name);
            } else {
                tracing::warn!(target: "com.sedmelluq.discord.lavaplayer.source.soundcloud.SoundCloudAudioSourceManager", "Skipping an unplayable SoundCloud track.");
            }
            None
        }
    }
}
