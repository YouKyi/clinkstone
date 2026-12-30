use super::Result;
use std::io::{self, Read};

fn normalize(line: &str, native: bool) -> Result<String> {
    let (head, rest) = line.split_once(" --- [Lavalink] [").ok_or("log columns")?;
    let (thread, rest) = rest.split_once("] ").ok_or("thread name")?;
    let (logger, body) = rest.split_once(" : ").ok_or("log column")?;
    let mut fields = head.split_whitespace();
    let time = fields.next().ok_or("time")?;
    let level = fields.next().ok_or("level")?;
    if time.len() != 24
        || !time.ends_with('Z')
        || !time.contains('T')
        || thread.len() != 15
        || logger.len() != 40
        || fields.next().and_then(|s| s.parse::<u32>().ok()).is_none()
    {
        return Err("log column format".into());
    }
    let mut message = body
        .replace("reference:2333", "server:2333")
        .replace("candidate:2333", "server:2333");
    for sep in [
        "client=",
        "Authorization missing for ",
        "Authorization failed for ",
    ] {
        if let Some((before, after)) = message.split_once(sep) {
            let end = after.find([',', ' ']).unwrap_or(after.len());
            after[..end].parse::<std::net::IpAddr>()?;
            message = format!("{before}{sep}<ip>{}", &after[end..]);
        }
    }
    if let Some((before, tail)) = message.split_once(", headers=[") {
        let (values, after) = tail.split_once(']').ok_or("headers")?;
        let mut headers = Vec::new();
        for pair in values.split(", ") {
            let (key, value) = pair.split_once(':').ok_or("header")?;
            let key = key.to_ascii_lowercase();
            let value = if key == "authorization" {
                if native && value != r#""***""# {
                    return Err("LOG-002 Authorization visible".into());
                }
                "<secret>"
            } else {
                value
            };
            headers.push(format!("{key}:{value}"));
        }
        // Undertow and Hyper do not iterate over header tables in the same order.
        headers.sort();
        message = format!("{before}, headers=[{}]{after}", headers.join(", "));
    }
    Ok(format!("{level} {logger} {message}"))
}
fn lines(raw: &str, native: bool) -> Result<Vec<String>> {
    raw.lines()
        .filter(|l| {
            l.contains("l.server.io.RequestLoggingFilter ")
                || l.contains("l.s.config.RequestAuthorizationFilter ")
        })
        .map(|l| normalize(l, native))
        .collect()
}
pub fn compare(profile: &str, native: bool) -> Result<()> {
    let mut input = String::new();
    io::stdin()
        .take(2 * 1024 * 1024)
        .read_to_string(&mut input)?;
    let (a, b) = input
        .split_once("\n--- candidate ---\n")
        .ok_or("output of both servers")?;
    let a = lines(a, false)?;
    let b = lines(b, native)?;
    let quiet = matches!(profile, "logs-level" | "logs-off");
    if a.len() < 2 || quiet == a.iter().any(|l| l.contains("PATCH ")) {
        return Err("LOG-001 incomplete reference output".into());
    }
    if a != b {
        let i = a
            .iter()
            .zip(&b)
            .position(|(l, r)| l != r)
            .unwrap_or(a.len().min(b.len()));
        // The Java line may contain the password, never copy it into a diagnostic.
        let phase = |line: Option<&String>| match line {
            None => "missing",
            Some(s) if s.contains(" >> ") => "before",
            Some(s) if s.starts_with("WARN ") => "rejection",
            Some(_) => "after",
        };
        return Err(format!(
            "LOG-001 AUT-004 difference at line {} ({} / {} lines, {} / {})",
            i + 1,
            a.len(),
            b.len(),
            phase(a.get(i)),
            phase(b.get(i))
        )
        .into());
    }
    println!(
        "LOG-001 LOG-002 LOG-003 AUT-004, {} matching lines",
        a.len()
    );
    Ok(())
}
