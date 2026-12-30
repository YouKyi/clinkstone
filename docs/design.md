# Design

## The principle

The goal is performance: **the sound does not go through Java**. The whole path is in Rust, from the source to Discord. Known plugins are rewritten in Rust, with the same settings and the same routes.

The criterion that decides between ideas: **excellent performance, negligible memory and CPU consumption**. A feature that is not used therefore costs nothing: no thread, no memory, no request. A saving on the common case comes before a new feature. The common case is a YouTube track in AAC, re-encoded to Opus.

A JVM is only used for a JAR that has no Rust version, and only for that JAR's tracks. Without such a JAR, there is no Java at all. For reference, the current Lavalink uses about 170 MiB at idle, with no player (official image, `-Xmx384m`, one CPU, measured on December 26, 2026).

## The stages

| Stage                        | Result                                                                             |
| ---------------------------- | ---------------------------------------------------------------------------------- |
| 1. Native chain              | an `http` file played end to end: API, audio engine, voice with DAVE               |
| 2. The bot without Java      | YouTube, SoundCloud with our additions, filters                                    |
| 3. Zero loss                 | other sources, IP address rotation, metrics, known plugins in Rust, remaining JARs |
| 4. Measurement and hardening | final images, fuzzing, quantified comparison with the current image                |

## Architecture

```text
crates/track         shared types: track, information, errors, encoded form
crates/media         containers and codecs: from bytes to decoded sound
crates/clinkstone-js isolated process for the YouTube player script
crates/player        player: resampling, filters, volume, Opus encoding, buffer, events
crates/sources       protected HTTP client, http, local, soundcloud, youtube, then the others
crates/voice         Discord voice connection: gateway v8, UDP, encryption, DAVE, pacing
crates/server        binary: configuration, API v4, sessions, players, native plugins, metrics
crates/fake-discord  fake voice server for tests
crates/bench         same scenario played against two servers, comparison
```

```text
 sources ──bytes───▶ media ──blocks─▶ player ──Opus frames──▶ voice ──UDP──▶ Discord
                                        │
 client ◀──REST, WebSocket──▶ server ◀──┘ events, position
```

The boundaries are the types of `crates/track` and the `Input` and `Reader` traits of `crates/media`. `sources`, `player` and `voice` do not know each other: `server` assembles them.

### Threads

- **One thread per playing track**, like lavaplayer. It reads, decodes, filters, encodes and fills a bounded buffer. Its reads are blocking: the container code stays simple and lends itself to fuzzing. When the buffer is full, it sleeps, and wakes up for batches of frames rather than for each frame. It also opens the track, requests included: a slow site only holds up its own thread. Removing the track immediately cuts its waits and its connections.
- **A single pacing thread** for all voice connections. It takes one frame per player every 20 ms, encrypts it and sends it. Nothing else runs on it and nothing waits there: if the player is busy at the same instant, the thread serves a copy of the next frame, kept ready on the side.
- **Tokio** for the rest: API, WebSocket, voice gateways, HTTP requests.

A track already in 48 kHz stereo Opus with 20 ms frames passes through without decoding when the volume is 100 and no filter is active. This is the case for YouTube when a profile provides Opus. `IOS`, the only one that reads everything as of December 26, 2026, only provides AAC, hence re-encoded.

### Buffers

```text
Lavalink   network ─▶ decode, encode ─▶ 5 s of frames ─▶ 400 ms of packets ─▶ Discord
ours       network ─▶ 5 s of bytes ─▶ decode, encode ─▶ 400 ms of frames ─▶ Discord
```

The reserve against network outages is the same, but it is built **before** decoding. A single frame queue links the player to the pacing thread, which encrypts at the time of sending.

- A filter is heard within 400 ms at most, instead of 5 s.
- A volume change no longer re-decodes 5 s of sound, and a skipped track has not encoded 5 s of it for nothing.
- A seek within the reserve makes no new request.
- A pause is immediate, and `position` is that of the sound sent.

Both settings keep their meaning: `frameBufferDurationMs` for the reserve, `bufferDurationMs` for the queue. `nonAllocatingFrameBuffer` is accepted and has no effect.

## Compatibility and optimizations

**The Lavalink v4 API is kept identical**: routes, fields, events, error texts. This is what lets the bot switch servers without changing code. It costs almost nothing: a few requests per track and one message every 5 s, against 50 audio packets per second per player. So we optimize behind it, and only add optional fields.

| Optimization                                                             | Expected effect, to be measured                                                           | Work packages |
| ------------------------------------------------------------------------ | ----------------------------------------------------------------------------------------- | ------------- |
| Reserve before decoding                                                  | less wasted computation, settings heard right away                                        | 4, 5, 6       |
| YouTube response kept between load and playback                          | Lavalink requests everything again at play time: faster start, less risk of being blocked | 8             |
| Identical simultaneous requests grouped, results kept for a short moment | fewer requests to YouTube and SoundCloud                                                  | 8, 9          |
| Optional `nextTrack` field                                               | next track opened in advance, chained without a gap                                       | 4, 7          |

`nextTrack` goes in a player's `PATCH`, with the same shape as `track`. The `null` value cancels it. The next track is opened when 10 s of source remain to be read before the join or the fade, `endTime` included. On an ordinary join without effects, one frame waits aside in direct Opus and up to three in transcoding to give the producer time to catch up. An unknown duration defers the opening to the end of decoding. Opening earlier would make signed URLs expire and would load the sites for nothing. When the track ends naturally or fails, the server sends `TrackEndEvent` then `TrackStartEvent` and chains. A stop or another track discards it. The field comes back in the player object when it is set, which tells the client that it is taken into account. Lavalink ignores it, and a client that does not send it sees no difference.

## Codecs

| Need                          | Reference              | Chosen option                                                                                                                                                                                     | License           |
| ----------------------------- | ---------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------- |
| Opus                          | libopus                | libopus: same encoder, very proven                                                                                                                                                                | BSD               |
| MP3                           | mpg123 (LGPL)          | `nanomp3`                                                                                                                                                                                         | MIT or Apache-2.0 |
| AAC, HE-AAC v1 and v2         | fdk-aac                | `ruaac`                                                                                                                                                                                           | MIT               |
| Vorbis                        | libvorbis              | `rusty_vorbis`, without SIMD                                                                                                                                                                      | Apache-2.0        |
| FLAC                          | lavaplayer's Java code | written by us: `claxon` rejects files that lavaplayer reads                                                                                                                                       | —                 |
| Resampling                    | libsamplerate          | linear interpolation written by us for `LOW`, libsamplerate for the rest: same interpolators, hence same sound                                                                                    | BSD               |
| Time stretching (`timescale`) | SoundTouch (LGPL)      | overlap algorithm written by us, without reusing that code                                                                                                                                        | —                 |
| DAVE                          | libdave                | `davey`, on OpenMLS, for the group; frame encryption is ours, on the pacing thread. Its `openmls_rust_crypto` crate is replaced by our own copy, which uses `hpke` instead of `hpke-rs` (MPL-2.0) | MIT               |

The pure Rust codec crates are young. A trial decides between them: difference from lavaplayer's output, resistance to fuzzing, speed. `symphonia` is the fallback, but it is under MPL-2.0: it requires a decision from the maintainer.

## Plugins

Three cases:

1. **Known plugin.** The server recognizes the usual declaration (`lavalink.plugins`, or the JAR placed in `pluginsDir`) and enables its Rust version. Same `plugins.<name>` section in `application.yml`, same routes, same presence in `/v4/info`. Planned: youtube-plugin, LavaSrc, LavaSearch, LavaLyrics, SponsorBlock, LavaDSPX.
2. **Other JAR, with Java.** Optional: the `-java` image starts Java on its own when it finds such a JAR, or a separate host is configured. A real Lavalink loads the JAR and serves only its tracks, routes and filters. Everything else never leaves Rust. It can also keep an original plugin as a fallback for its Rust version. Contract in `plugin-bridge.md`. Built last.
3. **Other JAR, without Java.** The server refuses to start, names the plugin and points to the `-java` image.

A JAR is Java code: nothing other than a JVM can run it as is.

The features that Lavalink does not have are described in `additions.md`.

A fourth path is for contributors: the native `.wasm` plugin, isolated and without Java. Contract in `native-plugins.md`.

## Security

- **Password** compared in constant time. **Inputs** bounded everywhere: bodies, headers, identifiers, lists, frames, redirects, segments.
- **Internal network.** A single HTTP client for all URLs coming from a client or a page. It resolves the name, rejects private, local, link-local and reserved addresses, and connects to the verified address. Each redirect and each playlist entry goes through this check again. An explicit list of allowed internal hosts is possible, empty by default. This is a deliberate difference from Lavalink, which accepts everything.
- **JavaScript.** A script only runs for a protected YouTube address, once every direct profile has failed. The server starts itself again as a separate process, with an empty environment, and gives it the script on its standard input. Before reading it, this process closes everything except memory, time and its two pipes (`seccomp`, closed list): no file, no network, no other process or thread. Memory, processor time, duration and sizes are bounded. One computation runs at a time. If the isolation cannot be installed, nothing is executed. The answer is only accepted as two parameters of an address on `googlevideo.com`. The engine is QuickJS-ng through `rquickjs`; the script that finds the functions is `yt-dlp/ejs`, unmodified.
- **`unsafe`** forbidden in our crates (`forbid`), except in `plugins/sdk/src/lib.rs`. This file declares the WebAssembly symbols and passes slices to the host during a call. It runs only in the guest module. The server checks bounds before each copy and never links the SDK. Some dependencies also use `unsafe`, notably libopus, cryptography and the runtime.
- **JAR.** Third-party code runs in it. It is in its own container, without access to our password, and is never exposed.
- **Fuzzing** of every parser for containers, codecs, playlists, encoded tracks and voice messages.
- **Dependencies**: licenses and vulnerabilities checked automatically.

## Bench and measurements

The same scenario is played against the reference and against ours, then compared. Values that always change (time, identifier, memory) are neutralized. An accepted difference is written down with its reason.

- **Two references**: the official 4.3.0 image, and a private bot's modified image. They do not have the same HTTP server.
- **Fake Discord**: voice gateway, UDP and DAVE, with a second participant that decrypts. It is validated by the real Lavalink before being used to test ours.
- **Fixtures** generated by us. No protected content in the repository.
- **Real services** (SoundCloud, YouTube): tests run by hand, never in the automated suite.

The measurements (memory, CPU, startup, latency, packet regularity) are made with the same limits for all: 768 MB and one CPU.

## Following changes

| What moves        | What we watch                                          | What we do                                                                                |
| ----------------- | ------------------------------------------------------ | ----------------------------------------------------------------------------------------- |
| YouTube           | the real test, versions of the `youtube-source` plugin | compare with the new plugin using `reference/youtube/check`, port the differences to Rust |
| The other sites   | the real test, versions of lavaplayer and LavaSrc      | same method, with each source's bench                                                     |
| Discord voice     | versions of Lavalink, Koe and libdave                  | same method, with the fake Discord                                                        |
| Rust dependencies | Renovate, vulnerability and license checks             | update, then rerun all benches                                                            |

### Knowing that a site has changed

Three signals, from the fastest to the earliest. [Work package 17 how-to](operations.md#detect-a-source-failure).

| Signal                | How                                                                                                                                                                        | What it says                           |
| --------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------- |
| **Real listening**    | metrics per site and per step (search, load, open, playback), Prometheus alerts provided                                                                                   | people have no sound anymore, now      |
| **The regular check** | `clinkstone check youtube soundcloud`, every six hours                                                                                                                     | a site is broken before anyone uses it |
| **Upstream**          | Renovate tracks the versions and latest commits of `youtube-source`, `ejs`, lavaplayer, LavaSrc, LavaSearch, LavaLyrics, SponsorBlock, LavaDSPX, Lavalink, Koe and libdave | a fix exists, to be compared           |

`check` searches, loads, opens and decodes ten seconds of a free track per site, with the server's configuration. It writes one JSON line per site and returns 0 (all good), 1 (site broken) or 2 (cannot conclude, network down for example). It names the step and the profile at fault. It is run **from the bot's machine**: YouTube blocks by address, a check made elsewhere proves nothing for it. Few requests, no account, no sound kept.

The script reports three spaced runs without success, even if the codes alternate, then the return to normal. If one of the three YouTube runs gives a failure, it suggests running the comparison with the original plugin from the same address.

- If the plugin still plays, compare its profiles and our implementation.
- If both fail, check access from this address and consult upstream. This result does not allow generalizing to other addresses.

Once Renovate is enabled, each upstream project has its own merge request, shared for the four small plugins, with the comparison command. Automatic merging is disabled. The profile data files allow some fixes without rebuilding the image (`plugins.youtube.directory`).

The tools are built and tried locally. Putting them into service requires a remote repository for upstream and the comparison, and a place on the server machine for the check.

## Real risks

1. **YouTube changes without warning.** This is the main maintenance cost, and it will never stop. Clients and versions are in replaceable files, not in the code. As of December 26, 2026, the original plugin and ours read a whole track only through the `IOS` profile: if YouTube closes it, `IOS_PRODUCER` takes over since December 30 (AAC, no script), then `TV_SAMSUNG` (Opus, protected addresses). The latter depends on `yt-dlp/ejs`, followed by Renovate.
2. **DAVE.** `davey` is young and independent from Discord. A fake server does not prove everything: a real test is necessary before any production rollout. A first short test succeeded on December 29, 2026 ([final measurements](measurements/final.md#first-trial-on-a-real-discord)).
3. **Compatibility in the details.** Bots classify failures using the text of errors. lavaplayer's texts are part of the interface.
4. **Young codecs.** See above: trial and fuzzing before choosing.
5. **Rewritten plugins.** Each new version of a plugin has to be ported to ours.

## Work packages

| Work package | Content                                                                           | After          | Evidence                                                                      |
| ------------ | --------------------------------------------------------------------------------- | -------------- | ----------------------------------------------------------------------------- |
| 1            | Fake voice Discord                                                                | —              | the real Lavalink connects to it, DAVE included, and its frames are decrypted |
| 2            | Bench and server: configuration, API, sessions, encoded tracks                    | —              | same responses as the reference                                               |
| 3            | Media and codecs                                                                  | —              | same sound and same errors as lavaplayer on the fixtures                      |
| 4            | Player and filters                                                                | `media` traits | same events, positions and sound as lavaplayer and lavadsp                    |
| 5            | Voice                                                                             | 1              | same scenario as the real Lavalink on the fake Discord                        |
| 6            | Protected HTTP client, `http` and `local` sources, playlists, IP address rotation | `media` traits | same tracks, attacks rejected                                                 |
| 7            | Stage 1 assembly                                                                  | 2 to 6         | full playback compared with the reference, Shoukaku client                    |
| 8            | YouTube: direct URLs                                                              | 6              | response replay, then real test                                               |
| 9            | SoundCloud and our additions                                                      | 6              | response replay, then real test                                               |
| 10           | Other sources                                                                     | 6              | response replay                                                               |
| 11           | Native plugins: LavaSrc, LavaSearch, LavaLyrics, SponsorBlock, LavaDSPX           | 7, 8, 9        | same responses and events as the JARs                                         |
| 12           | Metrics, logs, remaining configuration options                                    | 2              | same names, same effects                                                      |
| 13           | Images, hardening, fuzzing                                                        | 7              | image scan, fuzzing campaigns                                                 |
| 14           | Comparative measurements                                                          | 13             | quantified report                                                             |
| 16           | Decoding priority, memory during playback                                         | 14             | before and after measurements                                                 |
| 17           | Monitoring of sites and upstream                                                  | 8, 9           | every simulated failure is detected, named, and does not raise a false alert  |
| 18           | Native plugins, stage 1                                                           | 7              | an example plugin plays a track, a hostile plugin disturbs nothing            |
| 19           | Consumption: re-encoding, memory per player, connections                          | 16             | before and after measurements, same sound                                     |
| 20           | Crossfade, immediate switch, smoothed pause                                       | 19             | expected sound sample by sample, zero cost when off                           |
| 21           | Extra sources, as `.wasm` plugins                                                 | 18             | response replay, then real test                                               |
| 22           | Radio shared between voice channels, large playlists by page                      | 19             | a slow voice channel does not disturb the others                              |
| 23           | Startup in ten minutes, capacity test, Shoukaku examples                          | 17             | the three walkthroughs redone from scratch                                    |
| 15           | JARs without a Rust version                                                       | 7              | an unknown JAR plays its tracks, the rest does not touch the JVM              |

Some HE-AAC patents remain active in the United States until the end of 2027 (US 8,116,460 and US 7,933,415, according to `ruaac`). The image is therefore built without this decoder, see [Published image and HE-AAC](operations.md#published-image-and-he-aac). Fedora does the same with `fdk-aac-free`.
