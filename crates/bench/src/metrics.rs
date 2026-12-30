use super::*;

// The registry enumeration order varies. We keep names, HELP, TYPE, labels,
// counters and player gauges. The only ignored families are those of MET-006.
fn samples(body: &str) -> Result<Value> {
    let mut lines = Vec::new();
    for line in body.lines() {
        let meta = line.starts_with('#');
        let name = if meta {
            line.split_whitespace().nth(2)
        } else {
            line.split(['{', ' ']).next()
        }
        .ok_or("empty metrics line")?;
        if ["jvm_", "logback_appender_", "lavalink_gc_pauses_seconds"]
            .iter()
            .any(|prefix| name.starts_with(prefix))
        {
            continue;
        }
        if meta {
            lines.push(line.to_string());
            continue;
        }
        let (key, value) = line.rsplit_once(' ').ok_or("missing metric value")?;
        let n = value.parse::<f64>()?;
        if !n.is_finite()
            || n < 0.
            || (name.ends_with("_percentage") && n > 1.)
            || (matches!(
                name,
                "process_max_fds"
                    | "process_open_fds"
                    | "process_start_time_seconds"
                    | "process_virtual_memory_bytes"
                    | "process_resident_memory_bytes"
                    | "lavalink_cpu_cores"
            ) && n <= 0.)
        {
            return Err(format!("invalid value for {name}").into());
        }
        if name.starts_with("process_")
            || name.ends_with("_created")
            || name.starts_with("lavalink_cpu_")
            || name.starts_with("lavalink_memory_")
            || name == "lavalink_uptime_milliseconds"
        {
            lines.push(key.to_owned());
        } else {
            lines.push(line.to_owned())
        }
    }
    lines.sort();
    Ok(json!(lines))
}
impl Client {
    pub async fn metrics(&mut self, profile: &str) -> Result<()> {
        let path = if profile == "metrics" {
            "/probe"
        } else {
            "/metrics"
        };
        self.rest("AUT-002 MET-001", "no GET", path, "").await?;
        self.rest("AUT-002 MET-001", "wrong GET", path, "").await?;
        if profile == "metrics-off" {
            return Ok(());
        }
        self.rest("MET-001 MET-002 MET-003 MET-005", "GET", path, "")
            .await?;
        let _ws = self.open("WSK-001", "normal").await?;
        self.rest("JOU-005", "PATCH", "/v4/sessions/{id}/players/42", "{}")
            .await?;
        for _ in 0..2 {
            self.rest("MET-004", "GET", "/v4/loadtracks?identifier=none", "")
                .await?;
        }
        for suffix in [
            "",
            "?name%5B%5D=lavalink_item_load_results_total",
            "?name%5B%5D=lavalink_item_load_results_created",
            "?name%5B%5D=missing",
            "?name%5B%5D=lavalink_players_total&name%5B%5D=process_cpu_seconds_total",
            "?name%5B%5D=lavalink_players_total,lavalink_playing_players_total",
            "?name=lavalink_players_total",
        ] {
            self.rest(
                "MET-002 MET-003 MET-004 MET-005",
                "GET",
                &format!("{path}{suffix}"),
                "",
            )
            .await?;
        }
        Ok(())
    }
}
pub fn normalize(data: &mut Value) -> Result<()> {
    if data["status"] == 200 {
        if data["headers"]["content-type"] != "text/plain;version=0.0.4;charset=utf-8" {
            return Err("MET-002 response type".into());
        }
        data["body"] = samples(data["body"].as_str().ok_or("Prometheus body")?)?;
    }
    Ok(())
}
