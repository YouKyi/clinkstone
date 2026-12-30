use base64::{Engine, engine::general_purpose::STANDARD};
use track::{CodecError, EncodedTrack, UNKNOWN_LENGTH};

fn examples() -> [&'static str; 5] {
    include_str!("../../../docs/inventory/30-sources.md")
        .lines()
        .filter_map(|s| {
            s.strip_prefix("Base64: ")
                .map(|s| s.trim_matches(char::from(96)))
        })
        .take(5)
        .collect::<Vec<_>>()
        .try_into()
        .expect("five examples")
}

#[test]
fn inventory_a_to_e() {
    let [a, b, c, d, e] = examples().map(|s| EncodedTrack::decode(s).unwrap());
    assert_eq!(a.info.length, UNKNOWN_LENGTH);
    assert!(!a.is_seekable());
    assert_eq!(a.probe_info().unwrap().unwrap(), "mp3");
    assert_eq!(b.info.title, "Été 𝄞");
    assert_eq!(b.info.isrc.as_deref(), Some("FRX202600001"));
    assert_eq!(c.position, 42000);
    assert_eq!(c.info.artwork_url, None);
    assert!(c.info.uri.is_some());
    assert_eq!(d.info.uri, None);
    assert_eq!(e.probe_info().unwrap().unwrap(), "m3u|hls-outer");
    for (i, t) in [a, b, c, d, e].iter().enumerate() {
        let encoded = t.encode().unwrap();
        // Outputs of DefaultAudioPlayerManager.encodeTrack from the 4.3.0 JAR, after decoding A to E.
        let expected = match i {
            2 => {
                "QAAAXgMAAVQAAUEAAAAAAANACAALZFF3NHc5V2dYY1EAAQAraHR0cHM6Ly93d3cueW91dHViZS5jb20vd2F0Y2g/dj1kUXc0dzlXZ1hjUQAAAAd5b3V0dWJlAAAAAAAApBA="
            }
            3 => "QAAANwMAAVQAAUEAAAAAAADqYAATaHR0cHM6Ly92aW1lby5jb20vMQAAAAAABXZpbWVvAAAAAAAAAAA=",
            _ => examples()[i],
        };
        assert_eq!(encoded, expected);
        let raw = STANDARD.decode(&encoded).unwrap();
        assert_eq!(raw[4], 3);
        assert_eq!(
            u32::from_be_bytes(raw[..4].try_into().unwrap()),
            (raw.len() - 4) as u32 | (1 << 30)
        );
        assert_eq!(EncodedTrack::decode(&encoded).unwrap(), *t);
    }
}

#[test]
fn modified_utf_and_opaque_fields() {
    let mut t = EncodedTrack::decode(examples()[1]).unwrap();
    t.info.title = "\0𝄞".into();
    t.info.uri = Some(String::new());
    t.info.isrc = None;
    t.source_name = "plugin".into();
    t.source_data = vec![0, 255, 1, 7, 5];
    let encoded = t.encode().unwrap();
    assert_eq!(EncodedTrack::decode(&encoded).unwrap(), t);
    let mut bytes = STANDARD.decode(&encoded).unwrap();
    assert_eq!(
        &bytes[5..15],
        &[0, 8, 192, 128, 237, 160, 180, 237, 180, 158]
    );
    bytes[13] = 0xa0;
    assert_eq!(
        EncodedTrack::decode(&STANDARD.encode(bytes))
            .unwrap()
            .info
            .title,
        "\0??"
    );
    t.info.title = "\0".repeat(32768);
    assert_eq!(t.encode(), Err(CodecError::TooLong));
    t.info.title = "a".repeat(65535);
    assert_eq!(EncodedTrack::decode(&t.encode().unwrap()).unwrap(), t);
    t.info.title.push('b');
    assert_eq!(t.encode(), Err(CodecError::TooLong));
}

#[test]
fn mutations_bounded_by_actual_bytes() {
    for s in examples() {
        let mut bytes = STANDARD.decode(s).unwrap();
        for i in 0..bytes.len() {
            let _ = EncodedTrack::decode(&STANDARD.encode(&bytes[..i]));
            let old = bytes[i];
            for v in [0, 1, 0x3f, 0x40, 0x7f, 0x80, 0xc0, 0xdf, 0xed, 0xfe, 255] {
                bytes[i] = v;
                if let Ok(t) = EncodedTrack::decode(&STANDARD.encode(&bytes)) {
                    assert!(t.source_data.len() <= bytes.len());
                    let _ = t.probe_info();
                    let _ = t.encode();
                }
            }
            bytes[i] = old;
        }
        bytes[..4].fill(255);
        assert!(EncodedTrack::decode(&STANDARD.encode(bytes)).is_err());
    }
    for s in ["!", "ÿ", "🤖é", "==", "x-y", "QUJD", "", "///////"] {
        assert!(EncodedTrack::decode(s).is_err())
    }
    assert_eq!(
        EncodedTrack::decode(&"A".repeat(2 * 1024 * 1024)),
        Err(CodecError::TooLong)
    );
}
