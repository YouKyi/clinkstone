use super::*;

pub(crate) const MAX_IDENTIFIER: usize = 16 << 10;

fn syntax(s: &str) -> Result<(), String> {
    let authority = s.find("://").map_or(0, |i| i + 3);
    let path = authority
        + s[authority..]
            .find(['/', '?', '#'])
            .unwrap_or(s.len() - authority);
    let query = s.find(['?', '#']).unwrap_or(s.len());
    for (i, c) in s.char_indices() {
        let reason = if c == '%'
            && !s
                .as_bytes()
                .get(i + 1..i + 3)
                .is_some_and(|b| b.iter().all(u8::is_ascii_hexdigit))
        {
            "Malformed escape pair"
        } else if c.is_control()
            || c.is_whitespace()
            || "\"<>\\^\x60{|}".contains(c)
            || (i >= path && i < query && matches!(c, '[' | ']'))
        {
            if i < path {
                "Illegal character in authority"
            } else if i >= query {
                "Illegal character in query"
            } else {
                "Illegal character in path"
            }
        } else {
            continue;
        };
        let safe = if s.contains(['@', '?', '#', '\n', '\r']) {
            "<redacted>"
        } else {
            s
        };
        return Err(format!(
            "{reason} at index {}: {safe}",
            s[..i].encode_utf16().count()
        ));
    }
    Ok(())
}
pub(crate) fn parse(s: &str) -> Result<Url, TrackError> {
    let invalid = |reason: String| {
        TrackError::new(Severity::Common, "Not a valid URL.")
            .caused_by(format!("java.net.URISyntaxException: {reason}"))
    };
    if s.len() > MAX_IDENTIFIER {
        return Err(invalid("URI too long".into()));
    }
    syntax(s).map_err(invalid)?;
    let url = Url::parse(s).map_err(|_| invalid("Invalid URI".into()))?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(Error::Connect.track());
    }
    Ok(url)
}

pub(crate) fn resolve(base: &str, location: &str) -> Result<String, TrackError> {
    let invalid = |reason: String| {
        TrackError::new(Severity::Fault, "")
            .caused_by(format!("java.lang.IllegalArgumentException: {reason}"))
            .caused_by(format!("java.net.URISyntaxException: {reason}"))
    };
    if location.len() > MAX_IDENTIFIER {
        return Err(invalid("URI too long".into()));
    }
    syntax(location).map_err(invalid)?;
    if Url::parse(location).is_ok() {
        return Ok(location.into());
    }
    // java.net.URI resolves an empty or "?x" reference from the directory.
    let mut url = Url::parse(base).map_err(|_| invalid("Invalid URI".into()))?;
    if location.is_empty() || location.starts_with('?') {
        url = url.join(".").map_err(|_| invalid("Invalid URI".into()))?;
    }
    url.join(location)
        .map(String::from)
        .map_err(|_| invalid("Invalid URI".into()))
}

#[cfg(fuzzing)]
pub(crate) fn fuzz(text: &str) {
    let (base, location) = text.split_once('\n').unwrap_or((text, "a"));
    for next in [Ok(base.to_owned()), resolve(base, location)] {
        let Ok(url) = next.and_then(|s| parse(&s)) else {
            continue;
        };
        // An accepted address is in HTTP and names a host.
        assert!(matches!(url.scheme(), "http" | "https"), "{url}");
        assert!(url.host_str().is_some_and(|h| !h.is_empty()), "{url}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn java_uri() {
        for c in " \"<>\\^{}|\x60%[]".chars() {
            assert!(parse(&format!("http://x/a{c}z")).is_err());
        }
        assert!(parse("https://x/été?y[]=1").is_ok());
        assert_eq!(
            resolve("http://x/a/b", "?x=y").expect("relative"),
            "http://x/a/?x=y"
        );
        assert_eq!(
            resolve("http://x/a/b", "../c").expect("relative"),
            "http://x/c"
        );
        let err = parse("https://x/a%?token=SECRET").expect_err("invalid URI");
        assert!(!format!("{err:?}").contains("SECRET"));
    }
}
