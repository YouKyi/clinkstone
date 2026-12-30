use super::*;
use crate::{Sources, tls_roots};
use std::time::Duration;
use tokio::{runtime::Handle, time::timeout};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "NASA launch noise, manual command reference/soundcloud/live"]
async fn launch() {
    if std::env::var("SC_LIVE").as_deref() != Ok("1") {
        return;
    }
    let client = Client::new(tls_roots().expect("TLS"), Default::default());
    let mut m = Sources::new(
        client.clone(),
        crate::Config {
            http: false,
            ..Default::default()
        },
    )
    .expect("sources");
    m.builtins.push(new(
        client,
        Config {
            frame_buffer_duration_ms: 1000,
            ..Default::default()
        },
    ));
    let found = match m.load("scsearch[0,1]:delta iv launch").await {
        Ok(LoadResult::Search(v)) => !v.is_empty(),
        Err(e) => {
            eprintln!("Search failed, {}", e.message);
            false
        }
        _ => false,
    };
    eprintln!("Non-empty search = {found}");
    let track = match m.load("https://soundcloud.com/nasa/delta-iv-launch").await {
        Ok(LoadResult::Track(t)) => t,
        Ok(_) => panic!("Track missing"),
        Err(e) => {
            // Never display a media address or its parameters.
            if let Some(reason) = e.causes.last().filter(|s| {
                s.starts_with("java.io.IOException: Invalid status code for video page response: ")
                    || s.starts_with("java.net.SocketTimeoutException:")
                    || s.starts_with("com.sedmelluq.discord.lavaplayer.tools.FriendlyException:")
            }) {
                eprintln!("{reason}");
            }
            panic!("NASA loading failed, {}", e.message);
        }
    };
    assert!(track.info.author.eq_ignore_ascii_case("nasa"));
    assert!(track.info.title.to_lowercase().contains("delta iv"));
    let (on, guard) = Playback::new(Handle::current());
    let task = tokio::task::spawn_blocking(move || -> Result<usize> {
        let mut reader = m.open(&track, &on)?;
        let mut elapsed = 0.0;
        for n in 1..=1000 {
            let count = match reader.next_block()? {
                Some(media::Block::I16(s)) => s.len(),
                Some(media::Block::F32(s)) => s.len(),
                Some(media::Block::Opus(p)) => {
                    opus::packet::get_nb_samples(p, 48000).expect("Opus") * 2
                }
                None => break,
            };
            let format = reader.format();
            elapsed += count as f64 / f64::from(format.channels) / f64::from(format.sample_rate);
            if elapsed >= 2.0 {
                return Ok(n);
            }
        }
        panic!("Less than two seconds")
    });
    let outcome = timeout(Duration::from_secs(30), task).await;
    drop(guard);
    match outcome.expect("timeout").expect("thread") {
        Ok(n) => eprintln!("NASA, two seconds read in {n} blocks"),
        Err(e) => panic!("Playback failed, {}", e.message),
    }
    assert!(found, "search empty or failed");
}
