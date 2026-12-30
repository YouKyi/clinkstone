# Four sources of Lavalink 4.3.0

## Commands

- `crates/sources/reference/sites/check` runs the local tests during the image build, then the JAR and Rust in parallel, each on its own loopback. It fails on the first unexpected difference. Logs, responses and PCM stay in `target/sites/`.
- `crates/sources/reference/sites/live` loads only public metadata, one request per source. The command is not part of any automatic suite. It opens no media.

## What the bench compares

`cases.py` gives the same identifiers to both loaders. `site.py` serves the responses and records the requests. The official server answers `/v4/loadtracks`. `Reference.java` then hands playback to `LocalAudioTrackExecutor` of the same JAR. The audio files come from a test signal created by FFmpeg. The bench authentication values are fictitious.

`compare.py` compares the result type, all the information, the encoded tracks, the severity, the message and the causes in order. It checks method, URL, headers and body. The order of NicoNico JSON keys and the case of header names have no effect. At the end of a live stream, the last playlist is requested once or twice depending on the time already spent receiving it (SRC-077, 100 ms wait and new attempt after 200 ms).

| Lines | Observations |
| --- | --- |
| SRC-015 | Without a title, the message of the encoding exception also becomes that of the REST FriendlyException. The loader returns `Item::EncodingError` at this step. |
| SRC-140 to 150 | Search keeps the spaces in the query. Only `&quot;` is decoded in the page data. We keep Abby, Toby Smith and Baby Blue (decision 28). Java gives an empty author, Smith and Blue in the examples with a comma. An album entry without an author or without a duration is discarded and reported (decision 17). |
| SRC-160 to 171 | Java reads the home page before starting. Rust reads it in the background, and a load requested in the meantime waits for the same response. The channel name is JSON-escaped, which changes nothing for a valid name. Without keys, the headers are present and empty. The POST is indeed in ISO-8859-1. Java rewrites the token JSON. Rust returns the received string, spaces and escapes included (pitfall 27). The bench checks the bytes before comparing with the compact JSON of the JAR. Last quality with VIDEO, renewal five seconds before expiry, stop at end of playlist and segment error verified. |
| SRC-180 to 188 | The commas of the `fields` parameter are encoded. The old track and the absolute audio URI are concatenated to the path as in Java. The 404 of the video API is an error. |
| SRC-200 to 208 | `watch/9` is rejected, but `watch/123` works despite the "number alone" mention of SRC-200. The first two characters can be digits. On a deleted video, the HTTP source takes over. Tracking moves from one track to the other. Java stops its heartbeats after the seek. Rust still sends at least two heartbeats after a new Range (decision 29). The bench also checks a 403 on a heartbeat and the closing of a blocked POST when the decoder is stopped or destroyed. |
| SRC-209, SRC-270 to 272 | No NicoNico account. Getyarn, Beam, Mixer and Yandex Music go to HTTP. `ymsearch:` gives an empty result. |
| NET-107, 108, 112, 117 | Check of exact names and of ten openings towards the canary service, through a crafted track or through a response. No connection to the canary. |

The Rust tests modify and truncate pages, XML and JSON documents and HLS directives. Playlists and segments use the same protected client and the same checks as the HTTP source. A page is limited to 4 MiB, a Bandcamp album to 8,192 entries and to 16 MiB for the tracks. Heartbeats have a minimum interval of 100 ms.

## Audio and limits

The bench compares both channels at 48 kHz, including the data preceding a cut. It requires less than 0.001 of relative RMS error, discards 2,048 samples per channel at each edge and accepts at most two 20 ms frames of length difference. On the 18 non-empty signals, the maximum relative RMS error was 0.00027. It applies the offsets measured on the test signal, without searching for an alignment that could hide a playback error. The Rust start corresponds to Java sample 720 in AAC, 2,304 for the MP3 seek and 0 for MP3 without a seek.

On December 26, 2026, `live` returned a track for Vimeo (`76979871`) and NicoNico (`sm9`). The Bandcamp search `field recording` and the Twitch live stream `nasa` gave an empty result, also with the classes of the official JAR. For Bandcamp, the site answers with a browser verification page ("Client Challenge"), which we do not bypass: search no longer works, in either program. The Twitch result is not enough to declare the site out of service. Real playback, notably the availability of the old NicoNico DMC service, remains unknown.

The mutations check that the parsers hold up. Only the replayed errors are compared with Java. For other invalid JSON syntaxes, a generic error can replace the Jackson detail.

Dependency specific to these sources: [quick-xml 0.43.0](https://docs.rs/quick-xml/0.43.0/quick_xml/), under [MIT license](https://docs.rs/crate/quick-xml/0.43.0/source/Cargo.toml). It is used for XML and HTML streams and their entities. `memchr` was already locked.
