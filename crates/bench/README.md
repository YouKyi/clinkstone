# Compare two servers

From the repository root, `tools/bench` builds the bench and the Rust server, then runs the profiles in an internal Docker network specific to each run (`lvrs-bench-<number>`). No port is published. The ephemeral password is passed through the environment. The launcher removes its containers and its network on exit. Several runs can execute at the same time, for example `tools/bench lifetime` next to the other profiles.

```sh
tools/bench --self
tools/bench
tools/bench api tracks
tools/bench logs logs-all logs-min logs-off logs-level
tools/bench metrics metrics-default metrics-off h2 h2-off
```

`--self` runs the pinned official image twice. Each profile starts two fresh servers. The client waits until both are available before starting its two concurrent flows.

| Profile                                                  | Checks                                                                                                                                                                                                                                                                                              |
| -------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `api`                                                    | All sources disabled. Routes, authorization, errors, players without playback, filters, WebSocket connections, resume and expiry.                                                                                                                                                                   |
| `tracks`                                                 | Sources enabled, examples A to E of `docs/inventory/30-sources.md` and variations of the binary format. No playback.                                                                                                                                                                                |
| `filters`                                                | Precedence of variables over YAML, disabled filters and validation order.                                                                                                                                                                                                                           |
| `defaults`                                               | No file. Only the password is provided. The launcher also compares `-v` and `--version` in Java/Rust mode.                                                                                                                                                                                          |
| `lifetime`                                               | After one minute, statistics while disconnected, resume, `SIGTERM` sent by the launcher and closing of both sessions.                                                                                                                                                                               |
| `logs`, `logs-all`, `logs-min`, `logs-off`, `logs-level` | Request log lines by default, before and after with client, headers and body limited to 13 bytes, without parameters or body, then request log turned off by its option or by the parent log level. The launcher routes the logs directly to the comparator, which checks masking on the Rust side. |
| `metrics`, `metrics-default`, `metrics-off`              | Prometheus exposition on an explicit path, on the default path, then disabled. Checks of families, labels, filters and access with and without authentication.                                                                                                                                      |
| `h2`, `h2-off`                                           | h2c negotiation over HTTP/1.1 and direct HTTP/2 start, access allowed or rejected, request with a body.                                                                                                                                                                                             |

For two test servers that are already running, the binary reads `BENCH_PASSWORD` from its environment and accepts `bench --reference host:port --candidate host:port --profile api`. The hosts must be reachable over HTTP and WebSocket from the bench container. The `lifetime` profile needs the launcher to send the stop signal.

Each step carries the inventory identifiers. The bench compares statuses, relevant headers and JSON, keeping field order. Variable values are checked before being neutralized. The position of an encoded track is still compared. The reasons for accepted differences are in `src/compare.rs`. Any remaining difference fails the profile and the full run.

`config/binding.yml` and `config/binding.env` are the synthetic inputs of the test `config::tests::spring_binding`. The expected values come from the Spring Binder applied to the classes of the 4.3.0 JAR. This file also covers the options of later work packages, including plugin declarations. It is used for the configuration test only.

To measure the cost of logging, run `bench --measure` in the same network namespace as the Rust server in release mode on port 2333. The client reads `BENCH_PASSWORD` and paces 10,000 `GET /version` requests at 1,000 requests per second over a persistent connection. It reports throughput and median, p95 and p99 latencies. Repeat with `LOGGING_REQUEST_ENABLED=false`, then `true`. Server CPU times are measured separately in `/proc/1/stat` of the server container.

## Playback and voice

These profiles are run separately with `tools/bench <profile>`. The source site and the fake Discord use internal Docker networks, ephemeral certificates and synthetic signals. The reference server is the pinned official image. Each server gets one CPU and 768 MiB, with a Java heap limited to 384 MiB.

| Profile          | Checks                                                                                                                                                                                                                                                                                                                                            |
| ---------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `youtube`        | Modified Lavalink image `lvrs-ref-bot:4.3.0`, not published, its YouTube plugin and the fake site of `sources/reference/youtube`. Details below.                                                                                                                                                                                                  |
| `lavasrc`        | Lavalink 4.3.0, LavaSrc 4.8.3 and YouTube 1.18.2 against the Rust server. Simulated TLS sites and voice server.                                                                                                                                                                                                                                   |
| `playback`       | CHG, JOU, PLY and EVT over REST and WebSocket with RTP reception. HTTP and local WAV, MP3, numbered Opus, search, playlist and SoundCloud track simulated over HTTPS. Chaining on the client side on both servers and on the Rust side by `nextTrack`.                                                                                            |
| `session`        | S06, S14 and S22. Cleanup, continuity while disconnected, event resume, three minutes of statistics and closing.                                                                                                                                                                                                                                  |
| `cross`          | Pause, removal and concurrent connections on the Rust side. HTTP client outage on both servers. Three cycles of 200 players, then SIGTERM during a track.                                                                                                                                                                                         |
| `rotation`       | RTE-001 to 004 with a single LoadBalance plan. The `api` profile covers the case without a plan.                                                                                                                                                                                                                                                  |
| `voice`          | Scenarios of `crates/voice` through the Rust server API. A filter is possible, for example `tools/bench voice s17 s31`.                                                                                                                                                                                                                           |
| `voice-settings` | Mode selection policies, empty list, reduced timeouts and TLS name verification.                                                                                                                                                                                                                                                                  |
| `voice-buffers`  | S20 with buffers of 0, 20, 50 and 1,000 ms in addition to the 400 ms of `voice`.                                                                                                                                                                                                                                                                  |
| `voice-long`     | S10 and S23. Reconnections and 20,000 numbered packets with a pause.                                                                                                                                                                                                                                                                              |
| `voice-burst`    | Simultaneous opening of 500 prepared DAVE sessions, check of the first ten markers of each.                                                                                                                                                                                                                                                       |
| `shoukaku`       | Same sequence of events with Shoukaku 4.3.0 and Node. Outside module testing, then plays the [four examples](../../examples/shoukaku/README.md) on two Rust servers. `LVRS_SHOUKAKU` can point to the folder of the extracted package. `LVRS_WS` can provide the local ws module to avoid downloading the npm 8.21.0 archive verified by SHA-256. |
| `listen [file]`  | Plays a note or the beginning of the file through the `LVRS_IMAGE` image and the fake voice. Standard output is signed 16-bit little-endian stereo PCM at 48 kHz. Use [the listening command](../../README.md#hear-it-without-discord) to play it.                                                                                                |
| `perf`           | Isolated measurement of memory, CPU and RTP intervals per player, with no other profile in parallel.                                                                                                                                                                                                                                              |
| `hostile`        | Hostile load against the `clinkstone:dev` image while ten players play. Build it first, with the command from the README.                                                                                                                                                                                                                         |

`LVRS_GHOSTING=false tools/bench playback playback_ghost` replays the two concurrent seeks without keeping the already decoded audio. The fake site delays each response to a range request by 1.3 s. The checks follow decisions 2, 3 and 8 of the media inventory for concurrent seeks, the start in OGG and the position while paused.

On the three-second signal, the packets are decoded after decryption and the two central seconds are compared. The accepted differences are 1 dB, 1 Hz and three 20 ms frames for duration and position. The start must be announced in less than one second. The end must arrive between 2.3 and 5.5 s with a maximum difference of 1.5 s between servers, because HLS opening and the first JVM startup are part of the measurement. Any intermediate silences of the reference are counted separately. All Opus markers must arrive in order and `nextTrack` must chain them without silence. The `session` and `cross` profiles read the threads and sockets of the Rust server in `/proc/1` after warm-up, then check that they return to the idle state. Creating the first voice starts the threads shared by the process.

The `playback`, `youtube` and `lavasrc` profiles build the server with `bench-soundcloud` to trust the declared hosts of the fake sites. Outside the bench, only HTTP and voice get the explicit exceptions of `lavalink.server.allowedHosts`. Voice needs an IP address. The local WAV file is under `lavalink.server.localRoot`.

### YouTube

`tools/bench youtube` uses two containers. The first holds the fake sites, the client and the two Rust processes. The second runs the `lvrs-ref-bot:4.3.0` image with the real plugin. This image is not published: only the maintainer can run this profile for now. The Rust server only reads the manifest of a renamed copy of the JAR. The bench checks the handlers and plugins of `/v4/info`, search, video, playlist, empty and private responses, then the natural end and the decrypted Opus packets. The second Rust process starts without a file, on port 8080, with the ephemeral password and the bench network settings. It plays the same video and a SoundCloud track.

OAuth calls use the fictitious accounts of the fake site. Secrets appear neither in the YAML nor in the results. The bench checks the track token received by the fake site, HTTP codes, TV and VR exchanges, the raw stream, upstream closing after abandonment and the counters. A second pair of startups checks declaration by coordinates with both YouTube sources, then disabling of the plugin through the environment.

The additional metrics are `lavalink_youtube_client_results_total` and `lavalink_youtube_client_alert`. The labels `source` (`builtin` or `plugin`), `client` and `index` separate repeated profiles. The counter distinguishes `success`, `empty`, `denied`, `login`, `script` and `http` by `result`. The gauge is 1 if the last attempt of the first profile failed.

### LavaSrc

`tools/bench lavasrc` reads `lavasrc-plugin-4.8.3.jar` and `youtube-plugin-1.18.2.jar` from `$LVRS_REFS/plugins` (by default the project reference directory). Both servers see the same isolated sites. The profile compares `/v4/info`, loads, decodes and the PATCH, then checks Spotify playback through YouTube on both servers and playback of a Deezer track from the JAR through SoundCloud on Rust. The JAR normally reads Deezer directly.

The second startup checks the plugin coordinates and the activation of yt-dlp by environment variable. Only Java gets the canary program. The [results per case](../../docs/inventory/82-lavasrc.md#native-server-work-package-11c) complete the [library bench](../sources/reference/lavasrc/README.md).

### Plugin host

`tools/bench host` runs the five parts below. Each can be rerun on its own, for example with `tools/bench host jars`. The Docker networks are internal. The two passwords are drawn at random on each run.

| Part       | Check                                                                                                                                                           |
| ---------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `protocol` | Authentication, frames, closing, blocking listener and client that stops reading. `LVRS_HOST_IMAGE` allows trying the same archive with another Lavalink image. |
| `fixture`  | Source, probe, commands of a test JAR, REST and WebSocket relay, player counters and channels, `allPlayers`.                                                    |
| `jars`     | Same sequence on an ordinary Lavalink and on Rust with its host. The JARs stay in Java. Comparison of responses, events and audio on the fake Discord.          |
| `costs`    | Linux with cgroup v2. Process RSS, container CPU for five seconds, start and packet check.                                                                      |
| `failures` | Host missing, killed, restarted, suspended then slow, with a native canary voice.                                                                               |

Put in `$LVRS_REFS/plugins` the published JARs `youtube-plugin-1.18.2.jar`, `lavasrc-plugin-4.8.3.jar`, `sponsorblock-plugin-3.0.1.jar` and `LavaDSPX-Plugin-0.0.5.jar`. Two additional tests are run separately. `tools/bench host fallback` sets the native ANDROID_VR client against IOS on the fake YouTube, with failure at load, at open and during playback. With `LVRS_IMAGE=clinkstone:dev-java tools/bench host fallback`, the same test loads the known JAR on both sides and downloads the test JAR from a fake Maven repository. The bench server (`java,bench-soundcloud`) is mounted in the image to allow only the private test addresses. The catalogue of simulated Rust profiles identifies IOS as ANDROID_VR to distinguish the requests of the two engines. `LVRS_IMAGE=clinkstone:dev-java tools/bench host image` adds a bench manifest to the copies of YouTube and LavaDSPX so that they are treated as unknown. The first run disables the built-in YouTube source so that only the JAR contacts the private fake site. The second keeps the default values and checks the test JAR, isolation and restarts. The test JAR is built with the `bench` Docker target of `plugin-bridge/`. The default target only ships the bridge.

### Measurement

To compare the shipped images on Linux, see [the protocol of `tools/measure`](../../docs/measurements.md). It shares the client, the fake Discord and the probes of `perf` and `hostile`. Memory then comes from the cgroup, sockets and cache included.

`tools/bench perf` restarts the process for each combination of server, format and voice count. A run sets up all the voices and waits for the first packet of each, then lets it warm up for 1.2 s and measures for five seconds. There are three runs per combination. The bench reads user and system times from `/proc/1/stat` and the maximum of the RSS readings from `/proc/1/status` taken every 500 ms. 100% represents one CPU. The measurement container only joins the PID namespace of the tested server and has no Linux capability. The intervals between two consecutive packets of the same voice are pooled to compute the median, p99 and maximum. The last column counts the Opus silence packets, the second to last gives the number of packets of the voice that received the fewest. The Linux CPU throttling counters after the three runs include server startup and connections.

To isolate a combination or try a lower priority on the decoding threads only, use for example the following command. Add `LVRS_CPUSET=1` to restrict the servers to the second logical CPU of the Docker engine while keeping the same quota. By default, the choice of core stays free.

```sh
LVRS_COUNTS=100 LVRS_CODECS=mp3 LVRS_SIDES=rust LVRS_NICE=5 tools/bench perf
LVRS_COUNTS=25 LVRS_CODECS="ogg m4a filters" LVRS_SIDES=rust LVRS_PERF_CPUS=2 tools/bench perf
```

The second example compares the cases of `clinkstone bench`. Here, the fake
voice is separate and the server reads from the fake site. `m4a` is stereo AAC
at 44.1 kHz and `filters` adds equalizer, rotation and low-pass.
`LVRS_PERF_CPUS` sets the server quota, one CPU by default.

### Hostile load

`tools/bench hostile` runs the image as is, with one CPU, 768 MiB without swap, a read-only root and no capability. Ten voices play a numbered OGG Opus, every other one with a volume that forces decoding and encoding. Each attack lasts seven seconds. It comes from a separate thread, while a normal client requests `/v4/info` every 100 ms on a new connection. A second run enables HTTP/2.

A `LOAD` line gives the frames received per player, RTP intervals, silences, cgroup memory without the file cache, requests lost by the normal client, CPU and time spent throttled by the limit. A canary thread, unrelated to the server, measures the lag of the machine. The phase is redone, six attempts at most, if it exceeds 40 ms. The profile fails on a silence, an interval of more than 80 ms on top of this lag, a lost request, 700 MiB exceeded or a killed server. `tools/bench hostile connections:3000` replays only one attack, `LVRS_HTTP2=true` only one run.
