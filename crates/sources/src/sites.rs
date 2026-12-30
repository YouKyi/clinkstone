//! Conversions common to the sites' responses.
use crate::{Item, Severity, Track, TrackError, TrackInfo, http::data};
use serde_json::Value;

pub(super) const MAX_PAGE: usize = 4 << 20;
pub(super) const NULL_TEXT: &str =
    r#"Cannot invoke "String.length()" because "<parameter1>" is null"#;

pub(super) fn track(source: &str, info: TrackInfo) -> Track {
    Track {
        source_name: source.into(),
        source_data: Vec::new(),
        info,
        position: 0,
    }
}

pub(super) fn fault(cause: impl Into<String>) -> TrackError {
    TrackError::new(Severity::Fault, "").caused_by(cause)
}

pub(super) fn null_text() -> Item {
    Item::EncodingError(
        TrackError::new(Severity::Fault, NULL_TEXT)
            .caused_by(format!("java.lang.NullPointerException: {NULL_TEXT}")),
    )
}

pub(super) fn context(mut error: TrackError, severity: Severity, message: &str) -> TrackError {
    error.message = message.to_owned();
    error.severity = severity;
    error
}

pub(super) fn playback(error: TrackError) -> TrackError {
    context(error, Severity::Fault, crate::PLAY_MESSAGE)
}

// Apache's StringEntity uses ISO-8859-1 for the bodies of these two APIs.
pub(super) fn latin1(body: &str) -> crate::http::Bytes {
    body.chars()
        .map(|c| u8::try_from(c).unwrap_or(b'?'))
        .collect::<Vec<_>>()
        .into()
}

pub(super) fn json(bytes: &[u8]) -> Result<Value, TrackError> {
    data::json(bytes).ok_or_else(|| {
        // Jackson's first line is enough. Never copy a response into the log.
        let input = bytes.trim_ascii();
        if input == b"{" {
            return fault("com.fasterxml.jackson.core.io.JsonEOFException: Unexpected end-of-input: expected close marker for Object (start marker at [Source: REDACTED (`StreamReadFeature.INCLUDE_SOURCE_IN_LOCATION` disabled); line: 1, column: 1])");
        }
        if let Some(&c) = input.first().filter(|c| c.is_ascii_punctuation() && !b"-[{\"".contains(c)) {
            return fault(format!("com.fasterxml.jackson.core.JsonParseException: Unexpected character ('{}' (code {c})): expected a valid value (JSON String, Number, Array, Object or token 'null', 'true' or 'false')", char::from(c)));
        }
        fault("com.fasterxml.jackson.core.JsonParseException: Invalid JSON")
    })
}

pub(super) fn entity(text: &mut String, name: &quick_xml::events::BytesRef<'_>) {
    if let Ok(Some(c)) = name.resolve_char_ref() {
        text.push(c);
    } else if let Some(value) = quick_xml::escape::resolve_html5_entity(name) {
        text.push_str(value);
    } else {
        text.push('&');
        text.push_str(name);
        text.push(';');
    }
}

#[cfg(test)]
pub(super) fn mutate(sample: &str, mut parse: impl FnMut(&str)) {
    parse(sample);
    for (i, c) in sample.char_indices() {
        parse(&sample[..i]);
        for replacement in ["", "<", "&", "\"", "😀", "\0", "9999999999999999999999"] {
            let mut s = sample.to_owned();
            s.replace_range(i..i + c.len_utf8(), replacement);
            parse(&s);
        }
    }
}
