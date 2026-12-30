use media::{Block, Detection, Hints, Input, Severity, TrackError, detect, open, parse_probe};
use std::io::{self, Cursor, Read, Seek, SeekFrom};

fn probe(bytes: &[u8], hints: Hints<'_>) -> Result<Detection, TrackError> {
    detect(&mut Cursor::new(bytes), hints)
}

#[test]
fn hints_prioritize_without_filtering() {
    // A false MP3 sync appears in the body of an ADTS stream.
    let mut bytes = vec![0; 512];
    bytes[..7].copy_from_slice(&[0xff, 0xf1, 0x4c, 0x80, 0x40, 0x1f, 0xfc]);
    bytes[10..14].copy_from_slice(&[0xff, 0xfb, 0x90, 0]);
    for (mime, ext, expected) in [
        (Some("AUDIO/AAC"), None, "adts"),
        (None, Some("AaC"), "adts"),
        (Some("audio/aac; charset=x"), None, "mp3"),
        (Some("audio/aacp"), None, "mp3"),
        (Some("audio/mpeg"), Some("aac"), "mp3"),
    ] {
        let hints = Hints {
            mime,
            extension: ext,
            ..Hints::default()
        };
        assert!(
            matches!(probe(&bytes, hints).unwrap(), Detection::Track{probe, ..} if probe == expected)
        );
    }
}

#[test]
fn icy_overrides_the_reference_even_with_an_empty_title() {
    let hints = Hints {
        identifier: "icy://example.invalid/s",
        title: Some("list title"),
        icy_name: Some("radio"),
        icy_url: Some("fallback"),
        icy_description: Some(""),
        ..Hints::default()
    };
    let found = probe(&[0xff, 0xf1, 0x4c, 0x80, 0x40, 0x1f, 0xfc], hints).unwrap();
    let Detection::Track { info, .. } = found else {
        unreachable!()
    };
    assert_eq!(info.identifier, "http://example.invalid/s");
    assert_eq!(info.uri.as_deref(), Some(info.identifier.as_str()));
    assert_eq!(info.title, "");
    assert_eq!(info.author, "radio");
    assert!(info.is_stream);
}

#[test]
fn exact_descriptor_and_direct_open() {
    assert_eq!(
        parse_probe("m3u|hls-inner|x"),
        Some(("m3u", Some("hls-inner|x")))
    );
    assert_eq!(parse_probe("mp4"), Some(("mp4", None)));
    assert_eq!(parse_probe("MP4"), None);
    assert_eq!(parse_probe(""), None);
    let e = open("wav", Cursor::new(b"https://example.invalid"))
        .err()
        .unwrap();
    assert_eq!(e.message, "Something broke when playing the track.");
    assert_eq!(
        e.causes,
        ["java.lang.IllegalStateException: Not a WAV header."]
    );
}

#[test]
fn playlists_choose_one_link_and_keep_the_associated_title() {
    let link = Detection::Reference {
        identifier: "https://example.invalid/b".into(),
        title: Some("title".into()),
        probe_info: None,
    };
    for list in [
        "[Playlist]\r\nFile1=icy://old\r\nFile2=icy://two\r\nTitle1=old\r\nFile1=https://example.invalid/b\r\nTitle1=title",
        "#EXTM3U\n#EXTINF:-1,title\nhttps://example.invalid/b\nhttps://example.invalid/c",
    ] {
        assert_eq!(probe(list.as_bytes(), Hints::default()).unwrap(), link);
    }
    let hls = b"#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=400\nvariant.m3u8";
    let hints = Hints {
        identifier: "https://example.invalid/master",
        ..Hints::default()
    };
    assert!(matches!(
        probe(hls, hints).unwrap(),
        Detection::Track {
            probe: "m3u",
            parameters: Some("hls-outer"),
            ..
        }
    ));
    assert!(matches!(
        probe(hls, Hints::default()).unwrap(),
        Detection::Reference {
            probe_info: Some("m3u|hls-inner"),
            ..
        }
    ));
    for text in ["[PLAYLIST]\nFile1=https://a", "\u{feff}#EXTM3U\nhttps://a"] {
        assert_eq!(
            probe(text.as_bytes(), Hints::default())
                .unwrap_err()
                .message,
            "Unknown file format."
        );
    }
    for text in [
        "[playlist]\nFile1=relative",
        "#EXTM3U\n#comment",
        "https://a\rhttp://b",
    ] {
        assert_eq!(
            probe(text.as_bytes(), Hints::default()).unwrap_err(),
            TrackError::new(Severity::Common, "The playlist file contains no links.")
        );
    }
}

#[test]
fn wave_padding_truncation_and_seek() {
    let data = b"RIFF\0\0\0\0WAVEJUNK\x01\0\0\0x\0fmt \x10\0\0\0\x01\0\x01\0\xe8\x03\0\0\xb8\x0b\0\0\x03\0\x18\0data\x06\0\0\0\xaa\xff\x7f\x55\0\x80";
    let hints = Hints {
        extension: Some("mp3"),
        title: Some("reference"),
        icy_description: Some("ignored"),
        ..Hints::default()
    };
    let Detection::Track { probe, info, .. } = probe(data, hints).unwrap() else {
        unreachable!()
    };
    assert_eq!(probe, "wav");
    assert_eq!(info.title, "reference");
    assert_eq!(info.length, 2);
    let mut r = open(probe, Cursor::new(data)).unwrap();
    assert_eq!(r.next_block().unwrap(), Some(Block::I16(&[32767, -32768])));
    assert_eq!(r.seek(u64::MAX).unwrap(), u64::MAX);
    assert_eq!(r.next_block().unwrap(), None);
    assert_eq!(r.seek(1).unwrap(), 1);
    assert_eq!(r.next_block().unwrap(), Some(Block::I16(&[-32768])));
    let mut cut = open(probe, Cursor::new(&data[..data.len() - 1])).unwrap();
    assert_eq!(
        cut.next_block().unwrap_err().causes,
        ["java.io.EOFException"]
    );
}

struct Live {
    calls: usize,
    fail: bool,
}
impl Read for Live {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        self.calls += 1;
        if self.fail {
            return Err(io::Error::other("java.lang.Error: private data"));
        }
        if self.calls == 1 {
            assert_eq!(b.len(), 1024);
            return (&b"OggS"[..]).read(b);
        }
        Ok(0)
    }
}
impl Seek for Live {
    fn seek(&mut self, _: SeekFrom) -> io::Result<u64> {
        Err(io::ErrorKind::Unsupported.into())
    }
}
impl Input for Live {
    fn size(&self) -> Option<u64> {
        None
    }
    fn is_seekable(&self) -> bool {
        false
    }
}
#[test]
fn live_short_head_is_replayed_without_seeking() {
    let mut input = Live {
        calls: 0,
        fail: false,
    };
    assert!(matches!(
        detect(&mut input, Hints::default()).unwrap(),
        Detection::Track { probe: "ogg", .. }
    ));
    input.fail = true;
    let err = detect(&mut input, Hints::default()).unwrap_err();
    assert_eq!(
        err,
        TrackError::new(
            Severity::Suspicious,
            "Could not read the file for detecting file type."
        )
        .caused_by("java.io.IOException")
    );
}
