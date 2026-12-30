use media::{Detection, Hints, detect, open};
use std::io::Cursor;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use std::{fs, thread};

const CAMPAIGN: Duration = Duration::from_secs(60);
const RSS_KIB: u64 = 384 * 1024;
const MAX_BLOCKS: usize = 4096;

fn random(state: &mut u64) -> usize {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    *state as usize
}

fn campaign(names: &[&str], probe: &str) {
    let done = Arc::new(AtomicBool::new(false));
    let flag = done.clone();
    let start = Instant::now();
    let timer = thread::spawn(move || {
        while !flag.load(Ordering::Relaxed) {
            if start.elapsed() > CAMPAIGN + Duration::from_secs(10) {
                eprintln!("Mutation timed out");
                std::process::exit(1);
            }
            thread::sleep(Duration::from_millis(100));
        }
    });
    let inputs: Vec<_> = names
        .iter()
        .map(|name| {
            fs::read(format!("../../target/media/bench/input/{name}")).expect("reading the fixture")
        })
        .collect();
    let mut seed = 0x5eed_2026_d15c_0a11;
    let mut bytes = Vec::new();
    let mut total = 0;
    let mut max_rss = 0;
    while start.elapsed() < CAMPAIGN {
        let index = total % names.len();
        let name = names[index];
        bytes.clone_from(&inputs[index]);
        let n = bytes.len();
        for _ in 0..1 + random(&mut seed) % 8 {
            let at = random(&mut seed) % if total % 2 == 0 { n.min(1024) } else { n };
            bytes[at] ^= 1 << (random(&mut seed) % 8);
        }
        if total % 3 == 0 {
            bytes.truncate(random(&mut seed) % n)
        }
        let hints = Hints {
            identifier: name,
            extension: name.rsplit('.').next(),
            ..Hints::default()
        };
        let result = detect(&mut Cursor::new(bytes.as_slice()), hints);
        let kind = match result {
            Ok(Detection::Track { probe: found, .. }) if total % 2 == 0 => found,
            _ => probe,
        };
        if let Ok(mut r) = open(kind, Cursor::new(bytes.as_slice())) {
            if total % 4 == 0 {
                let target = if total % 8 == 0 {
                    u64::MAX
                } else {
                    random(&mut seed) as u64 % 5000
                };
                let _ = r.seek(target);
            }
            for i in 0..=MAX_BLOCKS {
                if !matches!(r.next_block(), Ok(Some(_))) {
                    break;
                }
                assert!(i < MAX_BLOCKS, "{name} mutation {total}");
            }
        }
        if total % 128 == 0 {
            let status = fs::read_to_string("/proc/self/status").expect("process status");
            let peak = status
                .lines()
                .find(|line| line.starts_with("VmHWM:"))
                .expect("VmHWM line")
                .split_whitespace()
                .nth(1)
                .expect("VmHWM value")
                .parse::<u64>()
                .expect("peak in KiB");
            max_rss = max_rss.max(peak);
            assert!(peak < RSS_KIB, "{name} peak RSS {peak} KiB");
        }
        total += 1;
    }
    done.store(true, Ordering::Relaxed);
    timer.join().expect("end of monitoring");
    println!(
        "{probe} {names:?} {total} mutations in {:.1} s, process peak {max_rss} KiB",
        start.elapsed().as_secs_f32()
    );
    assert!(total >= names.len());
}
macro_rules! mutations {
    ($($name:ident => $probe:literal, $files:expr;)+) => {$(
        #[test]
        #[ignore = "Docker fixtures, 60 seconds per format"]
        fn $name() { campaign($files, $probe) }
    )+};
}
mutations! {
    wave => "wav", &["test.wav", "pcm24.wav", "pcm32.wav", "odd.wav"];
    matroska => "matroska/webm", &["audio.webm", "vorbis.webm", "aac.mka"];
    mp4 => "mp4", &["audio.m4a", "he29.m4a"];
    fragmented => "mp4", &["indexed.mp4", "one.mp4", "three.mp4", "dash.mp4"];
    flac => "flac", &["audio.flac", "six.flac", "table.flac", "eight.flac"];
    ogg => "ogg", &["opus.ogg", "vorbis.ogg", "flac.ogg", "chain-vorbis.ogg", "dtx.ogg"];
    mp3 => "mp3", &["cbr.mp3", "vbr.mp3", "mono.mp3", "speech.mp3"];
    adts => "adts", &["aac.aac", "he5.aac", "he29.aac", "six.aac"];
    ts => "mpegts-adts", &["audio.ts"];
    m3u => "m3u", &["radio.m3u", "master.m3u"];
    pls => "pls", &["eleven.pls", "list.pls"];
    plain => "plain", &["plain.txt", "cr.txt"];
}
