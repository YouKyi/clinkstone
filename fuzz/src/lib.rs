//! What each target does with an input. An invalid input must give an error,
//! never a panic, and cost less than one second of computation.
mod http;
mod mls;

use base64::{Engine, engine::general_purpose::STANDARD};
use media::{Block, Format, Hints};
use player::{Quality, filters::*};
use rustix::time::{ClockId, clock_gettime};
use std::{io::Cursor, sync::atomic::AtomicU64, sync::atomic::Ordering::Relaxed, time::Duration};
use track::EncodedTrack;

const MAX_TIME: Duration = Duration::from_secs(1);

fn cpu() -> Duration {
    let t = clock_gettime(ClockId::ProcessCPUTime);
    Duration::new(t.tv_sec as u64, t.tv_nsec as u32)
}
fn status(field: &str) -> u64 {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            let line = s.lines().find(|l| l.starts_with(field))?;
            line.split_whitespace().nth(1)?.parse().ok()
        })
        .unwrap_or_default()
}

/// The time is CPU time: the machine load changes nothing.
/// With LVRS_MEASURE, prints each new maximum of time and resident memory.
pub fn guard(run: impl FnOnce()) {
    static MEASURE: std::sync::LazyLock<bool> =
        std::sync::LazyLock::new(|| std::env::var_os("LVRS_MEASURE").is_some());
    static MAX: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];
    let before = MEASURE.then(|| {
        let _ = std::fs::write("/proc/self/clear_refs", "5");
        status("VmRSS:")
    });
    let start = cpu();
    run();
    let spent = cpu() - start;
    if let Some(before) = before {
        let us = spent.as_micros() as u64;
        let kib = status("VmHWM:").saturating_sub(before);
        let slower = MAX[0].fetch_max(us, Relaxed) < us;
        if MAX[1].fetch_max(kib, Relaxed) < kib || slower {
            eprintln!("MEASURE {us} µs {kib} KiB");
        }
    }
    assert!(spent < MAX_TIME, "{spent:?} of computation for one input");
}

/// Packets preceded by their size on two bytes.
fn packets(mut data: &[u8]) -> Vec<&[u8]> {
    let mut list = Vec::new();
    while let Some((size, rest)) = data.split_first_chunk::<2>()
        && list.len() < 64
    {
        let n = usize::from(u16::from_be_bytes(*size)).min(rest.len());
        list.push(&rest[..n]);
        data = &rest[n..];
    }
    list
}

fn container(probe: &str, data: &[u8]) {
    // The last byte chooses the seek: a real fixture remains a seed as is.
    let Some((&last, data)) = data.split_last() else {
        return;
    };
    let seek = match last % 4 {
        0 => None,
        1 => Some(u64::from(last) * 20),
        2 => Some(u64::from(last) << 24),
        _ => Some(u64::MAX),
    };
    media::fuzz::container(probe, seek, data);
}

fn detect(data: &[u8]) {
    for extension in [None, Some("m3u"), Some("pls"), Some("mp3")] {
        let hints = Hints {
            identifier: "http://example.invalid/a",
            extension,
            ..Hints::default()
        };
        let _ = media::detect(&mut Cursor::new(data), hints);
    }
}

fn number(data: &mut &[u8]) -> f32 {
    let Some((n, rest)) = data.split_first_chunk() else {
        return 1.;
    };
    *data = rest;
    // The server rejects infinite values and NaN before the player.
    Some(f32::from_le_bytes(*n))
        .filter(|x| x.is_finite())
        .unwrap_or(1.)
}

fn filters(mask: u8, data: &mut &[u8]) -> Filters {
    let mut f = Filters::default();
    if mask & 1 != 0 {
        f.volume = Some(number(data));
        f.equalizer = Some(std::array::from_fn(|_| number(data)));
    }
    if mask & 2 != 0 {
        f.timescale = Some(Timescale {
            speed: number(data).into(),
            pitch: number(data).into(),
            rate: number(data).into(),
        });
    }
    if mask & 4 != 0 {
        f.karaoke = Some(Karaoke {
            level: number(data),
            mono_level: number(data),
            filter_band: number(data),
            filter_width: number(data),
        });
    }
    if mask & 8 != 0 {
        let mut wave = || {
            Some(Modulation {
                frequency: number(data),
                depth: number(data),
            })
        };
        f.tremolo = wave();
        f.vibrato = wave();
    }
    if mask & 16 != 0 {
        f.rotation_hz = Some(number(data).into());
        f.low_pass = Some(LowPass {
            smoothing: number(data),
        });
    }
    f
}

/// Three header bytes: quality and channels, filters, seek.
fn pipeline(opus: bool, data: &[u8]) {
    let Some((&[head, mask, seek], mut data)) = data.split_first_chunk::<3>() else {
        return;
    };
    let quality = [Quality::Low, Quality::Medium, Quality::High][usize::from(head & 3) % 3];
    let filters = filters(mask, &mut data);
    let mut channels = head >> 2 & 15;
    let mut rate = 48000;
    if !opus {
        let Some((n, rest)) = data.split_first_chunk() else {
            return;
        };
        rate = u32::from_le_bytes(*n);
        data = rest;
    }
    let mut samples = Vec::new();
    let list = packets(data);
    for p in &list {
        samples.push(
            p.chunks_exact(4)
                .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
                .collect::<Vec<_>>(),
        );
    }
    let blocks = list.iter().zip(&samples).enumerate().map(|(i, (p, s))| {
        // A chained stream changes format during playback.
        if p.len() == 1 {
            channels = p[0] & 15;
        }
        let format = Format {
            sample_rate: rate,
            channels,
        };
        let block = if opus {
            Block::Opus(p)
        } else {
            let n = s.len() - s.len() % usize::from(channels.max(1));
            if i == 63 {
                Block::F32(s)
            } else {
                Block::F32(&s[..n])
            }
        };
        (format, block)
    });
    player::fuzz::pipeline(quality, filters, u64::from(seek) * 20, blocks);
}

fn encoded(data: &[u8]) {
    let text = match data.split_first() {
        Some((b'=', text)) => String::from_utf8_lossy(text).into_owned(),
        _ => STANDARD.encode(data),
    };
    let Ok(track) = EncodedTrack::decode(&text) else {
        return;
    };
    let _ = track.probe_info();
    if let Ok(again) = track.encode() {
        assert_eq!(EncodedTrack::decode(&again).as_ref(), Ok(&track));
    }
}

pub fn run(target: &str, data: &[u8]) {
    let (kind, rest) = data
        .split_first()
        .map_or((0, data), |(k, rest)| (k.wrapping_sub(b'0'), rest));
    let text = || String::from_utf8_lossy(rest);
    match target {
        "wav" | "mp4" | "flac" | "ogg" | "mp3" | "adts" => container(target, data),
        "matroska" => container("matroska/webm", data),
        "mpegts" => container("mpegts-adts", data),
        "lists" => detect(data),
        "vorbis" => media::fuzz::codec(true, &packets(data)),
        "aac" => media::fuzz::codec(false, &packets(data)),
        "opus" => pipeline(true, data),
        "pcm" => pipeline(false, data),
        "track" => encoded(data),
        "http" => http::run(data),
        "url" => sources::fuzz::url(&String::from_utf8_lossy(data)),
        "json" => sources::fuzz::json(data),
        "hls" => sources::fuzz::hls(&String::from_utf8_lossy(data)),
        "plugin" => sources::native::fuzz(data),
        "bandcamp" => sources::fuzz::bandcamp(kind, &text()),
        "niconico" => sources::fuzz::niconico(kind, &text()),
        "twitch" => sources::fuzz::twitch(kind, &text()),
        "vimeo" => sources::fuzz::vimeo(kind, &text()),
        "soundcloud" => sources::fuzz::soundcloud(kind, &text()),
        "youtube" => sources::fuzz::youtube(kind, rest),
        "gateway" => voice::fuzz::gateway(data),
        "discovery" => voice::fuzz::wire(0, data),
        "wire" => voice::fuzz::wire(1 + kind % 3, rest),
        "mls" => mls::run(data),
        _ => panic!("unknown target"),
    }
}
