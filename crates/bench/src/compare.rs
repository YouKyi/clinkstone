use super::*;
use std::collections::{BTreeMap, BTreeSet};

// Sections 11 and 12, SRV-001 and INF-003. Non-HTTP exceptions are
// checked separately and never allow ignoring a whole body.
const ACCEPTED: &[(&str, &str)] = &[
    (
        "trace, causeStackTrace",
        "no JVM, first line and causes kept",
    ),
    ("ready before stats", "order undetermined on the reference"),
    ("SES-009, WSK-011", "bounded in-memory queues"),
    ("voice.token in the logs", "secret masked"),
    (
        "startup without a password",
        "explicit rejection of the configuration",
    ),
    ("JVM metrics", "no JVM"),
    (
        "Sec-WebSocket-Location, empty Accept-Patch, Transfer-Encoding",
        "specific to the HTTP server",
    ),
    (
        "Lavalink-Api-Version on a 500 exception",
        "SRV-001, always in Rust",
    ),
    ("git, buildTime, jvm", "INF-003, binary identity"),
    (
        "order of Allow with several routes",
        "discovery order varies in Spring, same methods",
    ),
];

pub fn headers(status: u16, h: &hyper::HeaderMap, native: bool) -> Result<Value> {
    let mut out = json!({});
    if !h.contains_key("lavalink-api-version") && status == 500 && !native {
        out["lavalink-api-version"] = json!("4");
    }
    for k in [
        "lavalink-api-version",
        "content-type",
        "allow",
        "accept",
        "accept-patch",
        "session-resumed",
        "sec-websocket-extensions",
        "upgrade",
    ] {
        if let Some(v) = h.get(k) {
            let v = v.to_str()?;
            if k == "accept-patch" && v.is_empty() {
                continue;
            }
            out[k] = if k == "allow" && v.contains("PATCH") {
                let mut methods: Vec<_> = v.split(',').map(str::trim).collect();
                methods.sort_unstable();
                json!(methods)
            } else if k == "upgrade" {
                json!(v.to_ascii_lowercase())
            } else {
                json!(v)
            };
        }
    }
    if out["lavalink-api-version"] != "4" {
        return Err("SRV-001 version missing or incorrect".into());
    }
    Ok(out)
}

fn normalize(v: &mut Value, sid: &str) -> Result<()> {
    match v {
        Value::Array(values) => {
            for x in values {
                normalize(x, sid)?
            }
        }
        Value::Object(obj) => {
            let ready = obj.get("op").is_some_and(|x| x == "ready");
            let info = obj.contains_key("lavaplayer");
            let dynamic = obj.contains_key("connected");
            if obj.contains_key("uptime") || obj.get("op").is_some_and(|x| x == "stats") {
                for (key, names) in [
                    ("cpu", &["cores", "systemLoad", "lavalinkLoad"][..]),
                    ("memory", &["free", "used", "allocated", "reservable"][..]),
                ] {
                    if !obj
                        .get(key)
                        .is_some_and(|o| names.iter().all(|n| o.get(*n).is_some()))
                    {
                        return Err(format!("incomplete {key} statistics").into());
                    }
                }
                if !["uptime", "players", "playingPlayers", "frameStats"]
                    .iter()
                    .all(|key| obj.contains_key(*key))
                {
                    return Err("incomplete statistics".into());
                }
            }
            for (k, x) in obj {
                let valid = match k.as_str() {
                    "time" | "timestamp" | "buildTime" | "commitTime" => x
                        .as_u64()
                        .is_some_and(|n| (1_000_000_000_000..10_000_000_000_000).contains(&n)),
                    "uptime" | "free" | "used" | "allocated" | "reservable" => x.is_u64(),
                    "cores" => x.as_u64().is_some_and(|n| n > 0),
                    "lavalinkLoad" | "systemLoad" => {
                        x.as_f64().is_some_and(|n| (0.0..=1.0).contains(&n))
                    }
                    "position" if dynamic => x.is_i64(),
                    "sessionId" if ready => x.as_str().is_some_and(|s| {
                        s.len() == 16
                            && s.bytes()
                                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
                    }),
                    "jvm" if info => x.as_str().is_some_and(|s| {
                        s.strip_prefix("rust ")
                            .unwrap_or(s)
                            .starts_with(|c: char| c.is_ascii_digit())
                    }),
                    "git" if info => {
                        x["branch"].as_str().is_some_and(|s| !s.is_empty())
                            && x["commit"].as_str().is_some_and(|s| {
                                s.len() >= 7 && s.bytes().all(|b| b.is_ascii_hexdigit())
                            })
                            && x["commitTime"].as_u64().is_some_and(|n| n > 0)
                    }
                    "trace" | "causeStackTrace" => {
                        let s = x
                            .as_str()
                            .filter(|s| !s.is_empty())
                            .ok_or("invalid trace")?;
                        let mut s = s.to_string();
                        if let Some((_, tail)) =
                            s.split_once("kotlinx.serialization.json.JsonImpl@")
                            && let Some((id, _)) = tail.split_once(':')
                            && (1..=8).contains(&id.len())
                            && id.bytes().all(|b| b.is_ascii_hexdigit())
                        {
                            s = s.replacen(&format!("JsonImpl@{id}:"), "JsonImpl:", 1);
                        }
                        *x = json!(
                            s.lines()
                                .enumerate()
                                .filter(|(i, l)| *i == 0 || l.starts_with("Caused by:"))
                                .map(|(_, l)| l)
                                .collect::<Vec<_>>()
                        );
                        continue;
                    }
                    "path" if !sid.is_empty() => {
                        *x = json!(x.as_str().ok_or("path")?.replace(sid, "{id}"));
                        continue;
                    }
                    _ => {
                        normalize(x, sid)?;
                        continue;
                    }
                };
                if !valid {
                    return Err(format!("invalid shape for {k}").into());
                }
                *x = Value::Null;
            }
        }
        _ => (),
    }
    Ok(())
}

pub struct Step {
    pub ids: &'static str,
    pub name: String,
    pub data: String,
}

impl Client {
    pub fn record(&mut self, ids: &'static str, name: &str, mut data: Value) -> Result<()> {
        normalize(&mut data, &self.sid).map_err(|e| format!("{ids} {name} : {e}"))?;
        self.steps.push(Step {
            ids,
            name: name.to_string(),
            data: data.to_string(),
        });
        Ok(())
    }
}

fn diagnostic(data: &str) -> String {
    if data.contains("\"token\"") || data.contains("\"password\"") {
        return "[body masked, connection data]".to_owned();
    }
    data.chars().take(2048).collect()
}

pub fn compare(a: Vec<Step>, b: Vec<Step>) -> Result<()> {
    let mut proved = BTreeSet::new();
    let mut failed = BTreeSet::new();
    let mut errors = BTreeMap::new();
    for i in 0..a.len().max(b.len()) {
        let (Some(left), Some(right)) = (a.get(i), b.get(i)) else {
            return Err(format!("step missing at {i}").into());
        };
        let ids = left.ids.split_ascii_whitespace();
        if left.name == right.name && left.ids == right.ids && left.data == right.data {
            proved.extend(ids)
        } else {
            failed.extend(ids);
            errors.insert(
                i,
                format!(
                    "{} {} / {}\n  reference {}\n  candidate {}",
                    left.ids,
                    left.name,
                    right.name,
                    diagnostic(&left.data),
                    diagnostic(&right.data)
                ),
            );
        }
    }
    println!(
        "Accepted rules: {}",
        ACCEPTED
            .iter()
            .map(|(k, _)| *k)
            .collect::<Vec<_>>()
            .join(" | ")
    );
    println!(
        "{} steps, identifiers checked in this scenario: {}",
        a.len(),
        proved
            .difference(&failed)
            .copied()
            .collect::<Vec<_>>()
            .join(" ")
    );
    for (i, s) in &errors {
        eprintln!("Difference #{} {s}", i + 1)
    }
    println!("{} unaccepted difference(s)", errors.len());
    if !errors.is_empty() {
        return Err("comparison failed".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn wrong_types_and_missing_fields_are_not_hidden() {
        for mut v in [
            json!({"op":"stats","uptime":0}),
            json!({"time":1}),
            json!({"cores":0}),
            json!({"systemLoad":2}),
            json!({"op":"ready","sessionId":"abc"}),
            json!({"connected":false,"position":"0"}),
        ] {
            assert!(normalize(&mut v, "").is_err())
        }
        let mut x =
            json!({"time":1700000000000i64,"voice":{"sessionId":"s"},"info":{"position":42}});
        normalize(&mut x, "").unwrap();
        assert_eq!(
            x,
            json!({"time":null,"voice":{"sessionId":"s"},"info":{"position":42}})
        );
        let step = |data: &str| Step {
            ids: "SRV-003",
            name: "test".into(),
            data: data.into(),
        };
        assert!(compare(vec![step("a")], vec![step("b")]).is_err());
    }
}
