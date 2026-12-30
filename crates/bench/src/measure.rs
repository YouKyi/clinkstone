//! Paced traffic on the container loopback, with a single persistent connection.
use super::Result;
use std::{
    io::{Read, Write},
    net::TcpStream,
    time::{Duration, Instant},
};

pub fn run() -> Result<()> {
    let count = 10_000;
    let wait = Duration::from_secs(2);
    let mut stream = TcpStream::connect_timeout(&"127.0.0.1:2333".parse()?, wait)?;
    stream.set_read_timeout(Some(wait))?;
    stream.set_write_timeout(Some(wait))?;
    stream.set_nodelay(true)?;
    let request = format!(
        "GET /version HTTP/1.1\r\nHost: localhost\r\nAuthorization: {}\r\n\r\n",
        std::env::var("BENCH_PASSWORD")?
    );
    let mut sample = Vec::with_capacity(count);
    let mut buf = [0; 2048];
    let start = Instant::now();
    for i in 0..count {
        let deadline = start + Duration::from_millis(i as u64);
        std::thread::sleep(deadline.saturating_duration_since(Instant::now()));
        let t = Instant::now();
        stream.write_all(request.as_bytes())?;
        let mut len = 0;
        while !buf[..len].ends_with(b"\r\n\r\n4.3.0") {
            let n = stream.read(&mut buf[len..])?;
            if n == 0 || t.elapsed() > wait {
                return Err("/version response missing or incorrect".into());
            }
            len += n;
        }
        if !buf.starts_with(b"HTTP/1.1 200 ") {
            return Err("Unexpected status".into());
        }
        sample.push(t.elapsed().as_micros());
    }
    let elapsed = start.elapsed().as_secs_f64();
    sample.sort_unstable();
    println!(
        "{count} requests, {:.1} req/s, median {} µs, p95 {} µs, p99 {} µs",
        count as f64 / elapsed,
        sample[count / 2],
        sample[count * 95 / 100],
        sample[count * 99 / 100]
    );
    Ok(())
}
