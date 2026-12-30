# 10 — Server

REST API, WebSocket, sessions, players, configuration, metrics and logs of Lavalink 4.3.0.

**Source**: `L/` = `.refs/lavalink/LavalinkServer/src/main/java/lavalink/server/`, `P/` = `.refs/lavalink/protocol/src/commonMain/kotlin/dev/arbjerg/lavalink/protocol/v4/`. "Observed" = recorded on the official 4.3.0 image on December 26, 2026. The modified image (Tomcat, Spring Boot 4) differs on a few HTTP points, listed in section 12. The official image is authoritative.

## 1. HTTP

| ID | Function | Exact behavior | Source | Evidence |
|---|---|---|---|---|
| SRV-001 | Common header | Every response carries `Lavalink-Api-Version: 4`, including 401, 403, 404 and the WebSocket handshake. On the official image, a 500 from an unexpected exception does not carry it; ours always does. | `L/io/ResponseHeaderFilter.kt`, observed | `rest-diff` |
| SRV-002 | Content type | JSON: `application/json`, without `charset`. `/version`: `text/plain;charset=ISO-8859-1`. | observed | `rest-diff` |
| SRV-003 | Error format | `{"timestamp":<ms>,"status":404,"error":"Not Found","message":"…","path":"/v4/…"}`, in this order. `path` is the path without the query string. | `P/error.kt`, observed | `rest-diff` |
| SRV-004 | `?trace=true` | Adds `trace` (stack trace) between `error` and `message`, on any error in the format above. | internal `application.yml`, observed | `rest-diff` (presence) |
| SRV-005 | Unknown route | 404, message `No endpoint GET /unknown.`, **with or without password**. | observed | `rest-diff` |
| SRV-006 | Trailing slash | `/v4/info/` is not `/v4/info`: 404. | observed | `rest-diff` |
| SRV-007 | Wrong method | 405, header `Allow: GET`, message `Method 'POST' is not supported.` On a player route, the order of methods in `Allow` changes from one startup to the next. | observed | `rest-diff` |
| SRV-008 | `HEAD`, `OPTIONS` | `HEAD`: same headers, empty body. `OPTIONS`: 200, `Allow: GET,HEAD,OPTIONS`, empty body. | observed | `rest-diff` |
| SRV-009 | Unreadable or wrongly typed JSON body | 400, message `Bad Request`. Checked before the session's existence. | observed | `rest-diff` |
| SRV-010 | Rejected body type | 415, message `Content-Type 'text/plain;charset=UTF-8' is not supported.`, header `Accept: application/json, application/*+json`. | observed | `rest-diff` |
| SRV-011 | Missing parameter | 400, message `Required parameter 'identifier' is not present.` | observed | `rest-diff` |
| SRV-012 | Unexpected exception | 500, message `Request processing failed: <Java class>: <message>`, or `No message available` when the exception has no message. | observed | `rest-diff` |
| SRV-013 | Lenient reading | Unknown JSON fields ignored. A number in quotes is accepted (`"volume":"50"`). For an integer, `1e2` is accepted, `50.0` and `50.5` give 400. `null` for a non-nullable field: 400. | `P/mapper.kt`, observed | `rest-diff` |
| SRV-014 | Old addresses | `GET /` and `GET /v3/websocket`: 200, empty body, warning in the log. Password required. | `L/config/WebsocketConfig.kt`, observed | `rest-diff` |
| SRV-015 | `GET /error` | Without password: 500, `{"timestamp":…,"status":999,"error":"None","message":"No message available"}`. | `L/config/RequestAuthorizationFilter.kt`, observed | `rest-diff` |
| SRV-016 | HTTP/2 | Only if `server.http2.enabled` is `true`. | `application.yml.example` | `rest-diff` with h2 |

## 2. Authentication

| ID | Function | Exact behavior | Source | Evidence |
|---|---|---|---|---|
| AUT-001 | Known REST routes | `Authorization` missing → 401, wrong → 403, empty body in both cases. The value is the bare password, without prefix. | `L/config/RequestAuthorizationFilter.kt`, observed | `rest-diff` |
| AUT-002 | Exceptions | `/error`, and the metrics endpoint when `metrics.prometheus.endpoint` is not empty and equals the requested path. | same file | `rest-diff` |
| AUT-003 | WebSocket handshake | Missing **or** wrong → 401 (not 403). | `L/io/HandshakeInterceptorImpl.kt`, observed | `ws-diff` |
| AUT-004 | Log | `Authorization missing for <ip> on GET /version`, `Authorization failed for …`. Never the received value. | `L/config/RequestAuthorizationFilter.kt` | `unit` |

## 3. WebSocket `/v4/websocket`

| ID | Function | Exact behavior | Source | Evidence |
|---|---|---|---|---|
| WSK-001 | Headers | `Authorization`, `User-Id` mandatory. `Client-Name` optional, its absence produces a warning. `Session-Id` to resume. | `L/io/SocketServer.kt` | `ws-diff` |
| WSK-002 | `User-Id` missing, empty or `0` | 400, empty body. | `L/io/HandshakeInterceptorImpl.kt`, observed | `ws-diff` |
| WSK-003 | Non-numeric `User-Id` | 101, then close 1011 without reason. **Rust difference, work package 23a.** With a paused `Session-Id`, this request is no longer a resume: `Session-Resumed: false`, and the session keeps its timeout. The reference announces `true` and stops its countdown. | observed | `ws-diff` |
| WSK-004 | `Session-Resumed` | `true` or `false` in the 101 response. | observed | `ws-diff` |
| WSK-005 | `Origin` of another site | 403, with `Session-Resumed: false`. | observed | `ws-diff` |
| WSK-006 | Compression | Never negotiated, even when offered. | observed | `ws-diff` |
| WSK-007 | Plain `GET` on this route | Password missing → 401. Correct password without `User-Id` → 400. | observed | `rest-diff` |
| WSK-008 | `ready` | `{"op":"ready","resumed":false,"sessionId":"…"}`. Identifier of 16 characters `a-z0-9`. | `L/io/SocketServer.kt`, observed | `ws-diff` |
| WSK-009 | `stats` | Sent right at connection, then every minute from then on. On the reference it sometimes arrives **before** `ready`: ours always sends `ready` first. | `L/io/SocketContext.kt`, observed | `ws-diff` |
| WSK-010 | Client messages | Text: ignored, warning in the log. Ping: Pong with the same content. Close: the code is echoed. | observed | `ws-diff` |
| WSK-011 | Slow client | Upstream: unbounded queue. Modified image: 10 s or 1 MiB. We keep this limit. | `70-additions.md` | `ws-diff` (client that stops reading) |
| WSK-012 | Server shutdown | Each session is closed with code 1001. | `L/io/ShutdownHandler.kt` | `ws-diff` |

## 4. Sessions and resume

| ID | Function | Exact behavior | Source | Evidence |
|---|---|---|---|---|
| SES-001 | `PATCH /v4/sessions/{id}` | Optional fields `resuming` (boolean) and `timeout` (seconds, integer). Responds `{"resuming":false,"timeout":60}`. Initial values: `false`, 60. | `L/io/SessionRestHandler.kt`, observed | `rest-diff` |
| SES-002 | `timeout` ≤ 0 | 400 `Timeout must be greater than 0`. `resuming` from the same body is **already applied**. | same file, observed | `rest-diff` |
| SES-003 | Unknown or paused session | 404 `Session not found`, on all session routes. A paused session is therefore no longer reachable over REST. | `L/util/util.kt`, observed | `rest-diff` |
| SES-004 | Dropped connection without resume | Session destroyed at once: players and voice connections closed. | `L/io/SocketServer.kt` | `ws-diff` |
| SES-005 | Dropped connection with resume | Session paused for `timeout` seconds. Tracks continue. Events go into a queue, `playerUpdate` messages do **not**. **Rust difference, work package 24.** Events already queued and the one whose write failed stay counted within the 10,000 messages and 16 MiB. Old positions are removed. A write that succeeded without being received is not replayed, for lack of an acknowledgment. | `L/io/SocketContext.kt` | `ws-diff` |
| SES-006 | Return in time | `ready` with `resumed: true` and the same identifier, then the queue in order, then one `playerUpdate` per player. No new `stats` right away. | same file, observed | `ws-diff` |
| SES-007 | Return too late, unknown identifier, or session still open | New session, `Session-Resumed: false`, without error. The old open session is not touched. | observed | `ws-diff` |
| SES-007a | Return on an apparently open link | **Intentional Rust difference.** After authentication, if resume is enabled and the same `User-Id` is provided, a single candidate probes the active link. Matching Pong within 2 s → SES-007. Otherwise, transfer without interrupting the players, `Session-Resumed: true`, then SES-006 if the session stays valid. | work package 23a | `operations::takeover`, `operations_live_session`, `operations_one_probe_and_expiry` |
| SES-008 | Resume handshake | It cancels the countdown as soon as it is checked, before the 101. | `L/io/SocketServer.kt` `canResume` | `ws-diff` |
| SES-009 | Bounded queue | The reference has no limit. Ours has one (count and bytes): beyond it, the session is destroyed, as if the timeout had passed. | — | `ws-diff` |

## 5. Players

| ID | Function | Exact behavior | Source | Evidence |
|---|---|---|---|---|
| JOU-001 | `GET …/players` | Array of players, `[]` if none. | `L/player/PlayerRestHandler.kt` | `rest-diff` |
| JOU-002 | `GET …/players/{guildId}` | 404 `Player not found`. Non-numeric `guildId`: 400 `Bad Request`. | observed | `rest-diff` |
| JOU-003 | `DELETE …/players/{guildId}` | 204, even if the player does not exist. While playing: `TrackEndEvent` reason `stopped`. Closes the voice connection. | observed | `rest-diff`, `ws-diff` |
| JOU-004 | Player object | `{"guildId","track","volume","paused","state":{"time","position","connected","ping"},"voice":{"token","endpoint","sessionId","channelId"},"filters"}`, in this order. Without voice: empty strings, `channelId: null`, `connected: false`, `ping: -1`. | `L/util/util.kt`, observed | `rest-diff` |
| JOU-004a | Optional diagnostics | On the single-player GET only with `diagnostic=true`, last voice step and its age, audio reserve and packets handed to the system. | [work package 23a](../operations.md#diagnose-a-silent-voice-channel) | `operations::diagnostic` |
| JOU-005 | Creation | The player is born at the first valid `PATCH`, even with a `{}` body. A `PATCH` rejected with 400 does not create it. | `L/player/PlayerRestHandler.kt` | `rest-diff` |
| JOU-006 | Validations, in order | 1. `Cannot specify both track and encodedTrack/identifier`; 2. `Cannot specify both encodedTrack and identifier`; 3. `Following filters are disabled in the config: a, b`; 4. `token, endpoint, sessionId and channelId must be provided in voice state`; 5. `End time must be greater than 0`. All as 400. Presence counts, not the value: `encodedTrack: null` is present. | same file, observed | `rest-diff` |
| JOU-007 | `voice` | Missing field: 400 `Bad Request`. `channelId` missing but the other three present: 400 `Bad Request` too. Empty field, or `channelId` set to `null`: message 4. Non-numeric `channelId`: 500 `NumberFormatException`. New connection only if there is none, it is closed, or one of the four fields changes. Failure or timeout (`timeouts.connectTimeoutMs`, 3000 by default): 500 `Failed to connect to voice server`, nothing else is applied, but the player exists. | same file, observed | `rest-diff`, `voice-diff` |
| JOU-008 | Order of application | voice, pause, `userData`, volume, position, `endTime`, filters, track. | same file | `ws-diff` |
| JOU-009 | `volume` | Clamped between 0 and 1000 without error. | observed | `rest-diff` |
| JOU-010 | `paused` | With a track in the same request, `paused` applies to the new track; if missing, playback resumes. | `L/player/PlayerRestHandler.kt` | `rest-diff` |
| JOU-011 | `position` | With neither a new track nor a current track: ignored. With a current track: seek, then `playerUpdate`. With a new track: start position. | observed | `ws-diff` |
| JOU-012 | `endTime` | Reached: `TrackEndEvent` with reason `finished`, not `stopped`. `null` accepted. Set on a track already further along: no stop (`LATE` state not handled). | `L/player/TrackEndMarkerHandler.kt` | `ws-diff` |
| JOU-013 | `filters` | Replaces the whole chain. Then `playerUpdate`. Details: `60-filters.md`. | `L/player/PlayerRestHandler.kt` | `rest-diff` |
| JOU-014 | Returned filters | Only those present and non-null, with their default values written out. Unknown `pluginFilters`: missing from the response. Out-of-range filter: 200 as long as the chain is not built, except the equalizer (band 15: 500 `… java.lang.ArrayIndexOutOfBoundsException: Index 15 out of bounds for length 15`). | observed | `rest-diff` |
| JOU-015 | `noReplace=true` | With a current track: the requested track is ignored, 200, voice, volume and filters from the same body are applied, position and pause ignored (observed). | `L/player/PlayerRestHandler.kt` | `rest-diff` |
| JOU-016 | `track.encoded` | String: plays. `null`: stops, `TrackEndEvent` `stopped`. Unreadable: 500, exception message or `No message available`. | observed | `rest-diff` |
| JOU-017 | `track.identifier` | Loaded then played. Nothing found: 400 `No matches found for identifier`. Playlist or search: 400 `Cannot play a playlist or search result`. Failure: 400, error message. | observed | `rest-diff` |
| JOU-018 | `userData` | JSON object only, otherwise 400. Kept with the track, returned in each event. A new track starts over with `{}`. | observed | `rest-diff`, `ws-diff` |
| JOU-019 | Replaced track | `TrackEndEvent` `replaced` (old track), then `TrackStartEvent`. | observed | `ws-diff` |
| JOU-020 | `track` in responses | `info.position` is the current position, and `encoded` **contains it too**: the string changes during playback. | observed | `rest-diff` |
| JOU-021 | Legacy fields | `encodedTrack` and `identifier` at the root still work. | observed | `rest-diff` |

## 6. Loading and decoding

| ID | Function | Exact behavior | Source | Evidence |
|---|---|---|---|---|
| CHG-001 | `GET /v4/loadtracks?identifier=` | 200 with `loadType`: `track`, `playlist`, `search`, `empty` (`data: null`), `error`. Empty identifier: `empty`. | `L/player/AudioLoaderRestHandler.kt`, observed | `rest-diff` |
| CHG-002 | `playlist` | `{"info":{"name","selectedTrack"},"pluginInfo":{},"tracks":[…]}`. `selectedTrack` is -1 if none. | `L/util/util.kt` | `replay` |
| CHG-003 | `search` | `data` is an array of tracks. | `P/loadResult.kt` | `replay` |
| CHG-004 | `error` | `{"message","severity","cause","causeStackTrace"}`. `severity`: `common`, `suspicious`, `fault`. Here `cause` describes the error **itself**: `com.sedmelluq.discord.lavaplayer.tools.FriendlyException: <message>`. | `L/util/util.kt`, observed | `rest-diff` |
| CHG-005 | Source error | Every error is replaced by `Something went wrong while looking up the track.`, `fault`. The detail is only in `causeStackTrace`. The errors that lavaplayer returns itself (`FriendlyException`) are wrapped **too**, with this same message. | `L/util/loading.kt`, observed | `rest-diff` |
| CHG-006 | Failure after loading | Encoding impossible: 200, `error`, exception message. | `L/player/AudioLoaderRestHandler.kt` | `unit` |
| CHG-007 | Track object | `{"encoded","info":{"identifier","isSeekable","author","length","isStream","position","title","uri","sourceName","artworkUrl","isrc"},"pluginInfo","userData"}`, in this order. `uri`, `artworkUrl`, `isrc` can be `null`. | `L/util/util.kt`, observed | `rest-diff` |
| CHG-008 | `pluginInfo` | `{"probeInfo":"wav"}` or `name\|parameters` for the `http` and `local` sources, otherwise `{}`. | `L/io/DefaultAudioPluginInfoModifier.kt`, observed | `rest-diff` |
| CHG-009 | `GET /v4/decodetrack` | `encodedTrack`, otherwise `track`. Neither: 400 `No track to decode provided`. Invalid Base64: 500 `… Illegal base64 character 2d`. Content too short: 500 `No message available`. Missing source: 500 `Failed to decode track due to a mismatching version or missing source manager`. The returned `encoded` is the received string. | observed | `rest-diff` |
| CHG-010 | `POST /v4/decodetracks` | Array of strings. Empty: 400 `No tracks to decode provided`. A single invalid one: 500 for everything. | observed | `rest-diff` |
| CHG-011 | Source order | youtube, soundcloud, bandcamp, twitch, vimeo, nico (`niconico`), local, plugin sources, then http last. The first one that answers wins. | `L/config/AudioPlayerConfiguration.kt`, observed | `rest-diff` |

## 7. Information and statistics

| ID | Function | Exact behavior | Source | Evidence |
|---|---|---|---|---|
| INF-001 | `GET /version` | `4.3.0`, text. | observed | `rest-diff` |
| INF-002 | `GET /v4/info` | `{"version":{"semver","major","minor","patch","preRelease"},"buildTime","git":{"branch","commit","commitTime"},"jvm","lavaplayer","sourceManagers","filters","plugins":[{"name","version"}]}`. `preRelease` is `""`. | `L/info/InfoRestHandler.kt`, observed | `rest-diff` |
| INF-003 | Our values | `semver` 4.3.0 and `lavaplayer` 2.2.7: clients use them. `git` and `buildTime`: ours. `jvm`: `rust <version>`. Native YouTube is announced under `youtube-plugin` with the ported version. | decision | `rest-diff` |
| INF-004 | `filters` | The ten filters in order, then the plugins' ones, minus those disabled in the configuration. | `L/info/InfoRestHandler.kt` | `rest-diff` |
| INF-005 | Statistics | `{"frameStats","players","playingPlayers","uptime","memory":{"free","used","allocated","reservable"},"cpu":{"cores","systemLoad","lavalinkLoad"}}`. `frameStats` is **`null`** in `/v4/stats` (the documentation says "missing", which is wrong). | observed | `rest-diff` |
| INF-006 | `players`, `playingPlayers` | All open sessions combined, paused ones excluded. Playing = a track and no pause. | `L/io/StatsCollector.kt` | `rest-diff` |
| INF-007 | `frameStats` of the event | Averages per playing player of this session: `sent`, `nulled`, `deficit` = 3000 − (`sent` + `nulled`), over the last full clock minute. `null` if no player has a complete minute, or if there was a gap of more than 100 ms between two tracks. | `L/player/AudioLossCounter.kt` | `unit`, `ws-diff` |
| INF-008 | CPU | Recomputed at most every 30 s. First call: 0. `lavalinkLoad` is divided by the number of cores. Bounded between 0 and 1. | `L/io/StatsCollector.kt` | `unit` |
| INF-009 | Our memory | `used`: resident memory. `allocated`: the same. `free`: 0. `reservable`: container limit, otherwise machine memory. | decision | `unit` |

## 8. Events

| ID | Function | Exact behavior | Source | Evidence |
|---|---|---|---|---|
| EVT-001 | Shape | `op`, `type`, `guildId`, then the specific fields. `guildId` is a string. | `P/messages.kt`, observed | `ws-diff` |
| EVT-002 | `TrackStartEvent` | `track`. Sent at the `PATCH`, before any audio and even without a voice connection. | observed | `ws-diff` |
| EVT-003 | `TrackEndEvent` | `track`, `reason`: `finished`, `loadFailed`, `stopped`, `replaced`, `cleanup`. | `L/util/util.kt` | `ws-diff` |
| EVT-004 | `TrackExceptionEvent` | `track`, `exception`. Here `cause` and `causeStackTrace` describe the **root** cause, for example `java.net.SocketTimeoutException: Read timed out`. `message` and `severity` are those of the error. | `L/player/EventEmitter.kt` | `ws-diff` |
| EVT-005 | `TrackStuckEvent` | `track`, `thresholdMs`, then `playerUpdate`. | same file | `ws-diff` |
| EVT-006 | `WebSocketClosedEvent` | `code`, `reason` (never null), `byRemote`, then `playerUpdate`. Details: `40-voice.md`. | `L/io/SocketContext.kt` | `voice-diff` |
| EVT-007 | `playerUpdate` | `{"op","state":{"time","position","connected","ping"},"guildId"}`, in this order. | `P/messages.kt`, observed | `ws-diff` |
| EVT-008 | When | At the start of a track then every `playerUpdateInterval` seconds until its end, and after: playback, seek, filters, stuck track, voice gateway ready or closed. At the start, two nearly simultaneous messages are normal. | `L/player/LavalinkPlayer.kt`, observed | `ws-diff` |
| EVT-009 | Java class names | `cause` starts with a Java class name. Clients look for words inside it (`Read timed out`, `Connection reset`, `Invalid status code`). We keep the same texts for the same failures. | observed | `ws-diff`, `replay` |

## 9. IP address rotation (routes)

| ID | Function | Exact behavior | Source | Evidence |
|---|---|---|---|---|
| RTE-001 | `GET /v4/routeplanner/status` | 204 without a route planner. Otherwise `class` and `details` according to the strategy. | `L/io/RoutePlannerRestHandler.kt`, observed | `rest-diff` |
| RTE-002 | `POST …/free/address` | `{"address":"…"}` → 204. Unreadable address: 400 `Invalid address: …`. Invalid body: 400 `Bad Request`. | same file, observed | `rest-diff` |
| RTE-003 | `POST …/free/all` | 204. | same file | `rest-diff` |
| RTE-004 | Without a route planner | Both `POST`s: 500 `Can't access disabled route planner`. | observed | `rest-diff` |

The strategies themselves are in `30-sources.md`.

## 10. Configuration, metrics, logs

| ID | Function | Exact behavior | Source | Evidence |
|---|---|---|---|---|
| CFG-001 | File | `application.yml` in the current folder (`/opt/Lavalink` in the image). Missing: default values. From weakest to strongest: `application.yaml`, `application.yml`, `config/application.yaml`, `config/application.yml`, environment, `--key=value` arguments. `SPRING_CONFIG_LOCATION` replaces the search. | observed | `unit` |
| CFG-002 | Environment variables | They take precedence over the file. `.` becomes `_`, all uppercase. `bufferDurationMs` is written `BUFFERDURATIONMS` or `BUFFER_DURATION_MS`; if both are there, the compact form wins. The two forms do not mix within one name: `HTTP_CONFIG_PROXYHOST` is ignored. Lists: `_0`, `_1`…, or comma-separated values. Map keys: lowercase, `_` becomes `.`. | `docs/configuration/config/environment-variables.md` | `unit` against the reference |
| CFG-003 | Equivalent spellings in the file | `gcWarnings`, `gc-warnings`, `gc_warnings`: same key. | Spring Boot, `application.yml.example` | `unit` |
| CFG-004 | `${VARIABLE:default}` | Replaced in values, including nesting and other properties of the file. Ours are bounded: 32 levels, 4,096 references, cycles rejected. | Spring Boot | `unit` |
| CFG-005 | `server.port`, `server.address` | 8080 if nothing is written, 2333 in the official example. | Spring Boot | `unit` |
| CFG-006 | `lavalink.server.password` | Missing: the reference compares to `null` and rejects everything. Ours refuses to start. | `L/config/ServerConfig.kt` | `unit` |
| CFG-007 | `lavalink.server.sources.*` | `youtube`, `bandcamp`, `soundcloud`, `twitch`, `vimeo`, `http`: `true`. `nico`, `local`: `false`. | `L/config/AudioSourcesConfig.kt` | `rest-diff` |
| CFG-008 | `lavalink.server.filters.*` | Name → boolean map, everything enabled by default. `CHANNEL_MIX` as an environment variable becomes `channelMix`, but `LOWPASS` becomes `lowpass`. A `channelMix` written in the file takes precedence over `CHANNEL_MIX`, whereas `VOLUME` takes precedence over `volume`. | `L/config/ServerConfig.kt` | `rest-diff` |
| CFG-009 | `playerUpdateInterval` | 5 s. | same file | `ws-diff` |
| CFG-010 | `frameBufferDurationMs` | 5000. Less than 200: warning, default value. | `L/config/AudioPlayerConfiguration.kt` | `unit` |
| CFG-011 | `opusEncodingQuality` | 10. Outside 0 to 10: warning, 10. | same file | `unit` |
| CFG-011a | Optional bitrate | `opusBitrate` from 16,000 to 256,000 bit/s inclusive, re-encoded audio only. Automatic by default. | work package 23a | `operations_bitrate`, `configured_opus_bitrate` |
| CFG-012 | `resamplingQuality` | `LOW`, `MEDIUM`, `HIGH`. `LOW` by default. | same file | `pcm-diff` |
| CFG-013 | `trackStuckThresholdMs` | 10000. Less than 100: warning, default value. | same file | `ws-diff` |
| CFG-014 | `useSeekGhosting` | `true`: during a seek, the old audio continues until the new one is ready. | same file | `voice-diff` |
| CFG-015 | `nonAllocatingFrameBuffer` | `false`. `true`: a volume change no longer applies to frames already buffered (COD-046). Filters never apply to them (COD-034). | same file | `voice-diff` |
| CFG-016 | `bufferDurationMs`, `koe.*` | `40-voice.md`, section VCF. | — | `voice-diff` |
| CFG-017 | `youtubeSearchEnabled`, `soundcloudSearchEnabled`, `soundcloudFilterOutPreviewTracks`, `youtubePlaylistLoadLimit` | `true`, `true`, `false`, 6 pages. | `L/config/ServerConfig.kt` | `replay` |
| CFG-018 | `timeouts.*` | `connectTimeoutMs`, `connectionRequestTimeoutMs`, `socketTimeoutMs`: 3000 each. | same file | `replay` |
| CFG-019 | `httpConfig` | Proxy for the `http` source only: `proxyHost`, `proxyPort` (3128), `proxyUser`, `proxyPassword`. | `L/config/AudioPlayerConfiguration.kt` | `rest-diff` with local proxy |
| CFG-019a | Per-source proxy | `httpConfig.sources.<source>` uses the four fields of CFG-019 and takes precedence over it for HTTP. Checked numeric target, HTTPS tunnel, no direct fallback. Incompatible with address rotation for these sources. | work package 23a | `operations_proxy`, `operations_proxy_tunnel` |
| CFG-020 | `ratelimit` | `ipBlocks`, `excludedIps`, `strategy` (`RotateOnBan`, `LoadBalance`, `NanoSwitch`, `RotatingNanoSwitch`, case-insensitive), `retryLimit` (-1), `searchTriggersFail` (`true`). Empty list: ignored. Invalid block or unknown strategy: stop at startup. | same file | `unit` |
| CFG-021 | `gc-warnings` | Watches the Java garbage collector. Not applicable to us: accepted and ignored. | same file | `unit` |
| CFG-022 | `lavalink.plugins`, `pluginsDir`, Maven repositories | `plugin-bridge.md`. | `L/bootstrap/PluginsConfig.kt` | `rest-diff` |
| CFG-023 | `-v`, `--version` | Writes the version and stops. | `L/Launcher.kt` | `unit` |
| CFG-024 | `spring.cloud.config` | Configuration read from a remote server, above the file and below the environment. Disabled by default. Mandatory import failing: stop. `optional:configserver:` without `fail-fast`: fallback to the file. | internal `application.yml`, observed | 12 startups compared by hand |
| MET-001 | Activation | `metrics.prometheus.enabled` (`false`), `endpoint` (`/metrics`). Open access only if `endpoint` is written in the configuration; otherwise `/metrics` asks for the password (AUT-002). | `L/metrics/PrometheusMetricsController.java`, observed | `rest-diff` |
| MET-002 | Format | `text/plain;version=0.0.4;charset=utf-8`. Repeatable `?name[]=…` filter. | observed | `rest-diff` |
| MET-003 | Lavalink | `lavalink_players_total`, `lavalink_playing_players_total`, `lavalink_uptime_milliseconds`, `lavalink_memory_{free,used,allocated,reservable}_bytes`, `lavalink_cpu_cores`, `lavalink_cpu_{system,lavalink}_load_percentage`: gauges. | `L/metrics/LavalinkStatsCollector.kt` | `rest-diff` |
| MET-004 | Counters | `lavalink_tracks_played_total{source,guild_id}`, `lavalink_item_load_results_total{source,result}` (`track`, `playlist`, `search`, `empty`, `error`). `source` empty if unknown. | `L/metrics/SearchMetrics.kt` | `rest-diff` |
| MET-005 | Process | `process_cpu_seconds_total`, `process_start_time_seconds`, `process_open_fds`, `process_max_fds`, `process_virtual_memory_bytes`, `process_resident_memory_bytes`. | observed | `rest-diff` |
| MET-006 | Java | `jvm_*`, `lavalink_gc_pauses_seconds`, `logback_appender_total`: not applicable, not carried over. | observed | accepted difference |
| LOG-001 | Requests | `logging.request.*`: `enabled` `true`, `includeClientInfo` `false`, `includeHeaders` `false`, `includeQueryString` `true`, `includePayload` `true`, `maxPayloadLength` 10000, `beforeRequest` `false`. | `L/config/RequestLoggingConfig.kt` | `unit` |
| LOG-002 | Secrets | The reference writes the body of `PATCH` requests, hence the Discord voice token. Ours masks `voice.token`, `Authorization` and the YouTube tokens. | decision | `unit` |
| LOG-003 | Levels and files | `logging.level.<name>`, `logging.file.path`, `logging.logback.rollingpolicy.*` (`max-file-size` 10 MB and `max-history` 7 by default, 1 GB and 30 in the example). Without settings, no file. | `application.yml.example`, observed | `unit` |
| LOG-003a | JSON outputs | `logging.structured.format.console` and `logging.structured.format.file` are independent. `ecs` and `logstash` accepted. Other formats rejected. | Spring Boot 4 | `operations_logs`, `operations_structured_destinations` |
| LOG-004 | Sentry | `sentry.dsn`, `environment`, `tags`: an error is sent if `dsn` is not empty. A warning alone sends nothing, it goes along with the next error (observed). | `L/config/SentryConfiguration.kt` | `unit` with a fake Sentry |

## 11. Accepted differences

| Difference | Reason |
|---|---|
| `causeStackTrace` and `trace` do not contain a Java stack | There is none. We keep the first line (class and message) and the chain of causes. |
| `ready` always before `stats` | The reference's order is chance. |
| Bounded resume queue and slow client | Memory. See SES-009 and WSK-011. |
| `voice.token` masked in logs | Secret. |
| No password: refusal to start | A server that rejects everything is a configuration error. |
| Java-specific metrics missing | Not applicable. |
| Headers specific to Undertow or Tomcat (`Sec-WebSocket-Location`, empty `Accept-Patch`, `Transfer-Encoding`) | No client uses them. |

## 12. Differences between the two references

Same series of requests on both images, on December 26, 2026. Everything else is identical.

| Point | Official image | Modified image (`70-additions.md`) | Ours |
|---|---|---|---|
| `message` in errors | present | **missing**: Spring Boot 4 renamed `server.error.include-message` to `spring.web.error.include-message`, and the old name is ignored | present |
| `?trace=true` | adds `trace` | no effect, same cause | present |
| Unreadable track, exception without message (`decodetrack`, `decodetracks`, `PATCH` of a player) | 500, `No message available` | 200, empty body | 500 |
| `Lavalink-Api-Version` on an unexpected 500 | missing | present | present |
| WebSocket compression offered | rejected | accepted | rejected |
