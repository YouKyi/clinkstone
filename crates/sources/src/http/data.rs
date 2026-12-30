//! Response conversions common to the sources (NET-060 to 066).
use super::*;
use serde_json::Value;

pub fn seconds_to_ms(seconds: i64) -> Result<i64, String> {
    if seconds == track::UNKNOWN_LENGTH {
        return Ok(seconds);
    }
    if seconds > i64::MAX / 1000 {
        return Err(format!(
            "Cannot convert {seconds} to millis - would overflow."
        ));
    }
    Ok(seconds.wrapping_mul(1000))
}
pub fn duration_ms(value: &str) -> Result<i64, String> {
    let mut seconds = 0i32;
    for part in value.trim_end_matches([':', '.']).split([':', '.']) {
        let n = part
            .parse::<i32>()
            .map_err(|_| "java.lang.NumberFormatException".to_owned())?;
        seconds = seconds.wrapping_mul(60).wrapping_add(n);
    }
    Ok(i64::from(seconds) * 1000)
}
pub fn between<'a>(s: &'a str, left: &str, right: &str) -> Option<&'a str> {
    Some(s.split_once(left)?.1.split_once(right)?.0)
}

pub fn values(value: &Value) -> impl Iterator<Item = &Value> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .chain(value.as_object().into_iter().flat_map(|m| m.values()))
}
pub fn boolean(value: &Value, default: bool) -> bool {
    value
        .as_bool()
        .or_else(|| value.as_str()?.parse().ok())
        .unwrap_or(default)
}
pub fn number(value: &Value, default: i64) -> i64 {
    value
        .as_i64()
        .or_else(|| value.as_u64().map(|n| n as i64))
        .or_else(|| value.as_f64().map(|n| n as i64))
        .or_else(|| value.as_str()?.parse().ok())
        .unwrap_or(default)
}
pub fn text(value: &Value) -> Option<String> {
    match value {
        Value::Null => None,
        Value::String(s) => Some(s.clone()),
        Value::Number(n) if n.is_f64() => {
            let v = n.as_f64()?;
            if v != 0.0 && !(0.001..1e7).contains(&v.abs()) {
                let repr = format!("{v:E}");
                let (mantissa, exponent) = repr.split_once('E')?;
                let fraction = if mantissa.contains('.') { "" } else { ".0" };
                Some(format!("{mantissa}{fraction}E{exponent}"))
            } else {
                Some(format!("{v:?}"))
            }
        }
        Value::Number(n) => {
            Some((n.as_u64().map(|v| v as i64).or_else(|| n.as_i64())?).to_string())
        }
        _ => Some(value.to_string()),
    }
}

// Jackson tolerates comments and bare keys. The parsing of escaped strings,
// numbers and depth remains that of serde_json.
pub(crate) fn json(data: &[u8]) -> Option<Value> {
    let parse = |bytes: &[u8]| {
        serde_json::Deserializer::from_slice(bytes)
            .into_iter::<Value>()
            .next()?
            .ok()
    };
    if let Some(value) = parse(data) {
        return Some(value);
    }
    let mut out = Vec::with_capacity(data.len());
    let mut input = data;
    let mut quoted = false;
    let mut key = false;
    let mut objects = Vec::new();
    while let Some((&b, rest)) = input.split_first() {
        input = rest;
        if quoted {
            out.push(b);
            if b == b'\\' {
                let (&escaped, rest) = input.split_first()?;
                out.push(escaped);
                input = rest;
            } else if b == b'"' {
                quoted = false
            }
        } else if b == b'/' && input.first() == Some(&b'/') {
            input = &input[input
                .iter()
                .position(|&b| matches!(b, b'\r' | b'\n'))
                .unwrap_or(input.len())..];
            out.push(b' ');
        } else if b == b'/' && input.first() == Some(&b'*') {
            let end = input[1..].windows(2).position(|w| w == b"*/")?;
            input = &input[end + 3..];
            out.push(b' ');
        } else if key && (b.is_ascii_alphanumeric() || matches!(b, b'_' | b'$' | b'-') || b >= 128)
        {
            let n = input
                .iter()
                .take_while(|&&c| {
                    c.is_ascii_alphanumeric() || matches!(c, b'_' | b'$' | b'-') || c >= 128
                })
                .count();
            out.extend_from_slice(&[b'"', b]);
            out.extend_from_slice(&input[..n]);
            out.push(b'"');
            input = &input[n..];
            key = false;
        } else {
            match b {
                b'{' | b'[' => {
                    if objects.len() >= 128 {
                        return None;
                    }
                    objects.push(b == b'{');
                }
                b'}' | b']' => {
                    objects.pop()?;
                }
                _ => {}
            }
            if !b.is_ascii_whitespace() {
                key = matches!(b, b'{' | b',') && objects.last() == Some(&true);
            }
            quoted = b == b'"';
            out.push(b)
        }
    }
    parse(&out)
}
pub(crate) fn error_id() -> String {
    let mut b = rand::random::<[u8; 16]>();
    b[6] = b[6] & 15 | 64;
    b[8] = b[8] & 63 | 128;
    let s = format!("{:032x}", u128::from_be_bytes(b));
    format!(
        "{}-{}-{}-{}-{}",
        &s[..8],
        &s[8..12],
        &s[12..16],
        &s[16..20],
        &s[20..]
    )
}

impl Response {
    pub fn require_success(&self, context: &str) -> Result<(), TrackError> {
        if self.success() {
            return Ok(());
        }
        Err(TrackError::new(Severity::Fault, "")
            .because(track::Reason::http(self.status))
            .caused_by(format!(
                "java.io.IOException: Invalid status code for {context}: {}",
                self.status
            )))
    }
    pub fn require_json_type(&self) -> Result<(), TrackError> {
        let kind = self.header("content-type").unwrap_or_else(|| "null".into());
        if kind.starts_with("application/json") {
            return Ok(());
        }
        let id = error_id();
        Err(TrackError::new(Severity::Fault,"").caused_by(format!("java.lang.RuntimeException: Expected JSON content type, got {kind} EID: {id}, responseContent<redacted>")))
    }
    pub async fn json(self, limit: usize) -> Result<Option<Value>, TrackError> {
        if self.status == 404 {
            return Ok(None);
        }
        if !self.success() {
            return Err(
                TrackError::new(Severity::Suspicious, "Server responded with an error.")
                    .because(track::Reason::http(self.status))
                    .caused_by(format!(
                        "java.lang.IllegalStateException: Response code from channel info is {}",
                        self.status
                    )),
            );
        }
        let bytes = self.bytes(limit).await?;
        json(&bytes).map(Some).ok_or_else(|| {
            TrackError::new(Severity::Fault, "")
                .because(track::Reason::Changed)
                .caused_by("com.fasterxml.jackson.core.JsonParseException: Invalid JSON")
        })
    }
}
#[cfg(fuzzing)]
pub(crate) fn fuzz(data: &[u8]) {
    let Some(v) = json(data) else { return };
    for v in std::iter::once(&v).chain(values(&v)) {
        let _ = (text(v), boolean(v, true), seconds_to_ms(number(v, 0)));
        if let Some(s) = v.as_str() {
            let _ = (duration_ms(s), between(s, "a", "b"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn response_values() {
        let v = json(
            br#"{/*c*/ unquoted:"//",ok:"true", //c
            a:[12.9,"12","12a",1e10,null,0.5], b:"quote\""} more"#,
        )
        .expect("json");
        assert_eq!(v["unquoted"], "//");
        assert!(boolean(&v["ok"], false));
        assert_eq!(values(&v).count(), 4);
        assert!(v["absent"][2].is_null());
        let a = &v["a"];
        assert_eq!(number(&a[0], 0), 12);
        assert_eq!(number(&a[1], 0), 12);
        assert_eq!(number(&a[2], 0), 0);
        assert_eq!(text(&a[3]).as_deref(), Some("1.0E10"));
        assert_eq!(text(&a[4]), None);
        assert_eq!(text(&a[5]).as_deref(), Some("0.5"));
        assert!(json(br#"{a:/*"#).is_none());
        assert_eq!(duration_ms("1:02:03"), Ok(3723000));
        assert_eq!(duration_ms("3.25"), Ok(205000));
        assert!(duration_ms("xx").is_err());
        assert!(seconds_to_ms(i64::MAX - 1).is_err());
        assert_eq!(seconds_to_ms(i64::MAX), Ok(i64::MAX));
        assert_eq!(between("a[x][y]", "[", "]"), Some("x"));
    }
}
