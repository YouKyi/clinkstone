use super::{Fault, Player, Result, lock, missing};
use crate::config::{Config, FILTERS};
use crate::host::Resolved;
use ::player::{PauseEffect, PauseType, Transition};
use serde_json::{Value, json};
use sources::LoadResult;
use std::sync::Arc;

pub fn boolean(v: &Value) -> Result<bool> {
    v.as_bool()
        .or_else(|| v.as_str()?.parse().ok())
        .ok_or_else(Fault::bad)
}
pub fn integer(v: &Value) -> Result<i64> {
    if let Some(i) = v.as_i64() {
        return Ok(i);
    }
    let s = match v {
        Value::String(s) => s.as_str(),
        Value::Number(n) => n.as_str(),
        _ => return Err(Fault::bad()),
    };
    // The Kotlin decoder accepts 1e2, but neither 50.0 nor a rounding of 50.5.
    let Some((n, e)) = s.split_once(['e', 'E']) else {
        return s.parse().map_err(|_| Fault::bad());
    };
    let n = n.parse::<i64>().map_err(|_| Fault::bad())?;
    let e = e.parse::<i32>().map_err(|_| Fault::bad())?;
    let scale = 10i64.checked_pow(e.unsigned_abs()).ok_or_else(Fault::bad)?;
    if e >= 0 {
        n.checked_mul(scale).ok_or_else(Fault::bad)
    } else if n % scale == 0 {
        Ok(n / scale)
    } else {
        Err(Fault::bad())
    }
}
fn int(v: &Value) -> Result<i32> {
    integer(v)?.try_into().map_err(|_| Fault::bad())
}
fn number(v: &Value, single: bool) -> Result<Value> {
    let x = v
        .as_f64()
        .or_else(|| v.as_str()?.parse().ok())
        .filter(|x| x.is_finite())
        .ok_or_else(Fault::bad)?;
    if single {
        let f = x as f32;
        if !f.is_finite() {
            return Err(Fault::bad());
        }
        // Keep the short writing of Kotlin Floats when going through a Value.
        Ok(json!(
            f.to_string().parse::<f64>().map_err(|_| Fault::bad())?
        ))
    } else {
        Ok(json!(x))
    }
}

fn filters(v: &Value) -> Result<Value> {
    if !v.is_object() || v.get("pluginFilters").is_some_and(|x| !x.is_object()) {
        return Err(Fault::bad());
    }
    let mut out = json!({});
    if let Some(vol) = v.get("volume") {
        out["volume"] = number(vol, true)?
    }
    if let Some(eq) = v.get("equalizer") {
        let mut bands = vec![];
        for band in eq.as_array().ok_or_else(Fault::bad)? {
            bands.push(json!({"band":int(&band["band"])?,"gain":number(band.get("gain").unwrap_or(&Value::from(1)),true)?}));
        }
        out["equalizer"] = Value::Array(bands);
    }
    for (name, mut defaults) in [
        (
            "karaoke",
            json!({"level":1.0,"monoLevel":1.0,"filterBand":220.0,"filterWidth":100.0}),
        ),
        ("timescale", json!({"speed":1.0,"pitch":1.0,"rate":1.0})),
        ("tremolo", json!({"frequency":2.0,"depth":0.5})),
        ("vibrato", json!({"frequency":2.0,"depth":0.5})),
        (
            "distortion",
            json!({"sinOffset":0.0,"sinScale":1.0,"cosOffset":0.0,"cosScale":1.0,"tanOffset":0.0,"tanScale":1.0,"offset":0.0,"scale":1.0}),
        ),
        ("rotation", json!({"rotationHz":0.0})),
        (
            "channelMix",
            json!({"leftToLeft":1.0,"leftToRight":0.0,"rightToLeft":0.0,"rightToRight":1.0}),
        ),
        ("lowPass", json!({"smoothing":20.0})),
    ] {
        let x = &v[name];
        if x.is_null() {
            continue;
        }
        if !x.is_object() {
            return Err(Fault::bad());
        }
        for (k, y) in defaults.as_object_mut().ok_or_else(Fault::bad)? {
            if let Some(n) = x.get(k) {
                *y = number(n, !matches!(name, "timescale" | "rotation"))?
            }
        }
        out[name] = defaults;
    }
    Ok(out)
}

pub struct Patch<'a> {
    body: &'a Value,
    transition: Option<Transition>,
    pause_effect: Option<PauseEffect>,
    skip: bool,
    volume: Option<i32>,
    paused: Option<bool>,
    end: Option<i64>,
    filters: Option<Value>,
    encoded: Option<&'a Value>,
    identifier: Option<&'a Value>,
}
impl<'a> Patch<'a> {
    // Deserialization precedes the session lookup. Conflicts come after.
    pub fn parse(b: &'a Value) -> Result<Self> {
        if !b.is_object() || b.get("track").is_some_and(|v| !v.is_object()) {
            return Err(Fault::bad());
        }
        let track = &b["track"];
        let next = &b["nextTrack"];
        if !next.is_null() && !next.is_object() {
            return Err(Fault::bad());
        }
        for (v, key) in [(b, "encodedTrack"), (track, "encoded"), (next, "encoded")] {
            if v.get(key).is_some_and(|s| !s.is_string() && !s.is_null())
                || v.get("identifier").is_some_and(|s| !s.is_string())
            {
                return Err(Fault::bad());
            }
        }
        if [track, next]
            .iter()
            .any(|t| t.get("userData").is_some_and(|x| !x.is_object()))
        {
            return Err(Fault::bad());
        }
        if let Some(v) = b.get("voice")
            && (!["token", "endpoint", "sessionId"]
                .iter()
                .all(|k| v[*k].is_string())
                || !v
                    .get("channelId")
                    .is_some_and(|x| x.is_string() || x.is_null()))
        {
            return Err(Fault::bad());
        }
        b.get("position").map(integer).transpose()?;
        let transition = if b["transition"].is_null() {
            None
        } else {
            let t = &b["transition"];
            let ms = t["duration"].as_u64().ok_or_else(|| {
                Fault::new(
                    400,
                    "transition.duration must be an integer from 0 to 15000 ms",
                )
            })?;
            let curve = t
                .get("curve")
                .map_or("equalPower", |c| c.as_str().unwrap_or_default());
            Some(Transition::new(ms, curve).map_err(|e| Fault::new(400, e))?)
        };
        let pause_effect = if b["pauseEffect"].is_null() {
            None
        } else {
            let e = &b["pauseEffect"];
            let duration = e["duration"]
                .as_u64()
                .filter(|d| (1..=2000).contains(d))
                .ok_or_else(|| {
                    Fault::new(
                        400,
                        "pauseEffect.duration must be an integer from 1 to 2000 ms",
                    )
                })?;
            let kind = match e["type"].as_str() {
                Some("fade") => PauseType::Fade,
                Some("tape") => PauseType::Tape,
                _ => return Err(Fault::new(400, "pauseEffect.type must be fade or tape")),
            };
            Some(PauseEffect {
                kind,
                duration: duration as u16,
            })
        };
        let skip = match b.get("skipToNext") {
            None => false,
            Some(Value::Bool(v)) => *v,
            _ => return Err(Fault::new(400, "skipToNext must be a boolean")),
        };
        Ok(Self {
            transition,
            pause_effect,
            skip,
            body: b,
            volume: b.get("volume").map(int).transpose()?,
            paused: b.get("paused").map(boolean).transpose()?,
            end: b
                .get("endTime")
                .filter(|v| !v.is_null())
                .map(integer)
                .transpose()?,
            filters: b.get("filters").map(filters).transpose()?,
            encoded: track.get("encoded").or_else(|| b.get("encodedTrack")),
            identifier: track.get("identifier").or_else(|| b.get("identifier")),
        })
    }

    pub fn validate(&self, cfg: &Config) -> Result<()> {
        let b = self.body;
        if b.get("track").is_some()
            && (b.get("encodedTrack").is_some() || b.get("identifier").is_some())
        {
            return Err(Fault::new(
                400,
                "Cannot specify both track and encodedTrack/identifier",
            ));
        }
        if self.encoded.is_some() && self.identifier.is_some()
            || b["nextTrack"].get("encoded").is_some() && b["nextTrack"].get("identifier").is_some()
        {
            return Err(Fault::new(
                400,
                "Cannot specify both encodedTrack and identifier",
            ));
        }
        if let Some(f) = b.get("filters") {
            let mut disabled: Vec<_> = FILTERS
                .into_iter()
                .filter(|k| f.get(*k).is_some() && !cfg.enabled(k))
                .collect();
            if let Some(map) = f["pluginFilters"].as_object() {
                disabled.extend(map.keys().map(String::as_str).filter(|k| !cfg.enabled(k)))
            }
            if !disabled.is_empty() {
                return Err(Fault::new(
                    400,
                    format!(
                        "Following filters are disabled in the config: {}",
                        disabled.join(", ")
                    ),
                ));
            }
        }
        if let Some(v) = b.get("voice")
            && ["token", "endpoint", "sessionId", "channelId"]
                .iter()
                .any(|k| v[*k].as_str().is_none_or(|s| s.trim().is_empty()))
        {
            return Err(Fault::new(
                400,
                "token, endpoint, sessionId and channelId must be provided in voice state",
            ));
        }
        if self.end.is_some_and(|n| n <= 0) {
            return Err(Fault::new(400, "End time must be greater than 0"));
        }
        Ok(())
    }

    pub async fn apply(self, player: &Player, no_replace: bool) -> Result<Value> {
        let mut removed = player.removed.subscribe();
        if *removed.borrow() {
            return Err(missing());
        }
        tokio::select! {
            biased;
            _=removed.changed()=>Err(missing()),
            result=self.apply_inner(player,no_replace)=>result,
        }
    }

    async fn apply_inner(self, p: &Player, no_replace: bool) -> Result<Value> {
        let change = self.encoded.is_some() || self.identifier.is_some();
        let mut start_next = false;
        if self.skip {
            let next = self.body.get("nextTrack");
            let state = p.engine.status();
            let supplied =
                next.is_some_and(|n| n["encoded"].is_string() || n["identifier"].is_string());
            if next.is_some_and(|n| n.is_null() || n.get("encoded").is_some_and(Value::is_null))
                || !supplied && (state.next.is_none() || change)
                || self.encoded.is_some_and(Value::is_null)
            {
                return Err(Fault::new(400, "skipToNext requires nextTrack"));
            }
            start_next = state.track.is_none() && !change;
        }
        if let Some(v) = self.body.get("voice") {
            let channel = v["channelId"].as_str().ok_or_else(Fault::bad)?;
            let Ok(id) = channel.parse::<i64>() else {
                let old = p.voice.state();
                if let Some(prev) = old.voice
                    && (!old.connected
                        || prev.endpoint != v["endpoint"]
                        || prev.session_id != v["sessionId"]
                        || !bool::from(subtle::ConstantTimeEq::ct_eq(
                            prev.token.as_bytes(),
                            v["token"].as_str().unwrap_or_default().as_bytes(),
                        )))
                {
                    let _ = p.voice.close().await;
                }
                return Err(Fault::unexpected(format!(
                    "java.lang.NumberFormatException: For input string: \"{channel}\""
                )));
            };
            let field = |k: &str| v[k].as_str().unwrap_or_default().to_owned();
            p.voice
                .connect(voice::VoiceState {
                    channel_id: id as u64,
                    token: field("token"),
                    session_id: field("sessionId"),
                    endpoint: field("endpoint"),
                })
                .await
                .map_err(|e| voice_error(e, v["endpoint"].as_str().unwrap_or_default()))?;
        }
        let position = self.body.get("position").map(integer).transpose()?;
        let user = self.body["track"].get("userData");
        let mut reopen = false;
        let mut stale = None;
        let play = {
            let _guard = p.command()?;
            if self.body.get("transition").is_some() {
                let default = p.app.upgrade().ok_or_else(missing)?.config.transition;
                p.engine.set_transition(self.transition.or(default));
            }
            if self.body.get("pauseEffect").is_some() {
                p.engine.set_pause_effect(self.pause_effect);
            }
            if !change {
                if !self.skip
                    && let Some(paused) = self.paused
                {
                    stale = p.engine.stale().filter(|_| !paused);
                    if stale.is_none() {
                        p.pause(paused)
                    }
                }
                if let Some(user) = user
                    && let Some(t) = p.engine.status().track
                    && let Some(m) = lock(&p.metadata).iter_mut().find(|m| m.matches(&t.info))
                {
                    m.user = Some(Arc::new(user.clone()));
                }
            }
            if let Some(volume) = self.volume {
                p.engine.set_volume(volume)
            }
            if !change {
                if let Some(position) = position
                    && p.engine.status().track.is_some()
                {
                    p.engine.seek(position);
                    p.send(p.update(), true);
                }
                if self.end.is_some() {
                    p.engine
                        .set_end_time(self.end)
                        .map_err(|e| Fault::new(400, e))?
                }
            }
            if let Some(mut filters) = self.filters {
                if let Some(values) = self.body["filters"]["pluginFilters"].as_object()
                    && p.app
                        .upgrade()
                        .is_some_and(|app| app.audio.known.as_ref().is_some_and(|k| k.dsp))
                {
                    for name in crate::known::FILTERS {
                        if let Some(value) = values.get(name) {
                            if value.to_string().len() > 16384 {
                                return Err(Fault::bad());
                            }
                            filters["pluginFilters"][name] = value.clone();
                        }
                    }
                }
                p.engine
                    .set_filters(chain(&filters)?)
                    .map_err(|_| Fault::bad())?;
                if let Some(app) = p.app.upgrade()
                    && let Some(host) = &app.host
                {
                    if let Some(values) = self.body["filters"]["pluginFilters"].as_object() {
                        for (name, value) in values {
                            if host.filter(name) {
                                if value.to_string().len() > 16384 {
                                    return Err(Fault::bad());
                                }
                                filters["pluginFilters"][name] = value.clone();
                            }
                        }
                    }
                    reopen = p.host_filters(&filters) != p.host_filters(&lock(&p.filters));
                }
                *lock(&p.filters) = filters;
                p.send(p.update(), true);
            }
            let play = change && !(no_replace && p.engine.status().track.is_some());
            if play {
                p.pause(self.paused.unwrap_or(false))
            }
            play
        };
        if play {
            if let Some(mut t) = resolve(p, self.encoded, self.identifier).await? {
                if let Some(position) = position {
                    t.track.position = position
                }
                p.play(t, user, self.end, false, None)?;
            } else {
                let _guard = p.command()?;
                p.engine.stop();
            }
        } else if reopen {
            p.reopen()?
        }
        if let Some(id) = stale {
            p.rejoin(&id)?
        }
        if let Some(next) = self.body.get("nextTrack") {
            if next.is_null() || next.get("encoded").is_some_and(Value::is_null) {
                let _guard = p.command()?;
                p.engine.set_next(None).map_err(|e| Fault::new(400, e))?;
                lock(&p.metadata).retain(|m| m.key.strong_count() > 0);
            } else if let Some(t) = resolve(p, next.get("encoded"), next.get("identifier")).await? {
                if start_next {
                    p.pause(self.paused.unwrap_or(false));
                }
                p.play(t, next.get("userData"), None, !start_next, None)?;
            } else if let Some(user) = next.get("userData") {
                let _guard = p.command()?;
                if let Some(id) = p.engine.status().next
                    && let Some(m) = lock(&p.metadata).iter_mut().find(|m| m.matches(&id))
                {
                    m.user = Some(Arc::new(user.clone()));
                }
            }
        }
        if self.skip && !start_next {
            let _guard = p.command()?;
            p.engine
                .skip_to_next(self.paused.unwrap_or(false))
                .map_err(|e| Fault::new(400, e))?;
        }
        let mut data = p.data(false)?;
        if self.skip {
            data["skipToNext"] = json!(true);
        }
        Ok(data)
    }
}

fn voice_error(error: voice::Error, endpoint: &str) -> Fault {
    let raw = endpoint.split_once("://").map_or(endpoint, |(_, s)| s);
    if error == voice::Error::Endpoint
        && !raw.contains(['@', '?', '#'])
        && let Some(i) = raw.find(' ')
    {
        let uri = if raw.contains('/') {
            format!("wss://{raw}?v=8")
        } else {
            format!("wss://{raw}/?v=8")
        };
        let (part, index) = if raw[..i].contains('/') {
            ("path", 6 + raw[..i].encode_utf16().count())
        } else {
            ("authority", 6)
        };
        return Fault::unexpected(format!(
            "java.lang.IllegalStateException: java.net.URISyntaxException: Illegal character in {part} at index {index}: {uri}"
        ));
    }
    Fault::new(500, "Failed to connect to voice server")
}

async fn resolve(
    p: &Player,
    encoded: Option<&Value>,
    identifier: Option<&Value>,
) -> Result<Option<Resolved>> {
    let app = p.app.upgrade().ok_or_else(missing)?;
    let sources = &app.audio.sources;
    if let Some(s) = encoded.and_then(Value::as_str) {
        return Ok(Some(app.decode(s).await?));
    }
    let Some(id) = identifier.and_then(Value::as_str) else {
        return Ok(None);
    };
    let result = sources.load(id).await;
    if let Some(mut item) = app.host_load(id, &result).await? {
        return match item["loadType"].as_str() {
            Some("track") => app
                .host
                .as_ref()
                .ok_or_else(missing)?
                .track(item["data"].take())
                .map(Some),
            Some("empty") => Err(Fault::new(400, "No matches found for identifier")),
            Some("error") => Err(Fault::new(400, "Plugin host could not load track")),
            _ => Err(Fault::new(400, "Cannot play a playlist or search result")),
        };
    }
    match result {
        Ok(LoadResult::Track(t)) => Ok(Some(t.into())),
        Ok(LoadResult::Empty) => Err(Fault::new(400, "No matches found for identifier")),
        Ok(_) => Err(Fault::new(400, "Cannot play a playlist or search result")),
        Err(e) => Err(Fault::new(400, e.message)),
    }
}

// The numbers have already been validated and the omitted fields completed by filters().
fn chain(v: &Value) -> Result<::player::filters::Filters> {
    use ::player::filters::*;
    let n = |x: &Value| x.as_f64().unwrap_or_default() as f32;
    let modulation = |m: &Value| Modulation {
        frequency: n(&m["frequency"]),
        depth: n(&m["depth"]),
    };
    let equalizer = v
        .get("equalizer")
        .and_then(Value::as_array)
        .map(|bands| {
            Filters::bands(
                bands
                    .iter()
                    .map(|b| (b["band"].as_i64().unwrap_or_default() as i32, n(&b["gain"]))),
            )
        })
        .transpose()
        .map_err(|e| Fault::new(500, e))?;
    Ok(Filters {
        dsp: v
            .get("pluginFilters")
            .map(|plugins| {
                let pass = |p: &Value| {
                    (
                        p["cutoffFrequency"]
                            .as_i64()
                            .and_then(|v| i32::try_from(v).ok())
                            .unwrap_or_default(),
                        p.get("boostFactor").map_or(1., n),
                    )
                };
                // The JAR keeps the JSON in the player but omits the invalid effects.
                Dsp {
                    low: plugins.get("low-pass").map(pass),
                    high: plugins.get("high-pass").map(pass),
                    normalization: plugins.get("normalization").filter(|v| v.is_object()).map(
                        |v| {
                            (
                                n(&v["maxAmplitude"]).clamp(0., 1.),
                                v["adaptive"].as_bool().unwrap_or(true),
                            )
                        },
                    ),
                    echo: plugins
                        .get("echo")
                        .map(|v| (n(&v["echoLength"]), n(&v["decay"]))),
                }
            })
            .and_then(Dsp::enabled),
        volume: v.get("volume").map(n),
        equalizer,
        karaoke: v.get("karaoke").map(|k| Karaoke {
            level: n(&k["level"]),
            mono_level: n(&k["monoLevel"]),
            filter_band: n(&k["filterBand"]),
            filter_width: n(&k["filterWidth"]),
        }),
        timescale: v.get("timescale").map(|t| Timescale {
            speed: t["speed"].as_f64().unwrap_or_default(),
            pitch: t["pitch"].as_f64().unwrap_or_default(),
            rate: t["rate"].as_f64().unwrap_or_default(),
        }),
        tremolo: v.get("tremolo").map(modulation),
        vibrato: v.get("vibrato").map(modulation),
        distortion: v.get("distortion").map(|d| Distortion {
            sin_offset: n(&d["sinOffset"]),
            sin_scale: n(&d["sinScale"]),
            cos_offset: n(&d["cosOffset"]),
            cos_scale: n(&d["cosScale"]),
            tan_offset: n(&d["tanOffset"]),
            tan_scale: n(&d["tanScale"]),
            offset: n(&d["offset"]),
            scale: n(&d["scale"]),
        }),
        rotation_hz: v.get("rotation").and_then(|r| r["rotationHz"].as_f64()),
        channel_mix: v.get("channelMix").map(|c| ChannelMix {
            left_to_left: n(&c["leftToLeft"]),
            left_to_right: n(&c["leftToRight"]),
            right_to_left: n(&c["rightToLeft"]),
            right_to_right: n(&c["rightToRight"]),
        }),
        low_pass: v.get("lowPass").map(|l| LowPass {
            smoothing: n(&l["smoothing"]),
        }),
    })
}
