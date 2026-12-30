use crate::{Bytes, Channel, Journal, Kind, gateway::headers};
use anyhow::{Result, ensure};
use std::{
    net::{IpAddr, SocketAddr},
    sync::Arc,
    time::Duration,
};
use tokio::{
    io::{AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    sync::Notify,
    task::JoinSet,
    time::timeout,
};

const SIZE: usize = 160;
const PAGE: usize = 28 + SIZE;
const IO: Duration = Duration::from_secs(10);

pub fn marker(n: u32) -> [u8; SIZE] {
    let mut packet = [0x55; SIZE];
    packet[0] = 0xfc;
    packet[1..5].copy_from_slice(&n.to_be_bytes());
    packet
}

pub fn position(opus: &[u8]) -> Result<u32> {
    ensure!(opus.len() == SIZE, "unexpected marker size {}", opus.len());
    let n = u32::from_be_bytes(opus[1..5].try_into()?);
    ensure!(opus == marker(n), "corrupted marker at {n}");
    Ok(n)
}

fn crc(data: &[u8]) -> u32 {
    let mut crc = 0u32;
    for &byte in data {
        crc ^= (byte as u32) << 24;
        for _ in 0..8 {
            crc = (crc << 1) ^ if crc >> 31 == 1 { 0x04c11db7 } else { 0 };
        }
    }
    crc
}

fn page(ogg: &mut Vec<u8>, n: u32, flags: u8, data: &[u8]) {
    let start = ogg.len();
    ogg.extend(b"OggS");
    ogg.extend([0, flags]);
    ogg.extend((u64::from(n.saturating_sub(1)) * 960).to_le_bytes());
    ogg.extend(1u32.to_le_bytes());
    ogg.extend(n.to_le_bytes());
    ogg.extend([0, 0, 0, 0, 1, data.len() as u8]);
    ogg.extend(data);
    let sum = crc(&ogg[start..]);
    ogg[start + 22..start + 26].copy_from_slice(&sum.to_le_bytes());
}

pub fn ogg(frames: u32) -> Result<Bytes> {
    ensure!(
        (1..=100_000).contains(&frames),
        "track duration out of bounds"
    );
    let mut out = Vec::with_capacity(frames as usize * PAGE + 128);
    page(
        &mut out,
        0,
        2,
        b"OpusHead\x01\x02\x00\x00\x80\xbb\x00\x00\x00\x00\x00",
    );
    page(&mut out, 1, 0, b"OpusTags\x00\x00\x00\x00\x00\x00\x00\x00");
    for i in 0..frames {
        page(
            &mut out,
            i + 2,
            if i + 1 == frames { 4 } else { 0 },
            &marker(i),
        );
    }
    Ok(out.into())
}

/// Suspends the HTTP response after the given page to cause an empty buffer.
#[derive(Clone)]
pub struct Gate {
    pub after: u32,
    pub resume: Arc<Notify>,
}

pub struct Track {
    pub addr: SocketAddr,
    _tasks: JoinSet<()>,
}
impl Track {
    pub async fn serve(ip: IpAddr, frames: u32, gate: Option<Gate>, log: Journal) -> Result<Self> {
        let data = ogg(frames)?;
        let tcp = TcpListener::bind((ip, 0)).await?;
        let addr = tcp.local_addr()?;
        let mut tasks = JoinSet::new();
        tasks.spawn(async move {
            let mut active = JoinSet::new();
            for _ in 0..128 {
                while active.try_join_next().is_some() {}
                let Ok(Ok((stream, _))) = timeout(Duration::from_secs(900), tcp.accept()).await
                else {
                    break;
                };
                if active.len() >= 8 {
                    continue;
                }
                let (data, gate, log) = (data.clone(), gate.clone(), log.clone());
                active.spawn(async move {
                    let _ = serve_request(stream, data, gate, &log).await;
                });
            }
        });
        Ok(Self {
            addr,
            _tasks: tasks,
        })
    }
}

async fn serve_request(
    stream: TcpStream,
    data: Bytes,
    gate: Option<Gate>,
    log: &Journal,
) -> Result<()> {
    let mut stream = BufReader::new(stream);
    let request = headers(&mut stream).await?;
    let text = std::str::from_utf8(&request)?;
    let head = text.starts_with("HEAD ");
    ensure!(head || text.starts_with("GET "), "HTTP method");
    let mut range = None;
    for line in text.lines() {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        ensure!(
            !name.eq_ignore_ascii_case("authorization") && !name.eq_ignore_ascii_case("cookie"),
            "unexpected header"
        );
        if name.eq_ignore_ascii_case("range") {
            range = value
                .trim()
                .strip_prefix("bytes=")
                .and_then(|v| v.split_once('-'));
        }
    }
    let len = data.len();
    let mut start = 0;
    let mut end = len;
    let mut status = "200 OK".to_owned();
    if let Some((from, to)) = range {
        start = from.parse()?;
        if !to.is_empty() {
            end = to.parse::<usize>()?.saturating_add(1).min(len);
        }
        ensure!(start < end, "invalid HTTP range");
        status = format!(
            "206 Partial Content\r\nContent-Range: bytes {start}-{}/{len}",
            end - 1
        );
    }
    log.record(Channel::Track, false, Kind::Raw, request)?;
    // With a known size, lavaplayer reads the whole track before playback to build its index.
    let size = if gate.is_none() {
        format!(
            "Accept-Ranges: bytes\r\nContent-Length: {}\r\n",
            end - start
        )
    } else {
        String::new()
    };
    let response =
        format!("HTTP/1.1 {status}\r\nContent-Type: audio/ogg\r\n{size}Connection: close\r\n\r\n");
    timeout(IO, stream.write_all(response.as_bytes())).await??;
    log.record(Channel::Track, true, Kind::Raw, response)?;
    if !head {
        if let Some(gate) = gate {
            let at = len.saturating_sub((len / PAGE).saturating_sub(gate.after as usize) * PAGE);
            if start < at && at < end {
                timeout(IO, stream.write_all(&data[start..at])).await??;
                log.record(Channel::Track, true, Kind::Raw, data.slice(start..at))?;
                timeout(IO, gate.resume.notified()).await?;
                start = at;
            }
        }
        timeout(IO, stream.write_all(&data[start..end])).await??;
        log.record(Channel::Track, true, Kind::Raw, data.slice(start..end))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pages_and_markers() -> Result<()> {
        let bytes = ogg(3)?;
        let mut stream = &bytes[..];
        for i in 0..5 {
            let (page, rest) = stream.split_at(28 + stream[27] as usize);
            let mut p = page.to_vec();
            p[22..26].fill(0);
            assert_eq!(crc(&p).to_le_bytes(), page[22..26]);
            if i >= 2 {
                assert_eq!(position(&page[28..])?, i - 2);
            }
            stream = rest;
        }
        assert!(stream.is_empty());
        Ok(())
    }
}
