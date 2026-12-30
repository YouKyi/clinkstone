//! Redaction precedes any truncation. An uninterpretable entry stays opaque.
use super::{MAX_MESSAGE, Message, REQUEST};
use crate::config::Config;
use hyper::Request;
use serde_json::Value;
use std::{borrow::Cow, fmt::Write, net::IpAddr};

const MASK: &str = "***";

pub(super) fn plugin_secrets(tree: &Value, out: &mut Vec<String>) {
    fn visit(value: &Value, private: bool, out: &mut Vec<String>) {
        match value {
            Value::String(s) if private && !s.is_empty() => out.push(s.clone()),
            Value::Array(values) => values.iter().for_each(|v| visit(v, private, out)),
            Value::Object(map) => {
                for (key, v) in map {
                    visit(v, private || sensitive(key), out);
                }
            }
            _ => (),
        }
    }
    if let Some(plugins) = tree.as_object() {
        for (name, value) in plugins {
            if !matches!(name.as_str(), "youtube" | "lavasrc") {
                visit(value, false, out);
            }
        }
    }
}

#[test]
fn nested_plugin_tokens_are_masked() {
    let mut values = Vec::new();
    plugin_secrets(
        &serde_json::json!({"demo":{"app":{"token":["s1","s2"],"title":"public"}}}),
        &mut values,
    );
    assert_eq!(values, ["s1", "s2"]);
}

pub(super) fn secrets(config: &Config) -> impl Iterator<Item = &str> {
    [
        &config.password,
        &config.youtube_password,
        &config.proxy.password,
        &config.cloud_password,
        &config.sentry_dsn,
    ]
    .into_iter()
    .map(String::as_str)
    .chain(config.host.iter().filter_map(|host| {
        #[cfg(all(feature = "java", target_os = "linux"))]
        if host.local.is_some() {
            return None;
        }
        host.auth.to_str().ok()
    }))
    .chain(
        config
            .source_proxies
            .values()
            .flat_map(|p| [p.user.as_str(), p.password.as_str()]),
    )
    .chain(
        [&config.youtube.oauth.tv, &config.youtube.oauth.vr]
            .into_iter()
            .filter_map(|account| account.as_ref()?.refresh_token.as_deref()),
    )
    .chain(config.youtube.pot.iter().flat_map(|pot| {
        [pot.token.as_deref(), pot.visitor_data.as_deref()]
            .into_iter()
            .flatten()
    }))
    .chain(
        [
            "/youtube/oauth/refreshToken",
            "/youtube/oauth/refresh/token",
            "/youtube/oauth/refresh-token",
            "/youtube/oauth/refreshtoken",
            "/youtube/pot/token",
            "/youtube/pot/visitorData",
        ]
        .into_iter()
        .filter_map(|p| config.plugin_config.pointer(p)?.as_str()),
    )
    .chain(
        config.plugin_config["lavasrc"]
            .as_object()
            .into_iter()
            .flat_map(|o| o.values())
            .flat_map(|section| [section, &section["proxy"], &section["decryption"]])
            .filter_map(Value::as_object)
            .flat_map(|o| o.iter())
            .filter(|(k, _)| sensitive(k))
            .filter_map(|(_, v)| v.as_str()),
    )
    .filter(|s| !s.is_empty())
}
pub(super) fn sensitive(name: &str) -> bool {
    let key = name.to_ascii_lowercase().replace(['-', '_', '.'], "");
    [
        "token",
        "authorization",
        "password",
        "passwd",
        "apikey",
        "oauth",
        "secret",
        "cookie",
        "credential",
        "signature",
        "sessionid",
        "accesskey",
        "visitordata",
        "youtube",
        "bearer",
    ]
    .iter()
    .any(|k| key.contains(k))
        || matches!(
            key.as_str(),
            "key"
                | "sig"
                | "code"
                | "auth"
                | "pwd"
                | "dsn"
                | "arl"
                | "spdc"
                | "masterdecryptionkey"
                | "musickitkey"
                | "clientid"
                | "appid"
                | "keyid"
                | "teamid"
        )
}

fn risky(value: &str) -> bool {
    if value.contains('@') || value.contains("\\u") || value.contains("/youtube/oauth/") {
        return true;
    }
    if !value.contains([' ', '\t', ':', '=']) {
        return false;
    }
    let lower = value.to_ascii_lowercase();
    lower.contains("bearer ")
        || lower.contains("basic ")
        || lower.split_inclusive([':', '=']).any(|s| {
            s.ends_with([':', '='])
                && sensitive(
                    s[..s.len() - 1]
                        .rsplit(['?', '&', ';', '#', ','])
                        .next()
                        .unwrap_or_default()
                        .trim_matches([' ', '\t', '"']),
                )
        })
}

fn encoded_risk(value: &str) -> bool {
    if risky(value) {
        return true;
    }
    if !value.contains('%') {
        return false;
    }
    let mut decoded = Cow::Borrowed(value);
    for _ in 0..3 {
        if !decoded.contains('%') {
            return false;
        }
        let mut bytes = Vec::with_capacity(decoded.len());
        let mut s = decoded.as_bytes();
        while let Some((&c, tail)) = s.split_first() {
            if c == b'%' {
                let Some((pair, next)) = tail.split_at_checked(2) else {
                    return true;
                };
                let Some(val) = std::str::from_utf8(pair)
                    .ok()
                    .and_then(|hex| u8::from_str_radix(hex, 16).ok())
                else {
                    return true;
                };
                bytes.push(val);
                s = next;
            } else {
                bytes.push(c);
                s = tail
            }
        }
        let Ok(next) = String::from_utf8(bytes) else {
            return true;
        };
        if risky(&next) {
            return true;
        }
        decoded = Cow::Owned(next);
    }
    decoded.contains('%')
}

pub fn path(value: &str) -> &str {
    if encoded_risk(value) { MASK } else { value }
}

pub(super) fn finish(msg: Message, target: &str, secrets: &[String]) -> String {
    if msg.full {
        return "[message too long, masked]".into();
    }
    let mut s = msg.text;
    if target != REQUEST && !target.ends_with(".RequestAuthorizationFilter") && encoded_risk(&s) {
        return MASK.into();
    }
    for secret in secrets {
        if s.contains(secret) {
            s = s.replace(secret, MASK);
            if s.len() > MAX_MESSAGE {
                return MASK.into();
            }
        }
    }
    if s.contains(['\n', '\r', '\x1b']) {
        s = s.replace(['\n', '\r', '\x1b'], " ");
    }
    s
}
fn query(raw: &str, out: &mut String) {
    for (i, pair) in raw.split('&').enumerate() {
        out.push(if i == 0 { '?' } else { '&' });
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        let decoded = form_urlencoded::parse(pair.as_bytes()).next();
        let mask = decoded.is_some_and(|(k, _)| k == "page" || sensitive(&k) || k.contains('%'));
        out.push_str(path(key));
        if pair.contains('=') {
            out.push('=');
            out.push_str(if mask { MASK } else { path(value) });
        }
    }
}

fn scrub(value: &mut Value) {
    match value {
        Value::Array(values) => values.iter_mut().for_each(scrub),
        Value::Object(map) => {
            if map.keys().any(|key| encoded_risk(key)) {
                *value = Value::String(MASK.into());
                return;
            }
            for (key, v) in map {
                if sensitive(key) {
                    *v = Value::String(MASK.into());
                } else {
                    scrub(v);
                }
            }
        }
        Value::String(s) if encoded_risk(s) => *s = MASK.into(),
        _ => (),
    }
}
pub struct RequestLog<'a> {
    base: String,
    config: &'a Config,
}
impl<'a> RequestLog<'a> {
    pub fn new<T>(config: &'a Config, request: &Request<T>, ip: IpAddr) -> Self {
        let opt = &config.logging;
        if !opt.request_enabled || !tracing::enabled!(target: REQUEST,tracing::Level::INFO) {
            return Self {
                base: String::new(),
                config,
            };
        }
        let mut base = format!("{} {}", request.method(), path(request.uri().path()));
        if opt.include_query_string
            && let Some(q) = request.uri().query()
        {
            query(q, &mut base);
        }
        if opt.include_client_info {
            let _ = write!(base, ", client={ip}");
        }
        if opt.include_headers {
            base.push_str(", headers=[");
            for (i, key) in request.headers().keys().enumerate() {
                if i > 0 {
                    base.push_str(", ");
                }
                base.push_str(key.as_str());
                base.push(':');
                for (j, h) in request.headers().get_all(key).iter().enumerate() {
                    if j > 0 {
                        base.push_str(", ");
                    }
                    base.push('"');
                    let val = h.to_str().unwrap_or(MASK);
                    base.push_str(if sensitive(key.as_str()) {
                        MASK
                    } else {
                        path(val)
                    });
                    if key == "content-type" && !val.contains(';') {
                        base.push_str(";charset=UTF-8");
                    }
                    base.push('"');
                }
            }
            base.push(']');
        }
        if opt.before_request {
            tracing::info!(target: REQUEST,">> {base}");
        }
        Self { base, config }
    }
    pub fn payload(&mut self, raw: &[u8], json: Option<&Value>) {
        let cfg = self.config;
        let opt = &cfg.logging;
        if self.base.is_empty()
            || !opt.include_payload
            || opt.max_payload_length <= 0
            || raw.is_empty()
        {
            return;
        }
        let limit = (opt.max_payload_length as usize).min(MAX_MESSAGE);
        self.base.push_str(", payload=");
        if raw.len() > MAX_MESSAGE {
            self.base.push_str(MASK);
            return;
        }
        let Some(value) = json else {
            self.base.push_str(MASK);
            return;
        };
        let Ok(text) = std::str::from_utf8(raw) else {
            self.base.push_str(MASK);
            return;
        };
        if secrets(cfg).any(|s| text.contains(s)) {
            self.base.push_str(MASK);
            return;
        }
        let clean;
        let text = if text.contains('\\')
            || text.contains('%')
            || text.contains('@')
            || text.split('"').any(sensitive)
            || risky(text)
        {
            let mut value = value.clone();
            scrub(&mut value);
            clean = value.to_string();
            if secrets(cfg).any(|s| clean.contains(s)) {
                self.base.push_str(MASK);
                return;
            }
            clean.as_str()
        } else {
            text
        };
        self.base
            .push_str(&text[..text.floor_char_boundary(limit.min(text.len()))]);
    }
}
impl Drop for RequestLog<'_> {
    fn drop(&mut self) {
        if !self.base.is_empty() {
            tracing::info!(target: REQUEST,"{}",self.base);
        }
    }
}

#[test]
fn oauth_paths_are_private() {
    for s in [
        "/youtube/oauth/fixture",
        "/youtube/oauth/vr/fixture",
        "/youtube/oauth/fixture/extra",
    ] {
        assert_eq!(path(s), MASK);
    }
    assert_eq!(
        path("/youtube/stream/0123456789A"),
        "/youtube/stream/0123456789A"
    );
}
