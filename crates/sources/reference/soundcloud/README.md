# SoundCloud

Add the source when building the server. Create its HTTP client with the same roots and the same rotation plan as the other sources.

```rust
sources.builtins.push(soundcloud::new(client, soundcloud::Config {
    search_enabled: true,
    filter_out_preview_tracks: false,
    frame_buffer_duration_ms: 5000,
}));
```

The `SourceList` of `builtins` and `plugins` keeps `push(Box<dyn Source>)` and `iter()`. It shares the sources between requests. `Source`, `Track` and `HttpInput::open` keep their signatures. The server picks the three values above from its configuration. No secret to provide. Tracks carry `O:`, `U:`, `M:` or `A:` in `info.identifier` and no additional byte. An old track without a prefix goes through its URI again at playback.

## Limits

- `sources::Config::coalesce`, on by default, shares simultaneous requests for the same reference and keeps at most 128 successes for 5 s, each limited to 128 KiB of data, that is 16 MiB at most excluding management structures. An error, an intermediate reference, an empty playlist, a local file and a URL handled by `http` are never cached. Turning this setting off also disables the grouping.
- `Sources::load` keeps 5,000 slots, of which 64 active loads at most per instance. Waiting is part of the 30 s timeout. Shared work takes a single active slot. The last one to leave frees the slot and the arrival of a client does not extend the work. The `tests/coalescing.rs` tests cover saturation, cancellation, timeout, eviction and disabling.
- 8 MiB per metadata response, 200 search or favorite items, 5,000 tracks or 16 MiB per playlist, batches of 50. HLS shares the parsing and reading of `src/hls.rs` with HTTP. Limits of 1 MiB and 8,192 segments per manifest, 64 MiB per segment and 4 MiB for initialization. The stream advances in the usual buffer of 64 KiB to 2 MiB. Requests received from the API go through the protected client again.

## Reproduce

- `crates/sources/reference/soundcloud/check` runs the local tests, both JARs and the Rust comparison. It requires `lvrs-ref-bot:4.3.0`, a modified Lavalink that is not published, and `BOT_REPO`, the repository that builds it: only the maintainer can run it for now. The replay services are isolated on the loopback of each container. Each execution generates a local certificate and a three-second frequency sweep. Responses and PCM files stay in `target/soundcloud/{official,bot,rust}/`.
- `crates/sources/reference/soundcloud/live` is a separate manual command. It requests a search limited to one response and the Delta IV launch noise track published by NASA. It plays two seconds without keeping the audio.
- Comparison of the REST results, of `encoded`, of all the causes, of the verbs, URLs and headers received. The case of the header name and the source port are excluded. Playback uses the JAR player and the crate's. `compare.py` checks both PCM channels at 48 kHz, after fixed alignment and removal of 2,048 samples from each edge. The relative RMS difference must stay below 0.001.

## What has been verified

| Lines                             | Verification                                                                                                                                                                                                                                                                                                                                                                         |
| --------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| SRC-100 to 105                    | Schemes, private URLs, profiles, first mobile redirect, last `Location` of the `HEAD`, unknown target and search through a short link. A "likes" without a scheme gives a `NullPointerException` without the `RuntimeException` wrapper of the mobile link.                                                                                                                          |
| SRC-106 to 110 and YK-SC-06       | Agent, order and rewriting of parameters, script 3 out of 3 then 9 out of 12, single or repeated 401, 403, 429. Both JARs send `&client_id` without an equals sign after an initial failure. In Rust, verification at 61 s of the new attempt decided on and at 3,601 s of the renewal on 401.                                                                                       |
| SRC-111 to 118 and YK-SC-01 to 05 | Metadata, missing fields, integer overflow, thumbnail, MIME with parameters, DRM, mixed formats, preview filter. Encrypted tracks are never decrypted.                                                                                                                                                                                                                               |
| SRC-119 to 126                    | 120 tracks requested again by 50, 50 and 20, order, blocking, favorites, searches, pagination and JSON or HTML errors. Decision 17 applied to the `baditem` search, where the JARs fail and Rust keeps `free`.                                                                                                                                                                       |
| SRC-130 to 136 and YK-SC-07 to 12 | The four formats, seeks to 1,500 and 8,000 ms, MP3 resume at byte 23,456, cut of the second segment with 403, old identifiers, unknown AAC prefix upstream, AAC and OGG errors. Clock advanced by 601 s in the three players with valid renewal, different number or duration and rejected response. The source keeps the initialization after four moves, in line with decision 24. |
| YK-SC-13                          | Original `PlaybackSmoke` in the modified image. On the Rust side, DAVE session version 1, result `free` alone and ten non-empty Opus packets from the real `Player` from a mono 48 kHz WAV at 440 Hz.                                                                                                                                                                                |
| NET-107 and address checks        | Look-alike hosts rejected, mobile link, identifier, stream address, redirect, segment and initialization towards the private canary. No connection to the canary.                                                                                                                                                                                                                    |

## Differences observed

- SRC-134 announces a simple end. In MP3 HLS, both JARs raise `java.io.EOFException` if the position exceeds the end or if the segment duration is missing. Same error in Rust.
- CNT-101 requires keeping the first AAC fragment without `sidx` that the JARs skip. Verification of the start and the end with the FFmpeg decoding of the same signal. The modified JAR provides 96,000 samples per channel and Rust 145,408, identical in length to FFmpeg. After an invalid MP4 initialization, the producer can be stopped before having requested the first segment.
- The Java player delivers full 20 ms frames. The Rust bench observes the decoder blocks after discarding up to the target. After the seek, the measured offsets are 20 ms for `O:`, 24 ms for `M:` and 48 ms for `U:`. The bench checks the fixed values and a residual length difference of 50 ms at most. The raw PCM is not identical byte for byte between players.
- For segment errors, the signed URL parameters are removed from the message. External responses and playlists remain bounded even when the upstream does not bound them.

## Measurements

- `crates/sources/reference/soundcloud/check` passes with 68 identifiers per implementation and 23 playbacks. Only the `baditem` search differs from the modified JAR at load, by decision. The 23 playback statuses and cause chains match. Maximum relative RMS difference measured after alignment of 0.000240. The last check added to `compare.py`, replayed directly on these traces, confirms a single connection to the CDN per full `O:`, `U:` and `A:` playback.
- On the loopback, with one core and 768 MiB per measurement container, the batch of 50 simultaneous searches after warm-up took 143.25 ms and triggered 50 requests without grouping. With grouping, it took 68.85 ms and triggered a single request. The site delays each response by 25 ms. This is a batch measurement, without extrapolation to production.
- `crates/sources/reference/soundcloud/live` obtained a non-empty search and played two seconds in 87 blocks on December 26, 2026.

Dependencies already present in the repository lockfile, with no new transitive dependency. `tracing` 0.1.45 under MIT at load, `davey` 0.2.1 under MIT and `opus` 0.4.0 under MIT or Apache-2.0 for the tests.
