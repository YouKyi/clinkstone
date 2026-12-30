# 30. Sources, network, encoded tracks, IP address rotation (lavaplayer 2.2.7)

Functional inventory of lavaplayer's sources, of its HTTP layer, of the binary track format and of the IP route planner, as Lavalink 4.3.0 uses them. It serves as the reference for the rewrite in Rust: each row describes an observable behavior, with its values, its order and its exact texts.

**Sources read**: lavaplayer, tag `2.2.7` (commit `943194644f4025f7e753c2a8b6a246a5c2460a35`); Lavalink, tag `4.3.0` (commit `cb2b3b4ad3a302f2c0f511d5ec04788657e2d133`), for the configuration and the API; five SoundCloud overrides (section 8); the YouTube plugin (commit `7e11ffa8`), only for its reading of `ratelimit`.

**Conventions**

- Paths without a prefix: relative to `main/src/main/java/com/sedmelluq/discord/lavaplayer/`. `LL:` = `LavalinkServer/src/main/java/lavalink/server/`. `ROT:` = `extensions/youtube-rotator/src/main/java/com/sedmelluq/lava/extensions/youtuberotator/`. `YTP:` = `plugin/src/main/java/dev/lavalink/youtube/plugin/` (youtube-source). `OVR:` = modified Lavalink image, not published (see `70-additions.md`).
- Errors: `SEVERITY` "exact text". `N` = status code, `X` = variable value. "cause" = wrapped Java exception. **These texts do not arrive in `message` at load time**: see SRC-012 and SRC-013.
- "Unknown" for a duration = `9223372036854775807` (`Long.MAX_VALUE`).
- "Deduced": established by following the code, not observed at run time. "Simulated": checked by a small program that copies the code. "NOT CHECKED": the source alone does not settle it (list in section 17).
- The regular expressions are those of `java.util.regex`, applied with `matches()` (full match) unless "search" is stated. See SRC-028 before porting them.
- The numbers have deliberate gaps, to add rows without renumbering.

| Range | Content |
|---|---|
| SRC-001 to 029 | loading |
| SRC-030 to 059 | `http` source |
| SRC-060 to 089 | playlists and HLS |
| SRC-090 to 099 | `local` source |
| SRC-100 to 139 | SoundCloud, upstream version |
| SRC-140 to 159 | Bandcamp |
| SRC-160 to 179 | Twitch |
| SRC-180 to 199 | Vimeo |
| SRC-200 to 219 | NicoNico |
| SRC-220 to 269 | legacy YouTube |
| SRC-270 to 289 | Getyarn, Beam, Yandex Music |
| TRK-001… | encoded tracks |
| NET-001… | common HTTP |
| NET-101… | SSRF entry points |
| RP-001… | IP route planner |
| YK-SC-01… | our SoundCloud overrides |

See also: `20-media-and-player.md` (format detection, containers, playlists, player), `50-youtube.md` (YouTube plugin), `10-server.md` (API).

---

## 1. Loading

`GET /v4/loadtracks` and `PATCH …/players/{guildId}` with `track.identifier` go through the same synchronous call. It queries the sources in order, follows the references they return, and wraps every error.

| ID | Function | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| SRC-001 | Entry point | The identifier is passed **as is**: no `trim`, no case change, no length limit. Reference title null at the start. Info log `Got request to load for identifier "{identifier}"`. | LL:player/AudioLoaderRestHandler.kt:53-61; LL:util/loading.kt:14-15 | rest-diff: identifier preceded by a space |
| SRC-002 | Source order | 1. built-in `youtube`; 2. `soundcloud`; 3. `bandcamp`; 4. `twitch`; 5. `vimeo`; 6. `niconico`; 7. `local`; 8. the `AudioSourceManager`s provided by plugins, in injection order; 9. what plugins add through `AudioPlayerManagerConfiguration` (including the plugin's `youtube` source); 10. **`http`, always last**. The first non-null response wins. | LL:config/AudioPlayerConfiguration.kt:116-219; player/DefaultAudioPlayerManager.java:436-454 | rest-diff: `sourceManagers` of `/v4/info`, all sources enabled |
| SRC-003 | Enabling | `lavalink.server.sources.*` missing: `youtube`, `bandcamp`, `soundcloud`, `twitch`, `vimeo`, `http` are `true`; `nico` and `local` are `false`. The shipped example file says on the contrary `youtube: false`, `nico: true`. The key is `nico`, the source name `niconico`. | LL:config/AudioSourcesConfig.kt:11-20; LavalinkServer/application.yml.example:20-29 | rest-diff: `/v4/info` without a `sources` section |
| SRC-004 | Sources never registered | Getyarn, Beam and Yandex Music exist in lavaplayer but no Lavalink option enables them. Their URLs fall to the `http` source. | source/AudioSourceManagers.java; LL:config/AudioPlayerConfiguration.kt:116-217 | rest-diff: `/v4/info`, all options set to `true` |
| SRC-005 | Followed references | A source can respond with another reference (identifier, optional title, optional container). The search then **starts again from the first source**. Five rounds at most: the original reference then four references. If the fifth round still returns a reference, the result is `empty`, **without error**. | player/DefaultAudioPlayerManager.java:43,419-433 | replay: chains of 4 then 5 redirects |
| SRC-006 | Reference with a container | If the reference carries an already known container, only the sources that probe (`local`, `http`) are queried. | player/DefaultAudioPlayerManager.java:438-440 | replay: local M3U containing an HLS playlist |
| SRC-007 | `null` versus `NO_TRACK` | `null`: move on to the next source. `NO_TRACK` (reference with a null identifier): the search **stops**, result `empty`, no other source is tried. | player/DefaultAudioPlayerManager.java:422,432; track/AudioReference.java:11 | replay: YouTube video not found, log of contacted hosts |
| SRC-008 | Who returns `NO_TRACK` | YouTube: video not found, invalid identifier in a URL, empty search. SoundCloud: filtered preview, empty search, empty "likes" or 404 page. Bandcamp: 404 page, empty search. Twitch: channel offline. All other outcomes are `null` or an error. | sections 7 to 13 | replay: one case per source |
| SRC-009 | 11-character text | Any text of 11 characters `[a-zA-Z0-9_-]` is taken by YouTube as a video identifier. If it does not exist: `NO_TRACK`, so the following sources are never queried. Example: `hello-world`. | source/youtube/DefaultYoutubeLinkRouter.java:15-144 | replay: `hello-world`, fake YouTube "unavailable" |
| SRC-010 | Result types | Nothing → `empty`. A track → `track`. A playlist marked "search" → `search`: **array of tracks only, the name is lost**. Another playlist → `playlist` with `info.name`, `info.selectedTrack`, `pluginInfo`, `tracks`. An empty playlist remains `playlist`. | LL:player/AudioLoaderRestHandler.kt:68-91 | rest-diff: one case of each type |
| SRC-011 | `selectedTrack` | Index of the chosen track, otherwise `-1`. Only YouTube chooses one (playlist opened with a video, mix). SoundCloud, Bandcamp and the others: always `-1`. | LL:util/util.kt:78-80 | replay: SoundCloud playlist, then `watch?v=…&list=…` |
| SRC-012 | Load error: message | **Every** exception is wrapped, even an error already worded by the source. HTTP 200, `loadType` = `error`, `data.message` = "Something went wrong while looking up the track." (**always this text**), `data.severity` = `fault` (always). | LL:util/loading.kt:14-25; LL:player/AudioLoaderRestHandler.kt:60-66 | rest-diff: URL returning 403 |
| SRC-013 | Load error: cause | `data.cause` = `com.sedmelluq.discord.lavaplayer.tools.FriendlyException: Something went wrong while looking up the track.`: it is the wrapper itself, not the root cause (unlike `TrackExceptionEvent`). The source's precise text exists only in `data.causeStackTrace`, on a line `Caused by: com.sedmelluq.discord.lavaplayer.tools.FriendlyException: {text}`, followed by the deeper `Caused by:` lines. Our `causeStackTrace` must contain these same lines: that is where clients classify failures. | LL:util/util.kt:155-160,170-171 | rest-diff: compare the `Caused by:` lines |
| SRC-014 | `java.lang.Error` errors | Out of memory, stack overflow, missing class: not wrapped, 500 response. | LL:util/loading.kt:17-18 | unit: Rust equivalent, panic in a source |
| SRC-015 | Failure after loading | If encoding or conversion fails (null author, text longer than 65535 bytes), HTTP 200, `loadType` = `error`, message = that of the exception (can be `null`), `fault`. The first line of `causeStackTrace` repeats this message, not the fixed text of SRC-012 (observed). A single faulty track makes the whole playlist fail. | LL:player/AudioLoaderRestHandler.kt:92-104 | replay: Bandcamp album without an artist |
| SRC-016 | `info` fields | `identifier`, `isSeekable`, `author`, `length` (exact duration measured by the player if it exists, otherwise the source's duration), `isStream`, `position`, `title`, `uri`, `sourceName` (name of the source that created the track), `artworkUrl`, `isrc`. `userData` = the client's object, otherwise `{}`. | LL:util/util.kt:51-76; track/BaseAudioTrack.java:133-141 | rest-diff: `http` track with all fields |
| SRC-017 | Default values | For `http` and `local`: title "Unknown title", author "Unknown artist", unknown duration, `uri` = `identifier`. A null value never replaces a value already set; an **empty** string does replace. The other sources do not have these defaults, unless stated. | track/info/AudioTrackInfoBuilder.java:65-163 | rest-diff: MP3 without tags |
| SRC-018 | `isStream`, `isSeekable` | `isStream` = value given by the source, otherwise "unknown duration". `isSeekable` = opposite of `isStream`, except built-in YouTube: always `true`. | track/info/AudioTrackInfoBuilder.java:126-139; track/BaseAudioTrack.java:76-78 | rest-diff: live stream then file |
| SRC-019 | Position before playback | Any value is accepted and read back as is, even on a stream or beyond the duration. It is written in the encoded track. | track/playback/PrimordialAudioTrackExecutor.java:46-54 | rest-diff: `decodetrack`, position 42000 on a stream |
| SRC-020 | Loading from the player | `track.identifier`: error → **400** with the same generic message; nothing → 400 "No matches found for identifier"; playlist or search → 400 "Cannot play a playlist or search result". Pause is changed **before** loading, so even if the latter fails. | LL:player/PlayerRestHandler.kt:191-211 | rest-diff: `PATCH` with `ytsearch:` |
| SRC-021 | Search disabled | `youtubeSearchEnabled: false`, `soundcloudSearchEnabled: false` (default `true`): the built-in source returns `null` for its search prefixes. The search continues and ends in `empty`. | LL:config/ServerConfig.kt:31-62; source/soundcloud/SoundCloudAudioSourceManager.java:143-169 | rest-diff: `scsearch:x`, option set to `false` |
| SRC-022 | Adjustable timeouts | `timeouts.connectTimeoutMs`, `connectionRequestTimeoutMs`, `socketTimeoutMs`: 3000 each by default. Applied before the sources are created, to all built-in sources. | LL:config/AudioPlayerConfiguration.kt:54-56; tools/io/HttpClientTools.java:54-66 | replay: server responding after 4 s, timeout 3 s then 5 s |
| SRC-023 | Asynchronous loading | Used only by plugins. Queue of 5000 requests, 10 threads at most. Queue full: `SUSPICIOUS` "Cannot queue loading a track, queue is full.". Unworded error: `FAULT` "Something went wrong when looking up the track" (**without a final period**, "when" and not "while"); an already worded error is passed through as is, unlike SRC-012. | player/DefaultAudioPlayerManager.java:44-45,80-81,181-218 | unit: plugin interface |
| SRC-024 | Log levels | `COMMON`: debug `Common failure for {}: {}`. `SUSPICIOUS`: warn `Suspicious exception for {}`. `FAULT`: error `Error in {}`. | tools/ExceptionTools.java:109-122 | unit: captured log |
| SRC-025 | Error with a diagnostic number | Form "{message} EID: {uuid}, {name}<redacted>": the full value goes to the log (warn), not to the client. The UUID changes every time: to be normalized in comparisons. | tools/ExceptionTools.java:128-138 | replay: HTML response where JSON is expected |
| SRC-026 | Errors during playback | Outside loading, the text worded by the source arrives directly in `TrackExceptionEvent`. An unworded error becomes `FAULT` "Something broke when playing the track.". Details in `20-media-and-player.md`. | track/playback/LocalAudioTrackExecutor.java:121 | ws-diff: encoded track pointing to a dead URL |
| SRC-027 | Seconds to milliseconds | Multiplication by 1000. Beyond `Long.MAX_VALUE / 1000`: "Cannot convert N to millis - would overflow.". | tools/Units.java:15-23 | unit: limit values |
| SRC-028 | Semantics of Java texts | `trim()` removes characters ≤ U+0020, not Unicode spaces. In Java regex, `\d` and `\s` are ASCII and `.` excludes `\n`, `\r`, U+0085, U+2028, U+2029. With the `regex` crate, disable Unicode on these classes (`(?-u:\d)`) and write `[^\n\r\u{85}\u{2028}\u{2029}]` for `.`. Anchor with `\A…\z`. | `java.util.regex` (JDK) | unit: table of trap strings |

### Which text to read, and where

| Situation | HTTP | `message` field | Precise text |
|---|---|---|---|
| `GET /v4/loadtracks` fails | 200, `error` | generic (SRC-012) | `data.causeStackTrace` |
| Player `PATCH` with `identifier` fails | 400 | generic (SRC-020) | nowhere, except `trace` if the client asks for it (`10-server.md`) |
| Playback fails | WebSocket `TrackExceptionEvent` | the source's text | `message`, then `cause` = root cause |

---

## 2. Encoded tracks

An encoded track is a binary message, written in standard Base64 (`+`, `/`, `=` padding). Big-endian integers.

```
header    int32       bits 31-30 = flags (1 = "version present"), bits 29-0 = body size in bytes
body v3   u8          version = 3
          UTF         title
          UTF         author
          int64       length, in ms (unknown = 7F FF FF FF FF FF FF FF)
          UTF         identifier
          bool        isStream
          bool [UTF]  uri          00 = null; 01 then the text
          bool [UTF]  artworkUrl   same
          bool [UTF]  isrc         same
          UTF         source name
          …           source-specific fields (none, except http and local)
          int64       position, in ms

UTF       u16 number of BYTES, then the bytes in "modified UTF-8"
bool      01 or 00 on write; on read, any non-zero byte is true
```

| Version | Header flag | Version byte | `uri` | `artworkUrl`, `isrc` |
|---|---|---|---|---|
| 1 | 0 | **missing** | missing | missing |
| 1 (rare form) | 1 | 0 or 1 | missing | missing |
| 2 | 1 | 2 | present | missing |
| 3 | 1 | 3 | present | present |
| 4 to 255 | 1 | read as 3 | present | present |

| ID | Function | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| TRK-001 | Envelope | Standard Base64 with padding, no line breaks. Lavalink always writes version 3, so every track starts with the byte `0x40` and the text with `QA`. | LL:util/util.kt:137-141 ; player/DefaultAudioPlayerManager.java:37-38 | unit: examples A to E |
| TRK-002 | Header | `size \| (1 << 30)`. Size = number of bytes in the body, version byte included, header excluded. | tools/io/MessageOutput.java:49-52 | unit: examples A to E |
| TRK-003 | Field order | That of the schema above. | player/DefaultAudioPlayerManager.java:221-239 | rest-diff: `encoded` identical byte for byte |
| TRK-004 | Modified UTF-8 | U+0001 to U+007F: 1 byte. U+0000: `C0 80`. U+0080 to U+07FF: 2 bytes. U+0800 to U+FFFF: 3 bytes. Above that: **two surrogates of 3 bytes each** (6 bytes), never 4 bytes. `𝄞` (U+1D11E) = `ED A0 B4 ED B4 9E`. `std::str::from_utf8` rejects these sequences: write a codec by hand. | player/DefaultAudioPlayerManager.java:226-229 (`writeUTF`) | unit: emoji, U+0000, lone surrogate |
| TRK-005 | Text too long | More than 65535 bytes after encoding: encoding fails (`UTFDataFormatException`). On load, see SRC-015. | `java.io.DataOutputStream.writeUTF` | replay: title of 70000 characters |
| TRK-006 | Required text is null | `title`, `author` or `identifier` null: `NullPointerException`, see SRC-015. Real cases: Bandcamp album with no artist, Twitch stream with no title. | player/DefaultAudioPlayerManager.java:226-229 | replay: Twitch, `lastBroadcast.title` null |
| TRK-007 | Optional texts | `uri`, `artworkUrl`, `isrc`: a presence boolean, then the text. An empty string is present (`01 00 00`), different from `null` (`00`). | tools/DataFormatTools.java:169-188 | unit: empty versus null |
| TRK-008 | Written `length` | That of the source (`info.length`), not the exact duration measured by the player: `info.length` in the JSON and the encoded duration can differ. | player/DefaultAudioPlayerManager.java:228 ; track/BaseAudioTrack.java:133-141 | ws-diff: `TrackStartEvent` of a variable bitrate MP3 |
| TRK-009 | Source name | Compared exactly, case sensitive: `youtube`, `soundcloud`, `bandcamp`, `twitch`, `vimeo`, `niconico`, `http`, `local`, and outside Lavalink `getyarn.io`, `beam.pro`, `yandex-music`. | player/DefaultAudioPlayerManager.java:291-295,313-323 | rest-diff: `sourceName` of each source |
| TRK-010 | Own fields | **None** for YouTube, SoundCloud, Bandcamp, Twitch, Vimeo, NicoNico, Getyarn, Beam, Yandex. For `http` and `local`: one UTF, `probe_name` or `probe_name\|parameters`. A plugin can write its own. | source/ProbingAudioSourceManager.java:48-53 | unit: examples A and E |
| TRK-011 | Probe names | `wav`, `matroska/webm`, `mp4`, `flac`, `ogg`, `mp3`, `adts`, `mpegts-adts`, `m3u\|hls-outer`, `m3u\|hls-inner`. Reading: cut at the first `\|`, exact comparison (CNT-011, CNT-012). | source/ProbingAudioSourceManager.java:55-68 | rest-diff: `encoded` of each format |
| TRK-012 | SoundCloud identifier | The identifier carries the chosen format: `O:`, `U:`, `M:` (and `A:` for us) followed by the transcoding URL. So it changes if the format choice changes (YK-SC-02). | source/soundcloud/DefaultSoundCloudFormatHandler.java:62-80 | replay: `encoded` of a SoundCloud track |
| TRK-013 | Position | Current position of the track at the time of encoding: 0 for `loadtracks`, the real position in events and the player `GET`. | player/DefaultAudioPlayerManager.java:236 | ws-diff: `TrackEndEvent` after 5 s |
| TRK-014 | Implicit version 1 | Flag 1 missing: no version byte, version 1 fields. `uri`, `artworkUrl`, `isrc` = `null`. | player/DefaultAudioPlayerManager.java:248-259 | unit: example D |
| TRK-015 | Explicit versions 0 and 1, version 2 | Flag present and byte 0 or 1: version 1 fields. Byte 2: `uri` as well. | player/DefaultAudioPlayerManager.java:248-259 | unit: example C |
| TRK-016 | Version above 3 | Accepted and read as version 3 (unsigned byte, up to 255). No rejection. | player/DefaultAudioPlayerManager.java:248-259 | unit: example A, byte 4 set to 9 |
| TRK-017 | Second flag | Bit 31 is ignored: a `C0 …` header reads like `40 …`, an `80 …` header like a version 1. | tools/io/MessageInput.java:38-39 | unit: bit 31 set |
| TRK-018 | Zero size | Header `00 00 00 00` or `40 00 00 00`: no message, then `NullPointerException` on the Lavalink side: 500, with the detailed text of the exception. | tools/io/MessageInput.java:41-43 ; LL:util/util.kt:131-134 | rest-diff: `AAAAAA==` |
| TRK-019 | Missing source | Unknown name or disabled source: the position is still read right after the name, then `IllegalStateException` "Failed to decode track due to a mismatching version or missing source manager": 500. | player/DefaultAudioPlayerManager.java:260-269,313-323 ; LL:util/util.kt:133-134 | rest-diff: example D, Vimeo disabled |
| TRK-020 | Unknown probe | `http` or `local` with an unknown probe name: same error as TRK-019. | source/ProbingAudioSourceManager.java:62-67 | rest-diff: probe `mp3x` |
| TRK-021 | Unknown probe parameter | Not checked at decoding: the track is accepted, then fails at playback. `m3u` without a parameter: `NullPointerException`. `pls`, `plain`: `UnsupportedOperationException`. Unknown parameter: "Unsupported parameters: X". All under "Something broke when playing the track.". | container/playlists/M3uPlaylistContainerProbe.java:106-120 | ws-diff: track `m3u\|x` started |
| TRK-022 | Extra bytes inside the message | Skipped without error. A track with fields appended at the end by a plugin stays readable by another version. | player/DefaultAudioPlayerManager.java:267 ; tools/io/MessageInput.java:61-69 | unit: example C, 4 bytes added, size adjusted |
| TRK-023 | Bytes after the message | Ignored: only the first message is read. | LL:util/util.kt:131-134 | unit: example A followed by `FF FF` |
| TRK-024 | Truncated message | `EOFException`: 500. Same result if the announced size is too small for the fields. One extra byte announced: `Bytes to skip: 1 actual: 0`. | tools/io/MessageInput.java:45,64-66 | rest-diff: example A cut at 50 bytes |
| TRK-025 | Invalid UTF | Impossible byte sequence: `UTFDataFormatException`: 500, for example `malformed input around byte 0`. | `java.io.DataInputStream.readUTF` | rest-diff: byte `FF` in the title |
| TRK-026 | Invalid Base64 | `IllegalArgumentException`: 500. An unencoded `+` in the `decodetrack` URL arrives as a space, hence 500 (observed). Missing padding: accepted (observed), but incomplete padding such as `ab=` is rejected. | LL:util/util.kt:132 | rest-diff: `encodedTrack` without `=`, with `-` and `_` |
| TRK-027 | Returned text | `decodetrack` and `decodetracks` return in `encoded` the string received, **without re-encoding it**: a version 1 stays a version 1. A single faulty track makes the whole `decodetracks` fail. | LL:player/AudioLoaderRestHandler.kt:110-132 | rest-diff: example D, Vimeo enabled |
| TRK-028 | `decodetrack` parameters | `encodedTrack` takes precedence over `track`. Neither of the two: 400 "No track to decode provided". Empty list for `decodetracks`: 400 "No tracks to decode provided". | LL:player/AudioLoaderRestHandler.kt:110-128 | rest-diff: the three cases |
| TRK-029 | No content verification | Decoding checks neither the URL, nor the identifier, nor the duration, and makes no request. Yet the decoded identifier will be used as is at playback: see NET-112. | player/DefaultAudioPlayerManager.java:242-270 | rest-diff: `http` to `http://127.0.0.1/` |
| TRK-030 | `isSeekable` after decoding | Recomputed: the opposite of `isStream`, except YouTube (always `true`). It is not in the format. | track/BaseAudioTrack.java:76-78 | rest-diff: example A |

### Example A: `http` radio, version 3 (113 bytes, body of 109)

```
Pos  Field         Bytes                                                         Value
0    header        40 00 00 6D                                                   flag 1, size 0x6D = 109
4    version       03
5    title         00 0D 55 6E 6B 6E 6F 77 6E 20 74 69 74 6C 65                  "Unknown title"
20   author        00 0E 55 6E 6B 6E 6F 77 6E 20 61 72 74 69 73 74               "Unknown artist"
36   length        7F FF FF FF FF FF FF FF                                       unknown
44   identifier    00 15 68 74 74 70 3A 2F 2F 72 2E 65 78 61 6D 70 6C 65 2F 6C 69 76 65   "http://r.example/live"
67   isStream      01                                                            true
68   uri           01 00 15 68 74 74 70 3A 2F 2F 72 2E 65 78 61 6D 70 6C 65 2F 6C 69 76 65   present, same text
92   artworkUrl    00                                                            null
93   isrc          00                                                            null
94   source        00 04 68 74 74 70                                             "http"
100  probe         00 03 6D 70 33                                                "mp3" (field specific to http)
105  position      00 00 00 00 00 00 00 00                                       0
```

Base64: `QAAAbQMADVVua25vd24gdGl0bGUADlVua25vd24gYXJ0aXN0f/////////8AFWh0dHA6Ly9yLmV4YW1wbGUvbGl2ZQEBABVodHRwOi8vci5leGFtcGxlL2xpdmUAAAAEaHR0cAADbXAzAAAAAAAAAAA=`

### Example B: SoundCloud, version 3, title "Été 𝄞" (175 bytes, body of 171)

```
Pos  Field         Bytes                                                         Value
0    header        40 00 00 AB                                                   flag 1, size 171
4    version       03
5    title         00 0C C3 89 74 C3 A9 20 ED A0 B4 ED B4 9E                     12 bytes: "É t é" space, then 𝄞 as two surrogates
19   author        00 01 61                                                      "a"
22   length        00 00 00 00 00 00 03 E8                                       1000 ms
30   identifier    00 27 55 3A 68 74 74 70 73 3A 2F 2F 61 70 69 2D 76 32 2E 73 6F 75 6E 64 63 6C 6F 75 64 2E 63 6F 6D 2F 6D 65 64 69 61 2F 78   U:https://api-v2.soundcloud.com/media/x
71   isStream      00                                                            false
72   uri           01 00 1A 68 74 74 70 73 3A 2F 2F 73 6F 75 6E 64 63 6C 6F 75 64 2E 63 6F 6D 2F 61 2F 62   "https://soundcloud.com/a/b"
101  artworkUrl    01 00 24 68 74 74 70 73 3A 2F 2F 69 31 2E 73 6E 64 63 64 6E 2E 63 6F 6D 2F 61 2D 6F 72 69 67 69 6E 61 6C 2E 6A 70 67   "https://i1.sndcdn.com/a-original.jpg"
140  isrc          01 00 0C 46 52 58 32 30 32 36 30 30 30 30 31                  "FRX202600001"
155  source        00 0A 73 6F 75 6E 64 63 6C 6F 75 64                           "soundcloud", no own field
167  position      00 00 00 00 00 00 00 00                                       0
```

Base64: `QAAAqwMADMOJdMOpIO2gtO20ngABYQAAAAAAAAPoACdVOmh0dHBzOi8vYXBpLXYyLnNvdW5kY2xvdWQuY29tL21lZGlhL3gAAQAaaHR0cHM6Ly9zb3VuZGNsb3VkLmNvbS9hL2IBACRodHRwczovL2kxLnNuZGNkbi5jb20vYS1vcmlnaW5hbC5qcGcBAAxGUlgyMDI2MDAwMDEACnNvdW5kY2xvdWQAAAAAAAAAAA==`

### Example C: YouTube, version 2, position 42 s (96 bytes, body of 92)

```
Pos  Field         Bytes                                                         Value
0    header        40 00 00 5C                                                   flag 1, size 92
4    version       02
5    title         00 01 54                                                      "T"
8    author        00 01 41                                                      "A"
11   length        00 00 00 00 00 03 40 08                                       213000 ms
19   identifier    00 0B 64 51 77 34 77 39 57 67 58 63 51                        "dQw4w9WgXcQ"
32   isStream      00                                                            false
33   uri           01 00 2B 68 74 74 70 73 3A 2F 2F 77 77 77 2E 79 6F 75 74 75 62 65 2E 63 6F 6D 2F 77 61 74 63 68 3F 76 3D 64 51 77 34 77 39 57 67 58 63 51   "https://www.youtube.com/watch?v=dQw4w9WgXcQ"
79   source        00 07 79 6F 75 74 75 62 65                                    "youtube": no artworkUrl or isrc in version 2
88   position      00 00 00 00 00 00 A4 10                                       42000 ms
```

Base64: `QAAAXAIAAVQAAUEAAAAAAANACAALZFF3NHc5V2dYY1EAAQAraHR0cHM6Ly93d3cueW91dHViZS5jb20vd2F0Y2g/dj1kUXc0dzlXZ1hjUQAHeW91dHViZQAAAAAAAKQQ`

### Example D: Vimeo, version 1 without flag (55 bytes, body of 51)

```
Pos  Field         Bytes                                                         Value
0    header        00 00 00 33                                                   no flag, size 51
4    title         00 01 54                                                      "T" (no version byte)
7    author        00 01 41                                                      "A"
10   length        00 00 00 00 00 00 EA 60                                       60000 ms
18   identifier    00 13 68 74 74 70 73 3A 2F 2F 76 69 6D 65 6F 2E 63 6F 6D 2F 31   "https://vimeo.com/1"
39   isStream      00                                                            false (no uri in version 1)
40   source        00 05 76 69 6D 65 6F                                          "vimeo"
47   position      00 00 00 00 00 00 00 00                                       0
```

Base64: `AAAAMwABVAABQQAAAAAAAOpgABNodHRwczovL3ZpbWVvLmNvbS8xAAAFdmltZW8AAAAAAAAAAA==`

### Example E: HLS through the `http` source, version 3 (129 bytes, body of 125)

```
Pos  Field         Bytes                                                         Value
0    header        40 00 00 7D                                                   flag 1, size 125
4    version       03
5    title         00 0D 55 6E 6B 6E 6F 77 6E 20 74 69 74 6C 65                  "Unknown title"
20   author        00 0E 55 6E 6B 6E 6F 77 6E 20 61 72 74 69 73 74               "Unknown artist"
36   length        7F FF FF FF FF FF FF FF                                       unknown
44   identifier    00 18 68 74 74 70 73 3A 2F 2F 68 2E 65 78 61 6D 70 6C 65 2F 61 2E 6D 33 75 38   "https://h.example/a.m3u8"
70   isStream      01                                                            true
71   uri           01 00 18 68 74 74 70 73 3A 2F 2F 68 2E 65 78 61 6D 70 6C 65 2F 61 2E 6D 33 75 38   same text
98   artworkUrl    00                                                            null
99   isrc          00                                                            null
100  source        00 04 68 74 74 70                                             "http"
106  probe         00 0D 6D 33 75 7C 68 6C 73 2D 6F 75 74 65 72                  "m3u|hls-outer"
121  position      00 00 00 00 00 00 00 00                                       0
```

Base64: `QAAAfQMADVVua25vd24gdGl0bGUADlVua25vd24gYXJ0aXN0f/////////8AGGh0dHBzOi8vaC5leGFtcGxlL2EubTN1OAEBABhodHRwczovL2guZXhhbXBsZS9hLm0zdTgAAAAEaHR0cAANbTN1fGhscy1vdXRlcgAAAAAAAAAA`

These five values were computed by a program that copies `writeUTF`, `writeLong` and `writeInt`, not by the real Java: the first `unit` test must confirm them.

---

## 3. Common HTTP

All sources go through Apache HttpClient 4.5.14, wrapped by lavaplayer. Its code is not in the repositories read: what comes from it is marked NOT CHECKED, and is easily captured with a fake site that records the requests received.

### 3.1 Connection

| ID | Function | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| NET-001 | Timeouts | Connection 3000 ms, waiting for a free connection 3000 ms, silence between two reads 3000 ms. **No total timeout**: a server that sends one byte every 2 s is never cut off. Setting: SRC-022. | tools/io/HttpClientTools.java:40-66 | replay: drip-fed response, then 4 s of silence |
| NET-002 | Cookies | Accepted and sent back ("standard" policy). One store per source, shared by all requests and all Discord servers, kept until shutdown. Exceptions: YouTube searches (never any cookies), YouTube requests (cleared at each use). | tools/io/HttpClientTools.java:71-96 | replay: `Set-Cookie`, then second request |
| NET-003 | Connection pool | 3000 in total, 1500 per host, reused with no lifetime limit. Each source has its own. | tools/http/ExtendedHttpClientBuilder.java:121-136 | replay: count the connections over ten tracks |
| NET-004 | Default headers | Without a source-specific setting: `Host`, `Connection: Keep-Alive`, `User-Agent: Apache-HttpClient/4.5.14 (Java/…)`, `Accept-Encoding: gzip,deflate`. NOT CHECKED, to be captured on the reference. | dependency `httpclient` 4.5.14 | replay: headers recorded by the fake site |
| NET-005 | Compressed response | `gzip` and `deflate` decompressed automatically; `Content-Length` then disappears, so the length becomes unknown. NOT CHECKED. | dependency `httpclient` 4.5.14 | replay: MP3 served with `Content-Encoding: gzip` |
| NET-006 | DNS and multiple addresses | Resolution on **every** new connection, with no cache of lavaplayer's own. Addresses tried in the order received, 3 s each. The next address is tried after a timeout, a rejection or no route, **not** after a TLS error. | tools/http/ExtendedConnectionOperator.java:57-91,129-166 | replay: name with two addresses, the first one closed |
| NET-007 | Forced source address | With the IP route planner, only remote addresses of the same family as the local address are tried. None: `NoRouteToHostException` "Local address protocol does not match any remote addresses.". | tools/http/ExtendedConnectionOperator.java:61-63,87-90,168-187 | unit: IPv6 local, IPv4 remote |
| NET-008 | Details of a failed connection | Added as a suppressed exception, so visible in `causeStackTrace` under `Suppressed:`. Missing for a DNS failure. Exact text below. | tools/http/ExtendedConnectionOperator.java:231-291 | replay: closed port, read `causeStackTrace` |
| NET-009 | TLS | JDK authorities plus one embedded certificate (`dst-root-ca-x3`). Host name verified. Invalid certificate = input/output error, same handling as a network failure. | tools/http/ExtendedHttpClientBuilder.java:100-109,138-152 | replay: expired certificate, then wrong name |
| NET-010 | `ICY 200 OK` status line | Accepted and treated as `HTTP/1.0 200 OK`. Concerns old Shoutcast radios. The documentation of `hyper` (on which `reqwest` is built) classifies an invalid HTTP version as a parse error: plan separate handling, to be confirmed by a test. | tools/http/ExtendedHttpClientBuilder.java:176-204 | replay: raw server answering `ICY 200 OK` |
| NET-011 | Junk lines | Up to 11 lines before the status line are skipped (observed); at the twelfth: `SUSPICIOUS` "The server is giving us garbage.". The text "ICY protocol is not supported." exists but is no longer reachable. | tools/http/ExtendedHttpClientBuilder.java:164-173 | replay: 5 then 15 junk lines |
| NET-012 | Proxy | `httpConfig`: `proxyHost` (empty = none), `proxyPort` 3128, `proxyUser`, `proxyPassword`; credentials sent only if `proxyUser` is not empty. **Applies to the `http` source only**: neither to the HLS streams it detects (SRC-083), nor to SoundCloud, YouTube and the others. | LL:config/HttpConfig.kt:3-8 ; LL:config/AudioPlayerConfiguration.kt:199-214 | replay: fake proxy, compare the requests seen |
| NET-012a | Optional proxy per source | The HTTP client of each built-in source keeps the same proxy for its reads and its HLS list. Only the proxy receives the credentials. TLS verifies the initial name after CONNECT to an allowed IP. | [CFG-019a](10-server.md#10-configuration-metrics-logs) | `operations_proxy_tunnel`, `net_111_114_133_dns_and_proxy` |

Text of the connection details (NET-008); the last three lines only appear if they have content, the addresses are separated by `, `:

```
Encountered when opening a connection with the following details:
  host: http://example.test
  localAddress: <unspecified>
  remoteAddress: example.test/192.0.2.1:80
  connectTimeout: 3000
  triedAddresses: example.test/192.0.2.1
  untriedAddresses: …
  unsuitableAddresses: …
```

### 3.2 Statuses, redirects, common errors

| ID | Function | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| NET-020 | Success statuses | 200, 203, 206. Everything else is a failure, **including 201, 202 and 204**. | tools/io/HttpClientTools.java:154-157 | replay: MP3 served with 202 |
| NET-021 | Redirect statuses | 301, 302, 303, 307, and only with a `Location` header. **308 is not followed.** | tools/io/HttpClientTools.java:118-148 | replay: one case per code |
| NET-022 | `Location` resolution | `java.net.URI(url).resolve(location)`: RFC 2396 rules, stricter than and slightly different from RFC 3986 (empty reference or `?x=y` alone: NOT CHECKED). `Location` with a space, `\|`, `{`…: unredacted `IllegalArgumentException`. | tools/io/HttpClientTools.java:128-135 | replay: relative `Location`, with `..`, with a space |
| NET-023 | Automatic redirects | Sources other than `http` let Apache follow the redirects of `GET` and `HEAD` (50 at most, loops rejected: NOT CHECKED). A `POST` is not redirected, except 303. | dependency `httpclient` 4.5.14 | replay: Bandcamp page redirected twice |
| NET-024 | Rejected status, usual form | `java.io.IOException: Invalid status code for {context}: N`. | tools/io/HttpClientTools.java:164-183 | replay: 500 on each call site |
| NET-025 | Rejected status, line lists | `java.io.IOException: Unexpected response code N from {name}`. | tools/io/HttpClientTools.java:289-298 | replay: HLS list with 403 |
| NET-026 | Rejected status, segments | `java.lang.RuntimeException: java.io.IOException: Invalid status code from {URL} URL: N`. | tools/http/HttpStreamTools.java:13-34 | replay: SoundCloud segment with 403 |
| NET-027 | Rejected status, JSON (Twitch, Beam) | 404: null result, no error at this level. Other: `SUSPICIOUS` "Server responded with an error.", cause `IllegalStateException` "Response code from channel info is N". | tools/io/HttpClientTools.java:265-278 | replay: Twitch API with 500 then 404 |
| NET-028 | JSON type required | `Content-Type` must start with `application/json` (case sensitive), otherwise "Expected JSON content type, got X EID: {uuid}, responseContent<redacted>". | tools/io/HttpClientTools.java:190-205 | replay: HTML page instead of the JSON |
| NET-029 | Connection retry | Server that closes without answering: up to 5 sends in total. Other network errors: Apache rules (3 retries, never after DNS, rejection, timeout or TLS: NOT CHECKED). No pause between two attempts. **Rust difference, work package 24.** Pool limited to 30 s of inactivity, like the DNS cache. A GET or HEAD left unanswered on a reused connection is sent once again on a fresh one. On a close without response, outside audio playback, the five sends are kept, each on a fresh connection after the first. Audio playback bounds new requests itself (NET-043). | tools/io/HttpClientTools.java:310-323 | replay: server that closes 4 then 5 times |
| NET-030 | Resend decided by the source | Before each send, the source can modify the request (headers, URL). After the response or after an exception, it can ask to send everything again, without pause. Used by SoundCloud (401), YouTube (401, dropped connection), IP rotation (429). | tools/io/HttpInterface.java:66-98 | replay: 401 then 200 |

### 3.3 Persistent audio stream

Used by `http`, SoundCloud `M:`, Bandcamp, progressive Vimeo, NicoNico, Getyarn.

| ID | Function | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| NET-040 | Request | `GET`. Header `Range: bytes={position}-` **only if the position is greater than 0**. Neither `Accept`, nor `Icy-MetaData`. | tools/io/PersistentHttpStream.java:93-101 | replay: headers received at start and after resume |
| NET-041 | Status check on load | A single request, status returned as is to the source, which decides. | tools/io/PersistentHttpStream.java:62-66 | replay: 500 on load, a single request seen |
| NET-042 | Status check on playback | 200, 203, 206 required, otherwise `RuntimeException` "Not success status code: N" (redirects included). Status 500 and above: **one** immediate second request, then the error. **Rust, work package 24.** 5xx and, without a route planner, 429 during playback follow NET-043. With a route planner, a 429 keeps the rotation and its own limit (NET-030). During detection, the second request remains immediate, with no extra wait. | tools/io/PersistentHttpStream.java:83-111,120-126 | replay: 503 then 200 at startup |
| NET-043 | Resume after a dropped connection | On each read, if the error is retryable (NET-044), new connection at the position reached, only once; the second error is propagated. No limit on the number of resumes over the whole track. **Rust difference, work package 24.** After an HTTP or HLS interruption, five retries on a fresh connection within 20 s maximum. Waits of 100, 200, 400, 800 and 1,600 ms, lengthened according to `Retry-After` within the remaining time. The budget includes reconnection, skipping the prefix and reading. It restarts at the next useful byte. Probing keeps a single immediate retry of the interrupted read, within its existing timeout. | tools/io/PersistentHttpStream.java:147-215 | replay: drop at 40% then at 70% |
| NET-044 | Retryable errors | Connection reset ("Connection reset"); read timeout ("Read timed out"); "SSL peer shut down incorrectly"; body shorter than `Content-Length`; equivalent Conscrypt system errors; TLS error caused by one of them. **Not** in the list: interrupted `chunked` body, connection failure, DNS. **Rust difference, work package 24.** Body interruptions, including while skipping a prefix, and network errors on reopening fall under the same read budget (NET-043). | tools/io/HttpClientTools.java:211-255 | replay: drop with `Content-Length`, then in `chunked` |
| NET-045 | Unverified resume | Nothing checks that the response is 206, nor `Content-Range`, nor the size, nor `ETag`. A server that ignores `Range` and answers 200 makes the file restart **from its beginning** in the middle of decoding. For a radio, that is the desired effect. 416: "Not success status code: 416". **Rust, work package 24.** Check of the start, the size and the available validator. If the server returns the whole file, the bytes already delivered are skipped (maximum 256 MiB). An HLS segment remains finite even without an HTTP length. | tools/io/PersistentHttpStream.java:120-145 | replay: server that ignores `Range` |
| NET-046 | Length | Read from `Content-Length` on the first response, only once. Missing: unknown. Non-numeric: `NumberFormatException`. Response without body: length 0. | tools/io/PersistentHttpStream.java:128-142 | replay: MP3 in `chunked` |
| NET-047 | Seek forward | Up to 524288 bytes: read and discarded on the same connection. Beyond that: new connection with `Range` if the length is known, otherwise everything is read and discarded. | tools/io/SeekableInputStream.java:85-102 ; tools/io/PersistentHttpStream.java:32,279-288 | replay: requests seen during a far seek |
| NET-048 | Seek backward | Known length: new connection with `Range`. Unknown: new connection from 0, then reading and discarding up to the position. End reached before: `EOFException` "Cannot skip any further.". | tools/io/SeekableInputStream.java:60-102 | replay: backward seek on a stream without length |
| NET-049 | Radio metadata | Title = `icy-description`, failing that `icy-url`. Author = `icy-name`. Read on load only. No title during the broadcast. Non-ASCII bytes probably read as Latin-1 ("Ã©" for a name in UTF-8): NOT CHECKED. | tools/io/PersistentHttpStream.java:290-309 | replay: `icy-name` with accents, in UTF-8 and in Latin-1 |

### 3.4 Response reading tools

| ID | Function | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| NET-060 | Lenient JSON | `//` and `/* */` comments, unquoted field names: accepted. Text after the value: ignored (observed). | tools/JsonBrowser.java:307-335 | unit: JSON with a comment |
| NET-061 | Navigation | Missing field, out-of-bounds index, access on the wrong type: "null", never an error. `values()` on an object returns its values. | tools/JsonBrowser.java:51-71,157-165 | unit: missing paths |
| NET-062 | Value as text | Integer: signed 64 bits. Decimal: Java `toString` (`1.0E10`, `0.5`). Boolean: `true`, `false`. Object or array: compact JSON. Null: `null`; "safe" variant: empty string. | tools/JsonBrowser.java:207-225,280-283 | unit: table of values |
| NET-063 | Value as number or boolean | Number, or fully numeric string; decimal truncated; otherwise the default value. Boolean: `true`/`false`, or these words as a string. | tools/JsonBrowser.java:232-278 | unit: `"12"`, `12.9`, `"12a"` |
| NET-064 | Line splitting | Body read entirely as UTF-8, split by `[\r\n\s]*\n[\r\n\s]*`: empty lines and whitespace around line endings disappear. A file with only `\r` forms **just one line**. | tools/DataFormatTools.java:140-143 | unit: `\n`, `\r\n`, `\r` files |
| NET-065 | Duration as text | Split by `[:.]`, base 60, in seconds: `1:02:03` = 3723000 ms, `3.25` = 205000 ms. Non-numeric part: `NumberFormatException`. | tools/DataFormatTools.java:151-159 | unit: table of durations |
| NET-066 | Extraction between two markers | First occurrence of the start, then first end after it; otherwise nothing. | tools/DataFormatTools.java:33-46 | unit: repeated markers |
| NET-067 | Empty segments | Five empty reads in a row count as the end of the stream. The normal end of a segment counts as one: after a normal segment, four empty segments are enough. At the very beginning, it takes five. | tools/io/ChainedInputStream.java:36-69 | replay: four then five empty segments |
| NET-068 | Response size | No limit: pages, JSON and lists are read entirely into memory. Intentional difference: bound it (`design.md`). | tools/DataFormatTools.java:141 | replay: 500 MB M3U, ours must reject it |

---

## 4. `http` source

Last source queried: it receives any URL that no one else took. One load request = one `GET` request, whose first bytes are used to recognize the format (`20-media-and-player.md`, section 1).

| ID | Function | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| SRC-030 | Schemes | `http://` and `https://`, **lowercase only**; `icy://host/x` becomes `http://host/x` (reference title kept). Anything else: `null`, hence `empty`. So `HTTP://…` returns `empty`. | source/http/HttpAudioSourceManager.java:63-68,99-106 | rest-diff: `HTTP://`, `icy://`, `ftp://` |
| SRC-031 | Detection request | A `GET` without `Range`, default headers (NET-004). Redirects not followed by the HTTP client. | source/http/HttpAudioSourceManager.java:50-55,120-123 | replay: request recorded by the fake site |
| SRC-032 | Redirect | 301, 302, 303, 307: the resolved address becomes a **new reference, submitted to all sources from the first one** (SRC-005). Change of host, of port, `http` to `https` or the reverse: accepted. A URL shortener pointing to YouTube is therefore played by the YouTube source. The title received from a playlist is **lost**. | source/http/HttpAudioSourceManager.java:123-126 | replay: PLS with a title, URL redirected to `https` |
| SRC-033 | Number of redirects | Four at most, playlists included (a PLS entry counts as one hop). The fifth: `empty`, without error. | player/DefaultAudioPlayerManager.java:43,419-433 | replay: M3U, then four redirects |
| SRC-034 | Unrecognized redirect | 300, 304, 308, or 30x without `Location`: `COMMON` "That URL is not playable.", cause "Status code 308". | source/http/HttpAudioSourceManager.java:129-131 | replay: 308, then 302 without `Location` |
| SRC-035 | 404 | `null`, hence `empty`. **It is the only failure status that does not give an error** (410 gives one). | source/http/HttpAudioSourceManager.java:127-128 | replay: 404 and 410 |
| SRC-036 | Other statuses | Outside 200, 203, 206: `COMMON` "That URL is not playable.", cause `java.lang.IllegalStateException: Status code N`. A single attempt, even for 503. | source/http/HttpAudioSourceManager.java:129-131 | replay: 401, 403, 429, 500, 503 |
| SRC-037 | Network | `SUSPICIOUS` "Connecting to the URL failed.". Cause: `java.net.UnknownHostException` (DNS), `org.apache.http.conn.HttpHostConnectException` (rejection), `org.apache.http.conn.ConnectTimeoutException` (connection too long), `java.net.SocketTimeoutException: Read timed out` (no response within 3 s), `javax.net.ssl.…` (TLS). The text after the class name comes from the JDK or from Apache: NOT CHECKED. | source/http/HttpAudioSourceManager.java:111-115 ; tools/http/ExtendedConnectionOperator.java:148-163 | replay: unknown host, closed port, silent server, bad certificate |
| SRC-038 | Malformed URL | `COMMON` "Not a valid URL.", cause `java.net.URISyntaxException`. Rejected if not encoded (JDK rules, NOT CHECKED here): space, `"`, `<`, `>`, `\`, `^`, `{`, `}`, `\|`, backtick, lone `%`, `[` and `]` in the path. Accented letters pass. The `url` crate accepts and encodes almost all of this: choose, and write it down. | source/http/HttpAudioSourceManager.java:121,135-137 | rest-diff: one case per character |
| SRC-039 | Unknown format | `COMMON` "Unknown file format.", null cause. Common case: HTML page with 200. | source/ProbingAudioSourceManager.java:34-35 | replay: HTML page |
| SRC-040 | Format recognized but rejected | `COMMON`, message = the probe's reason: "The playlist file contains no links.", "No supported audio tracks present in the file.", "No supported audio format in the MP4 file.", "MP4 file uses an unsupported format."… (list in inventory 20). | source/ProbingAudioSourceManager.java:36-37 | replay: video-only MP4, empty PLS |
| SRC-041 | Unreadable body | Dropped connection or timeout while reading the first bytes: `SUSPICIOUS` "Could not read the file for detecting file type.". | container/MediaContainerDetection.java:64-66 | replay: 200 then 4 s of silence |
| SRC-042 | Format hint | Raw `Content-Type`, never the URL extension (CNT-003). A wrong type blocks nothing, it changes the order of attempts. | source/http/HttpAudioSourceManager.java:133 | replay: MP3 served as `text/html` |
| SRC-043 | Live stream or file | No HTTP-specific rule: the format decides. MP3 without `Content-Length` or Xing table: `isStream` true, unknown duration. ADTS, MPEG-TS, HLS: always live. WAV, Matroska: never. OGG, MP4, FLAC: live if the duration is unknown. | container/mp3/Mp3ContainerProbe.java ; `20-media-and-player.md` CNT-018 | replay: same MP3 with and without `Content-Length` |
| SRC-044 | Title and author | From weakest to strongest: defaults, title from a list, icy headers (NET-049), file tags. WAV and Matroska are exceptions (CNT-015). | track/info/AudioTrackInfoBuilder.java:148-163 | replay: radio with icy headers, then tagged MP3 |
| SRC-045 | `identifier`, `uri` | Both = the URL **after** redirects. `artworkUrl`: always null. `isrc`: tag, see CNT-019. | track/AudioReference.java:60-72 | replay: two redirects, read `uri` |
| SRC-046 | Reference with a known container | Track created **without any request**: title of the reference or "Unknown title", "Unknown artist", unknown duration, `isStream` true, `identifier` not rewritten. Comes from a local M3U. | source/http/HttpAudioSourceManager.java:70-71 | replay: local M3U containing an HLS list |
| SRC-047 | Playback | **New connection** to `identifier`: the load connection is not reused. A single-use or expired address fails here. | source/http/HttpAudioTrack.java:49-57 | replay: token valid once |
| SRC-048 | Redirect at playback | **Not followed**: "Not success status code: 302", hence `FAULT` "Something broke when playing the track.". Real case: radio that balances load by redirecting on each connection. | tools/io/PersistentHttpStream.java:83-91 ; source/http/HttpAudioSourceManager.java:50-55 | replay: 200 on load, 302 at playback |
| SRC-049 | Resume of a live stream | Silence of more than 3 s or dropped connection: immediate reconnection with `Range` at the position reached (NET-043). A radio ignores it and resumes live. Normal end of the stream: the track ends, without reconnection. | tools/io/PersistentHttpStream.java:147-190 | replay: radio cut abruptly, then cleanly |

### Usual errors, as seen by `loadtracks`

| Situation | `loadType` | Source text (in `causeStackTrace`) |
|---|---|---|
| 404 | `empty` | none |
| 403, 410, 429, 5xx | `error` | "That URL is not playable.", then "Status code N" |
| DNS, rejection, timeout, TLS | `error` | "Connecting to the URL failed.", then the Java class |
| forbidden character in the URL | `error` | "Not a valid URL." |
| HTML page, image | `error` | "Unknown file format." |
| list with no link | `error` | "The playlist file contains no links." |
| five redirects | `empty` | none |

---

## 5. Playlists and HLS

An M3U, PLS or text list **never** gives a Lavalink `playlist`: only one entry is kept, and it goes back as a reference into all sources.

| ID | Function | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| SRC-060 | Reading an M3U line | Line trimmed. Empty: ignored. Without `#` at the start: data. Otherwise directive: name = text between `#` and the first `:`, arguments extracted by the expression below (names in uppercase letters and hyphens, values quoted or not). | container/playlists/ExtendedM3uParser.java:16-51 | unit: table of lines |
| SRC-061 | Recognizing an M3U | The file starts with `#EXTM3U` or `#EXTINF` (case sensitive, with no BOM or whitespace before). Neither the extension nor the MIME type counts. | container/playlists/M3uPlaylistContainerProbe.java:37-38,58-61 | replay: M3U with BOM |
| SRC-062 | M3U taken for HLS | If an `EXT-X-STREAM-INF` **or `EXTINF`** directive is followed, even further down, by a data line, the file is classified as HLS. **An ordinary radio M3U (`#EXTINF:-1,Title` then an MP3 URL) is therefore classified as HLS**: it loads, then the track ends right away with no sound and no error (observed). | container/playlists/M3uPlaylistContainerProbe.java:64-78 ; source/stream/M3uStreamSegmentUrlProvider.java:157-179 | ws-diff: radio M3U, wait for `TrackEndEvent` |
| SRC-063 | HLS through `http` | Single track: `identifier` = `uri` = URL of the **list**, `isStream` true, unknown duration, default or icy title and author, container `m3u\|hls-outer`. Also applies to a list of finite duration: the duration is never computed. | container/playlists/M3uPlaylistContainerProbe.java:69-73 | replay: HLS with and without `#EXT-X-ENDLIST` |
| SRC-064 | M3U with `EXTINF` through `local` | Reference to the first entry, **as written**, with the container `m3u\|hls-inner`. `http(s)://` entry: track created without a request (SRC-046), read as a segment list. Relative entry: looked up in the **server's working directory**, not next to the list; missing: `empty`. | container/playlists/M3uPlaylistContainerProbe.java:74-77 ; source/local/LocalAudioSourceManager.java:37-45 | rest-diff: local M3U, relative entry |
| SRC-065 | Simple M3U | Without a "directive then data" pair: first line that starts with `http://`, `https://` or `icy://`, trimmed, null title. The other entries are ignored. A title is only taken from a malformed `#EXTINF`, without `:`. | container/playlists/M3uPlaylistContainerProbe.java:88-109 | replay: `#EXTM3U` then two URLs |
| SRC-066 | M3U with no link | `COMMON` "The playlist file contains no links.". | container/playlists/M3uPlaylistContainerProbe.java:85 | replay: `#EXTM3U` alone |
| SRC-067 | PLS | Starts with `[`, any character, `laylist]`. `FileN=` lines (`http`, `https`, `icy` links only) and `TitleN=`, exact case. A repeated number: the last line wins. | container/playlists/PlsPlaylistContainerProbe.java:32-73 | replay: `[Playlist]`, `file1=` in lowercase |
| SRC-068 | PLS: chosen entry | **The first in the order of a Java `HashMap`, not `File1`.** Numbers 1 to n: `File1` for n from 1 to 10, `File11` from 11, `File22` from 25, `File44` from 49, `File88` from 97, `File110` from 193 (`File11` observed for eleven entries, the rest simulated). General rule below the table. Associated title, otherwise "Unknown title". | container/playlists/PlsPlaylistContainerProbe.java:58-78 | replay: PLS of 3, 11, 25 and 49 entries |
| SRC-069 | PLS with no link | `COMMON` "The playlist file contains no links.". A relative entry does not count. | container/playlists/PlsPlaylistContainerProbe.java:80 | replay: PLS with relative paths |
| SRC-070 | Plain text | The file starts (first character) with `http://`, `https://` or `icy://`. First whole line that matches `^(?:https?\|icy)://.*`, null title. | container/playlists/PlainPlaylistContainerProbe.java:30-62 | replay: text file of two URLs |
| SRC-071 | Next step | The entry is replayed on **all** sources: it can lead to YouTube, SoundCloud, or another list. Each list counts toward the limit of five rounds. | player/DefaultAudioPlayerManager.java:419-433 | replay: M3U to PLS to MP3 |
| SRC-072 | HLS: HTTP client | Client specific to the probe: connection, waiting and reading 5000 ms (**fixed**, the configuration `timeouts` do not apply to playback), no redirect followed, `httpConfig` ignored. | container/playlists/M3uPlaylistContainerProbe.java:40-45 ; source/stream/M3uStreamSegmentUrlProvider.java:31,113 | replay: segment served after 4 s, then 302 |
| SRC-073 | HLS: variant choice | The list is read again at startup. No `#EXT-X-STREAM-INF` line: it is itself the segment list. Otherwise, **first variant listed**, whatever its bitrate, kept for the whole playback. | container/playlists/HlsStreamSegmentUrlProvider.java:33-61 | replay: three variants, record the one requested |
| SRC-074 | HLS: relative variant address | **Not a URL resolution**: base = list URL cut at the last `/` (a trailing `/` is removed first, a `/` in the query counts too), then `/`, then the text. So `/abs/v.m3u8` gives `{base}/abs/v.m3u8`, not the site root. | source/stream/M3uStreamSegmentUrlProvider.java:40-50,143-155 | replay: variants `v.m3u8`, `../v.m3u8`, `/abs/v.m3u8` |
| SRC-075 | HLS: segment address | Real `java.net.URI` resolution relative to the segment list (NET-022). | source/stream/M3uStreamSegmentUrlProvider.java:52-54,98 | replay: relative, absolute, `?x=y` segments |
| SRC-076 | HLS: next segment | List read again at **each** segment. The oldest segment placed after the last one played is taken (compared by its text). Last one played missing from the list, or first pass: start from the **first** of the list, not from the live edge. | source/stream/M3uStreamSegmentUrlProvider.java:72-104,214-227 | replay: sliding window of three segments |
| SRC-077 | HLS: waiting | Nothing new: the list is read again every 200 ms, for the duration of the first segment listed, then end of the track. `#EXT-X-ENDLIST` is ignored: so a finite list also waits before stopping. Duration missing, zero or negative: immediate end. | source/stream/M3uStreamSegmentUrlProvider.java:79-95,229-239 | replay: frozen list, count the requests |
| SRC-078 | HLS: segment duration | After `#EXTINF:`, text before the first comma, in decimal seconds, truncated to the ms. Without a comma or unreadable: unknown. | source/stream/M3uStreamSegmentUrlProvider.java:181-212 | unit: `9.009,`, `10`, `abc,` |
| SRC-079 | HLS: errors | List: `SUSPICIOUS` "Failed to get next part of the stream.", cause "Unexpected response code N from HLS stream list" or "… from stream segments list". Segment: "Invalid status code from segment data URL: N". No variant: "No streams listed in HLS stream list.". No new attempt. **Rust difference, work package 24.** During playback, the lists and the current segment are retried after a network failure, a 429 or a 5xx (NET-043). An exhausted list or an invalid format does not trigger a retry. | source/stream/M3uStreamSegmentUrlProvider.java:99-133 ; container/playlists/HlsStreamSegmentUrlProvider.java:44-54 | ws-diff: 403 on the variant, the list, a segment |
| SRC-080 | HLS: accepted audio | AAC (ADTS) in MPEG-TS only. Fragmented MP4 segments, MP3, bare AAC: end without sound. `EXT-X-KEY`, `EXT-X-BYTERANGE`, `EXT-X-MAP`, `EXT-X-DISCONTINUITY`, `EXT-X-MEDIA`: ignored. | source/stream/MpegTsM3uStreamAudioTrack.java:22-27 ; container/mpegts/MpegTsElementaryInputStream.java:314-330 | ws-diff: encrypted HLS, HLS in fMP4 |
| SRC-083 | HLS: proxy | Playlist, variant and segments are requested **without going through `httpConfig`**: the server address is exposed even with a proxy. | container/playlists/M3uPlaylistContainerProbe.java:40-45 | replay: fake proxy, HLS |

M3U argument expression (SRC-060), applied as a repeated search on the text after the first `:`:

```
([A-Z-]+)=(?:"([^"]*)"|([^,]*))(?:,|\z)
```

PLS expressions (SRC-067):

```
\s*File([0-9]+)=((?:https?|icy)://.*)\s*
\s*Title([0-9]+)=(.*)\s*
```

PLS selection rule (SRC-068), for a key = the number as written (`"1"`, `"01"`):

```
h      = Java hash of the key: h = 31*h + character code, on 32 bits, starting from 0
i      = (h ^ (h >>> 16)) & (c - 1)
c      = 16, doubled each time the number of distinct keys exceeds 0.75 * c
choice = the key with the smallest i; on a tie, the first one inserted
```

---

## 6. `local` source

Disabled by default. It comes before `http` and uses the same format detection.

| ID | Function | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| SRC-090 | Recognition | The identifier is a path: it must exist, be a regular file and be readable (symbolic links followed). Otherwise `null`. Relative path: from the server's working directory. No `file://`, no `~`, no directory, no named pipe. | source/local/LocalAudioSourceManager.java:37-45 | rest-diff: absolute, relative, directory, `file://` |
| SRC-091 | Format hint | Extension = text after the last dot of the name, case-insensitive. | source/local/LocalAudioSourceManager.java:54-58 | rest-diff: `x.MP3`, `x` without extension |
| SRC-092 | Metadata | `identifier` = `uri` = path **as requested**, not normalized. Title and author from the tags, otherwise "Unknown title" (never the file name) and "Unknown artist". Length always known, so seekable. | source/local/LocalAudioSourceManager.java:47-62 ; source/local/LocalSeekableInputStream.java:31-41 | rest-diff: `./a/../b.mp3` without tags |
| SRC-093 | Errors | Same texts as `http` for the format (SRC-039 to SRC-041). "Failed to open file for reading." exists, but is practically unreachable: a file that became unreadable gives an error with no written message, cause `java.io.FileNotFoundException`. | source/local/LocalAudioSourceManager.java:59-61 ; source/local/LocalSeekableInputStream.java:38-40 | rest-diff: PNG, empty file |
| SRC-094 | Playlists | A local M3U, PLS or text file returns a reference, so an HTTP request is possible (SRC-064, SRC-065, NET-106). | container/playlists/M3uPlaylistContainerProbe.java:74-104 | replay: local PLS pointing to the fake site |
| SRC-095 | Playback | The path is reopened. File gone: `FAULT` "Something broke when playing the track.". | source/local/LocalAudioTrack.java:43-48 | ws-diff: file deleted between the two |
| SRC-096 | Scope | **No directory restriction**: any file readable by the server, including through a forged encoded track (NET-112). Intended difference: a configurable root directory, `lavalink.server.localRoot`. Default `/`, like the reference, with a warning at startup. | source/local/LocalAudioTrack.java:26-34 | rest-diff: path outside the allowed directory, to reject |

---

## 7. SoundCloud, upstream version

Source active in prod, with our overrides (section 8). Everything goes through the private API `https://api-v2.soundcloud.com`, with a `client_id` taken from the site. The code suggests that everything still works, except `soundcloud.app.goo.gl` links (NOT CHECKED).

```
MOBILE    ^(?:http://|https://|)soundcloud\.app\.goo\.gl/([a-zA-Z0-9-_]+)/?(?:\?.*|)$
SHORT     ^https://on.soundcloud\.com/[a-zA-Z0-9-_]+/?(?:\?.*|)$
TRACK     ^(?:http://|https://|)(?:www\.|)(?:m\.|)soundcloud\.com/([a-zA-Z0-9-_]+)/([a-zA-Z0-9-_]+)/?(?:\?.*|)$
UNLISTED  ^(?:http://|https://|)(?:www\.|)(?:m\.|)soundcloud\.com/([a-zA-Z0-9-_]+)/([a-zA-Z0-9-_]+)/s-([a-zA-Z0-9-_]+)(?:\?.*|)$
PLAYLIST  ^(?:http://|https://|)(?:www\.|)(?:m\.|)soundcloud\.com/([a-zA-Z0-9-_:]+)/sets/([a-zA-Z0-9-_:]+)/?([a-zA-Z0-9-_:]+)?(?:\?.*|)$
LIKED     ^(?:http://|https://|)(?:www\.|)(?:m\.|)soundcloud\.com/([a-zA-Z0-9-_]+)/likes/?(?:\?.*|)$
SEARCH    scsearch\[([0-9]{1,9}),([0-9]{1,9})\]:\s*(.*)\s*
```

In Java, `[a-zA-Z0-9-_]` contains letters, digits, `-` and `_`. In `SHORT`, the dot after `on` is not escaped (NET-107).

### 7.1 Recognition and network

| ID | Function | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| SRC-100 | Internal order | 1. mobile link, replaced by its target; 2. short link, replaced by its target; 3. track (`TRACK` unless the second part is `likes`, then `UNLISTED`); 4. `PLAYLIST`; 5. `LIKED`; 6. search, if allowed. Nothing: `null`. | source/soundcloud/SoundCloudAudioSourceManager.java:143-169,212-238 | replay: one URL of each form |
| SRC-101 | Forms without scheme | `soundcloud.com/a/b` is accepted without `https://`, with `www.` and `m.`. A leading `https://m.` is rewritten to `https://`; `http://m.` and `m.` are not. | source/soundcloud/SoundCloudHelper.java:24-30 | replay: `url` parameter received by `/resolve` |
| SRC-102 | Profile page | `soundcloud.com/a` alone: not recognized, goes to the `http` source (hence "Unknown file format."). `soundcloud.com/a/sets`: taken for a track. | source/soundcloud/SoundCloudAudioSourceManager.java:47-51 | replay: profile, `/a/sets` |
| SRC-103 | Mobile link | `GET` of the link, redirects followed; the **first** redirect address becomes the identifier. No redirect: `SUSPICIOUS` "Unable to process soundcloud mobile link", cause "Expected soundcloud to redirect soundcloud.app.goo.gl link to a valid track/playlist link, but it did not redirect at all". Final status rejected: "Invalid status code for mobile redirect response: N". Link without scheme: `NullPointerException`. | source/soundcloud/SoundCloudHelper.java:43-57 | replay: link with two redirects |
| SRC-104 | Short link | `HEAD` without following, **with no timeout of its own** (fresh settings: NET-001 does not apply, the system limit remains; inferred); last `Location` header. Missing: `SUSPICIOUS` "Unable to resolve Soundcloud short URL", cause "Unable to locate canonical URL". Status not checked. | source/soundcloud/SoundCloudHelper.java:59-72 | replay: `HEAD` with and without `Location` |
| SRC-105 | Unrecognized target | If the target of a mobile or short link matches nothing, the following sources receive the **original** identifier, not the target. | source/soundcloud/SoundCloudAudioSourceManager.java:143-168 | replay: short link to a profile |
| SRC-106 | User-Agent | On every request, audio segments included: `Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/76.0.3809.100 Safari/537.36`. | source/soundcloud/SoundCloudHttpContextFilter.java:36-37 | replay: headers received |
| SRC-107 | `client_id` parameter | Added or replaced in the URL of every request, mobile and short links included, unless the host contains `sndcdn.com` or during the lookup of the `client_id` itself. The query is entirely rewritten by `URIBuilder`: parameter order kept, `client_id` last, space encoded `+` (Apache rules, NOT CHECKED). | source/soundcloud/SoundCloudHttpContextFilter.java:41-61 | replay: exact URLs received |
| SRC-108 | Finding the `client_id` | `GET https://soundcloud.com`; scripts found by the first expression below; the last of the **first nine** is kept; `GET` of that script; `client_id` by the second one. | source/soundcloud/SoundCloudClientIdTracker.java:75-126 | replay: page with 3 then 12 scripts |
| SRC-109 | `client_id` failure | Never shown to the client: error log "SoundCloud client ID update failed.", and requests go out without a value. **Only one attempt per hour, even after a failure**: an outage on first use deprives of SoundCloud for an hour. Causes in the log: "Invalid status code for main page response: N", "Could not find application script from main page.", "Invalid status code for application script response: N", "Could not find client ID from application script.". | source/soundcloud/SoundCloudClientIdTracker.java:41-69 | replay: page returning 500, then fixed |
| SRC-110 | Renewal | First `client_id`: on the first request. After that only on a 401: new lookup (if the last one is more than an hour old), then **one** resend of the request, even if the `client_id` has not changed. A second 401 is returned to the caller. 403 and 429: nothing. | source/soundcloud/SoundCloudHttpContextFilter.java:65-74 | replay: 401 then 200, 401 twice |

```
https://[A-Za-z0-9-.]+/assets/[a-f0-9-]+\.js
[^_]client_id:"([a-zA-Z0-9-_]+)"
```

### 7.2 Track, playlist, "likes", search

| ID | Function | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| SRC-111 | Track: request | `GET https://api-v2.soundcloud.com/resolve?url={given URL}`. Status other than 200, 203, 206, 404: `SUSPICIOUS` "Loading track from SoundCloud failed.", cause "Invalid status code for video page response: N". | source/soundcloud/DefaultSoundCloudDataLoader.java:19-41 ; source/soundcloud/SoundCloudAudioSourceManager.java:246-263 | replay: 200, 403, 500 |
| SRC-112 | Missing track | 404, or response whose `kind` is not `track`: `COMMON` "This track is not available". So it is an **error**, not `empty`. | source/soundcloud/SoundCloudAudioSourceManager.java:251-253 ; source/soundcloud/DefaultSoundCloudDataReader.java:95-101 | replay: 404, then `kind: user` |
| SRC-113 | Track: fields | `title` and `user.username` (empty string if missing), `length` = `full_duration` in ms, `isStream` false, `uri` = `permalink_url`, `isrc` = `publisher_metadata.isrc`, `identifier` = format prefix + transcoding URL. `full_duration` missing or above 2147483647: exception. | source/soundcloud/DefaultSoundCloudDataReader.java:31-42 | replay: complete track, track without `user` |
| SRC-114 | Track: artwork | `artwork_url`, otherwise `user.avatar_url`, with `large.jpg` replaced by `original.jpg`. Both missing: `NullPointerException`, the track fails. | tools/ThumbnailTools.java:31-40 | replay: without artwork, then without avatar |
| SRC-115 | Formats read | `media.transcodings[]`: `url`, `format.protocol`, `format.mime_type`. An incomplete entry is ignored (warn log). | source/soundcloud/DefaultSoundCloudDataReader.java:45-73 | replay: transcoding without `url` |
| SRC-116 | Format selection | In order, the first one found: `hls` + `audio/ogg` (`O:`), `hls` + `audio/mpeg` (`U:`), `progressive` + `audio/mpeg` (`M:`). **Strict equality of the MIME type**: `audio/ogg; codecs="opus"` is never chosen upstream. The `quality` field and `track_authorization` are ignored. Changed in ours: YK-SC-01, YK-SC-02. | source/soundcloud/DefaultSoundCloudFormatHandler.java:9-19,62-80 | replay: five mixed transcodings |
| SRC-117 | No format | `RuntimeException` "Did not detect any supported formats". Changed in ours: YK-SC-03. | source/soundcloud/DefaultSoundCloudFormatHandler.java:18 | replay: empty `transcodings` |
| SRC-118 | Previews | `soundcloudFilterOutPreviewTracks: true`: a track whose `monetization_model` is `SUB_HIGH_TIER` is discarded (single track: `NO_TRACK`, hence `empty`; search and "likes": skipped). **`/sets/` playlists are not filtered.** Default `false`. | source/soundcloud/SoundCloudAudioSourceManager.java:255-257,318,396,409-411 | replay: same track through all four paths |
| SRC-119 | Playlist: requests | `/resolve` as for a track, then the identifiers of `tracks[]` requested again **in batches of 50**: `GET https://api-v2.soundcloud.com/tracks?ids=1%2C2%2C…`. No count limit. A rejected batch makes the playlist fail. | source/soundcloud/DefaultSoundCloudPlaylistLoader.java:63-108,140-153 | replay: playlist of 120 tracks |
| SRC-120 | Playlist: result | `playlist`, name = `title` (empty if missing), `selectedTrack` -1. Original order restored, unknown tracks at the end. `policy` = `BLOCK`: removed. Track in error: removed, error log `In soundcloud playlist {}, failed to load track`. May return an empty playlist. | source/soundcloud/DefaultSoundCloudPlaylistLoader.java:110-165 | replay: unordered response, one blocked, one without format |
| SRC-121 | Playlist: errors | `SUSPICIOUS` "Loading playlist from SoundCloud failed.", cause "Invalid status code for video page response: N" or "Invalid status code for track list response: N". 404: `NullPointerException`. `kind` is not checked: a track opened by a `/sets/` URL gives an empty playlist. | source/soundcloud/DefaultSoundCloudPlaylistLoader.java:68-81,103 | replay: 404 and 500 |
| SRC-122 | "Likes": requests | `GET` of the requested page; first occurrence of the expression below (identifier, name); then `GET https://api-v2.soundcloud.com/users/{id}/likes?limit=200&offset=0`. **200 at most, no next page.** | source/soundcloud/SoundCloudAudioSourceManager.java:274-309 | replay: HTML page and JSON response |
| SRC-123 | "Likes": result | `playlist` "Liked by {name}", from non-null `collection[].track` (liked playlists are ignored), not blocked, not filtered. Empty, page 404 or expression missing: `NO_TRACK`. Errors: `SUSPICIOUS` "Loading liked tracks from SoundCloud failed.", cause "Invalid status code for track list response: N" (page) or "Invalid status code for liked tracks response: N" (API). | source/soundcloud/SoundCloudAudioSourceManager.java:274-329 | replay: mixed `collection` |
| SRC-124 | Search: forms | `scsearch:text`: trimmed text, offset 0, 10 results. `scsearch[offset,count]:text`: count capped at 200 at most, trailing whitespace **kept**. Any other form starting with `scsearch`: `null`. | source/soundcloud/SoundCloudAudioSourceManager.java:341-358 | replay: `scsearch[5,500]:x ` |
| SRC-125 | Search: request | `GET https://api-v2.soundcloud.com/search/tracks?q={text}&offset={d}&limit={n}`. **The status is not checked**: a 4xx or 5xx response in JSON without `collection` gives `empty`, with no error. Non-JSON response: `SUSPICIOUS` "Loading search results from SoundCloud failed.". | source/soundcloud/SoundCloudAudioSourceManager.java:357-389 | replay: 429 in JSON, then in HTML |
| SRC-126 | Search: result | `search`, API order, internal name "Search results for: {text}" (invisible). `policy` not checked. A track with no supported format makes **the whole search fail** (partly changed in ours: YK-SC-04). Empty: `NO_TRACK`. | source/soundcloud/SoundCloudAudioSourceManager.java:391-407 | replay: ten results, one blocked |

```
"urn":"soundcloud:users:([0-9]+)","username":"([^"]+)"
```

### 7.3 Playback

| ID | Function | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| SRC-130 | Stream address | `GET` of the transcoding URL (after the prefix), with `client_id`; `url` field of the JSON response. Status rejected: "Invalid status code for soundcloud stream: N". Redone on every playback: the encoded track never contains an address that expires. | source/soundcloud/SoundCloudHelper.java:32-41 | replay: track played twice |
| SRC-131 | `O:` and `U:` | The address is an HLS playlist; all its segments are played in order, URLs used **as they are** (a relative URL fails). `O:`: Opus in OGG; `U:`: MP3. End of the playlist = end of the track. | source/soundcloud/SoundCloudM3uAudioTrack.java:38-60,122-130,168-176 | voice-diff: HLS with three segments |
| SRC-132 | `M:` | The address is an MP3, read through the persistent stream (section 3.3), with resume and `Range`. | source/soundcloud/SoundCloudAudioTrack.java:56-62,72-86 | voice-diff: MP3 cut off in the middle |
| SRC-133 | Renewed addresses | Before a segment, if more than 10 min have passed since the last playlist: new request for the address and the playlist. Different number or durations of segments, or error: the old playlist is kept (error log) and the next attempt waits another 10 min. | source/soundcloud/SoundCloudM3uAudioTrack.java:26,132-166 | replay: clock moved forward, segments with a dated address |
| SRC-134 | Seeking | The segment is found by adding up the `EXTINF` durations, then decoding resumes at the start of the segment and discards up to the position. Unknown duration or position past the end: the track ends. | source/soundcloud/SoundCloudM3uAudioTrack.java:83-120 | voice-diff: seek to the middle, then past the end |
| SRC-135 | Error on a segment | No retry, 403 included: "Invalid status code from {URL} URL: N". Playlist rejected: "Unexpected response code N from stream segments list". `O:` without an OGG track: "No OGG track detected in the stream.". **Rust difference, work package 24.** A single refresh on 403, 404 or 410. The number of chunks and their durations must match. Resume at the same index and the same byte. After a redirect, the cause names the requested chunk, without its query or fragment. The AAC initialization map follows the same rule. Client renewal on 401 remains that of SRC-110. Other 4xx are final except 429. See NET-043. | tools/http/HttpStreamTools.java:21-28 ; container/playlists/HlsStreamSegmentParser.java:13-15 ; source/soundcloud/SoundCloudOpusSegmentDecoder.java:23-32 | ws-diff: second segment returning 403 |
| SRC-136 | Old tracks | Identifier without a known prefix (old tracks encoded with a number): the track is reloaded once by its `uri`, without the preview filter, then played. Still no known prefix: silent end. | source/soundcloud/SoundCloudAudioTrack.java:64-69 | ws-diff: v1 track with identifier `12345` |

---

## 8. Our SoundCloud overrides

The modified image contains lavaplayer 2.2.7 with these classes replaced when the image is built (`OVR:Dockerfile:17-27`). According to the Dockerfile, four come from `lavalink-devs/lavaplayer#202` (commit `43da496d`) and the fifth (`SoundCloudAudioSourceManager`) is a local modification. Only the differences from upstream are listed: everything section 7 describes and that is not repeated here is unchanged. **This is the behavior to reproduce**, not that of section 7. Evidence: `replay` against the modified image, and against bare Lavalink to see the difference.

| ID | Function | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| YK-SC-01 | AAC format in HLS | Fourth choice, after the three of SRC-116: `hls` + `audio/mp4`, prefix `A:`. Why (inferred): SoundCloud serves more and more tracks in AAC only. | OVR:DefaultSoundCloudFormatHandler.java:76-80 | replay: track with `audio/mp4; codecs="mp4a.40.2"` only |
| YK-SC-02 | MIME type with parameters | The type matches if it is equal, **or if it starts with the type followed by `;`**. Intended side effect: `audio/ogg; codecs="opus"` is now chosen first (`O:`), where upstream takes `audio/mpeg` (`U:`). `identifier` and `encoded` therefore differ from bare Lavalink. | OVR:DefaultSoundCloudFormatHandler.java:92-97 | replay: `audio/ogg; codecs="opus"` and `audio/mpeg` together |
| YK-SC-03 | DRM-protected track | No suitable format, non-empty list, and **all** protocols contain `encrypted` (`ctr-encrypted-hls`, `cbc-encrypted-hls`): `COMMON` "This track is DRM-protected by SoundCloud and cannot be played.", null cause. Empty or mixed list: upstream text (SRC-117). Why: clear message instead of an internal error. | OVR:DefaultSoundCloudFormatHandler.java:22-26,62-64 | replay: all encrypted, mixed, empty |
| YK-SC-04 | DRM in searches and "likes" | A track that raises a `COMMON` error (in practice, DRM) is skipped. Any other error makes the whole thing fail, as upstream, including "Did not detect any supported formats". All skipped: `NO_TRACK`. Why: a single protected track broke the search. | OVR:SoundCloudAudioSourceManager.java:270-279,330,408 | replay: search for `PlaybackSmoke`, plus one track without format |
| YK-SC-05 | DRM elsewhere | Single track: the YK-SC-03 error propagates (`error`). `/sets/` playlist: unchanged, any track in error is already skipped (SRC-120). | OVR:SoundCloudAudioSourceManager.java:265-268 ; source/soundcloud/DefaultSoundCloudPlaylistLoader.java:119-128 | replay: same track as direct URL and in a playlist |
| YK-SC-06 | Hosts without `client_id` | No `client_id` if the host contains `sndcdn.com` **or ends with `media-streaming.soundcloud.cloud`**. Why: these addresses are signed, one extra parameter invalidates the signature. | OVR:SoundCloudHttpContextFilter.java:44-47,76-79 | replay: URLs received by both hosts |
| YK-SC-07 | Initialization segment | First `#EXT-X-MAP` of the playlist: its `URI` is requested **before** the segments, each time the stream is opened: at the start and after **each** seek. Why: a fragmented MP4 segment is unreadable without it. `BYTERANGE` ignored, relative `URI` not resolved (failure). Applies to all HLS formats, not only `A:`. | OVR:SoundCloudM3uAudioTrack.java:52-68,107-111,152-156 | replay: request order, start then seek |
| YK-SC-08 | Renewal after 10 min | As SRC-133, and the address of the initialization segment is replaced along with the segments. If the new playlist is rejected, the old address is kept. | OVR:SoundCloudM3uAudioTrack.java:167-192 | replay: clock moved forward, then seek |
| YK-SC-09 | AAC decoding | Fragmented MP4: first `soun` track with codec `mp4a`, AAC decoded then re-encoded to Opus. Each playback or seek re-reads the header. | OVR:SoundCloudAacSegmentDecoder.java:37-67,74-82 | pcm-diff: sine in fMP4, three segments |
| YK-SC-10 | Seek in AAC | The stream resumes at the start of the segment; the sound is discarded up to the requested position. | OVR:SoundCloudAacSegmentDecoder.java:59-62 | pcm-diff: seek to 1.5 segments |
| YK-SC-11 | AAC errors | `SUSPICIOUS` "No AAC audio track found in SoundCloud stream."; `SUSPICIOUS` "Unknown MP4 format in SoundCloud stream.". | OVR:SoundCloudAacSegmentDecoder.java:55-57,81 | ws-diff: init without an audio track |
| YK-SC-12 | `A:` tracks on a bare Lavalink | Prefix unknown to upstream: the track is reloaded by its `uri` (SRC-136). A track encoded by us therefore stays playable elsewhere, if another format exists. In the other direction, no difference. | OVR:DefaultSoundCloudFormatHandler.java:41-51 ; source/soundcloud/SoundCloudAudioTrack.java:64-69 | ws-diff: `A:` track sent to both |
| YK-SC-13 | Check done at build time | `PlaybackSmoke`: native DAVE at version 1 at least; search of two tracks (`ctr-encrypted-hls`, then `hls`, both `audio/mpeg`) of which only "free" remains; local WAV 48 kHz mono, 440 Hz, which gives 10 non-empty Opus frames. To redo as is for our server. | OVR:PlaybackSmoke.java:18-80 | unit: same three checks |
| YK-SC-14 | Check done on the API | `check-api.mjs`: 401 without password; `/v4/info` contains the `http`, `soundcloud`, `youtube` sources and the `youtube-plugin` plugin; then a real session with Shoukaku. Our server must pass this script without modifying it. | OVR:check-api.mjs:20-33 | rest-diff: run `check-api.mjs` on both |

---

## 9. Bandcamp

The site is read page by page (no API). Nothing in the code says the source no longer works: NOT CHECKED. No option to turn off its search.

```
^(https?://(?:[^.]+\.|)bandcamp\.com)/(track|album)/([a-zA-Z0-9-_]+)/?(?:\?.*|)$
```

| ID | Function | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| SRC-140 | Accepted forms | `bcsearch:text` (text **not trimmed**) and the expression above. Scheme required. Custom domains, artist page, `/merch`: not recognized. `[^.]+` accepts any text without a dot, including another host: NET-108. | source/bandcamp/BandcampAudioSourceManager.java:43-45,70-89,150-158 | replay: track, album, artist page |
| SRC-141 | Requested page | `GET` of the given URL, query included, redirects followed. 404: `empty`. Other failure: `FAULT` "Loading information for a Bandcamp resource failed.", cause "Invalid status code for track page: N". Same `FAULT` wrapper for any error with no written message. | source/bandcamp/BandcampAudioSourceManager.java:224-248 | replay: 404, 429, 500 |
| SRC-142 | Page data | Text between `data-tralbum="` and the next `"`, where **only `&quot;` is replaced**, then read as JSON. Other entities stay: a title "A & B" becomes `A &amp; B`. Missing: `SUSPICIOUS` "Track information not found on the Bandcamp page.". | source/bandcamp/BandcampAudioSourceManager.java:213-222 | replay: title with `&` and apostrophe |
| SRC-143 | Track | `trackinfo[0]`: `title`; `author` = `artist` of the page (empty if missing); `length` = `duration` (decimal seconds) × 1000, truncated; `identifier` = `uri` = base of the URL + `title_link`; `isrc` = `current.isrc`; `isStream` false. `duration` missing: exception. | source/bandcamp/BandcampAudioSourceManager.java:160-168,187-200 | replay: track page |
| SRC-144 | Artwork | `https://f4.bcbits.com/img/a{art_id}_1.png`, `art_id` left-padded with zeros to 10 digits. Without `art_id`: null. | source/bandcamp/BandcampAudioSourceManager.java:47,250-263 | replay: 8-digit `art_id` |
| SRC-145 | Album | `playlist`, name = `current.title`, all entries of `trackinfo` as in SRC-143, `isrc` null, `selectedTrack` -1, no limit. `artist` missing: null author, so encoding fails (SRC-015). | source/bandcamp/BandcampAudioSourceManager.java:170-185 | replay: album with three tracks |
| SRC-146 | Search: request | `GET https://bandcamp.com/search?q={text}&item_type=t`, first page only. **On December 26, 2026, the site answers with a browser verification page** ("Client Challenge"): the search returns `empty`, with the real JAR as with us. We do not bypass it. | source/bandcamp/BandcampAudioSourceManager.java:91-103 | replay: URL received |
| SRC-147 | Search: reading | `.searchresult` elements whose `.itemtype` is `track` (case-insensitive). Title `.heading a`. Address = text of `.itemurl a`, cut at `?`. Artwork `.art img@src` (empty if missing, not null). `identifier` = `uri`. Result `search`, empty: `NO_TRACK`. | source/bandcamp/BandcampAudioSourceManager.java:104-148 | replay: mixed results page |
| SRC-148 | Search: artist | Text of `.subhead` split at each `by`, last piece, then before the first comma, trimmed. **Also splits inside names** (observed): `by Abby` gives `Ab`, `by Abby, released today` gives an empty author, `by Toby Smith` gives `Smith`, `by Baby Blue` gives `Blue`. | source/bandcamp/BandcampAudioSourceManager.java:126-127 | unit: `from X by Y, Z`, `by Abby`, `by Toby Smith` |
| SRC-149 | Search: duration | Unknown duration (`9223372036854775807`) **with `isStream` false** and `isSeekable` true. | source/bandcamp/BandcampAudioSourceManager.java:138-147 | replay: JSON of `bcsearch:` |
| SRC-150 | Playback | `GET` of the `identifier` page, then `trackinfo[0].file["mp3-128"]`, read as MP3 through the persistent stream. No other quality. Field missing (track not streamable): `NullPointerException`, hence "Something broke when playing the track.". Page rejected: "Invalid status code for track page: N". | source/bandcamp/BandcampAudioTrack.java:42-67 | voice-diff: simulated page and MP3 |

---

## 10. Twitch

Live streams only: no past videos, no clips. The client identifier and the device identifier are read from the home page. Actual state NOT CHECKED: the metadata request relies on a query digest registered with Twitch, which can be removed at any time.

```
^https://(?:www\.|go\.|m\.)?twitch.tv/([^/]+)$
```

| ID | Function | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| SRC-160 | Accepted forms | `https` only. No trailing `/`, no subpath. A query (`?x=y`) is taken as the end of the name, hence `empty`. Name lowercased. | source/twitch/TwitchStreamAudioSourceManager.java:46,136-144 | replay: uppercase, trailing `/`, `http://` |
| SRC-161 | Keys | `GET https://www.twitch.tv`, header `Accept: text/html`. Client identifier = text between `clientId="` and `"`. Device identifier = `unique_id=…;` in the `Set-Cookie` header (exact case of the name). | source/twitch/TwitchStreamAudioSourceManager.java:207-235 | replay: simulated home page |
| SRC-162 | When | At server startup, which waits for the response; a failure does not block startup (warn "Failed to fetch Twitch source keys. Key fetching will be retried upon loading a Twitch track. This warning can be ignored unless the issue persists."). **Intended difference in Rust (work package 19)**. No access and no warning at startup. The first channel to load or play triggers the request. Both servers retry on each load as long as the client identifier is missing. **Never renewed afterwards.** Failure on load: `SUSPICIOUS` "Loading Twitch main page failed.", cause "Invalid status code for twitch main page: N". Page read but without identifier: no error here, the next request goes out without a value (inferred). | source/twitch/TwitchStreamAudioSourceManager.java:56-66,89,207-215 | replay: 503 at Java startup, deferred access and same requests afterwards in Rust |
| SRC-163 | Metadata | `POST https://gql.twitch.tv/gql`, headers `Client-ID` and `X-Device-ID`, first body below. The name is inserted **without escaping** (in ours, escaped as JSON: nothing changes for a valid name). `Content-Type`: `text/plain; charset=ISO-8859-1` (observed). | source/twitch/TwitchStreamAudioSourceManager.java:179-205 ; source/twitch/TwitchConstants.java:7 | replay: body received, byte by byte |
| SRC-164 | Offline | `data.user.stream.type` null (unknown channel included): `NO_TRACK`. | source/twitch/TwitchStreamAudioSourceManager.java:91-95 | replay: `stream: null`, `user: null` |
| SRC-165 | Track | `title` = `data.user.lastBroadcast.title`; `author` = channel name in lowercase; unknown duration; `isStream` true; `identifier` = `uri` = address **as given**; `artworkUrl` = `https://static-cdn.jtvnw.net/previews-ttv/live_user_{name}-440x248.jpg`; `isrc` null. Null title: encoding fails (SRC-015). | source/twitch/TwitchStreamAudioSourceManager.java:96-112 | replay: simulated live stream |
| SRC-166 | API errors | Network: `SUSPICIOUS` "Loading Twitch channel information failed.". Status rejected: NET-027. 404: `NullPointerException`. | source/twitch/TwitchStreamAudioSourceManager.java:196-205 | replay: 401, 404, 500 |
| SRC-167 | Playback: token | Same address and same headers, second body. `data.streamPlaybackAccessToken.value` and `.signature`. Network error: `SUSPICIOUS` "Loading Twitch channel access token failed.". | source/twitch/TwitchStreamAudioSourceManager.java:185-194 ; source/twitch/TwitchStreamSegmentUrlProvider.java:55-59 | replay: simulated token |
| SRC-168 | Playback: list of qualities | `GET https://usher.ttvnw.net/api/channel/hls/{name}.m3u8` with, in order: `token`, `sig`, `allow_source=true`, `allow_spectre=true`, `allow_audio_only=true`, `player_backend=html5`, `expgroup=regular`. The token is read back then rewritten as JSON: keep the field order, the signature depends on it. | source/twitch/TwitchStreamSegmentUrlProvider.java:112-126 | replay: URL received |
| SRC-169 | Playback: selection | Variants whose directive has a `VIDEO` attribute; **the last one** is taken (in practice "audio only"). None: "No streams available on channel.". | source/twitch/TwitchStreamSegmentUrlProvider.java:44-47,62-71 | replay: four variants |
| SRC-170 | Playback: expiry | `EXT-X-TWITCH-INFO` with `SERVER-TIME` required, otherwise "Required server time information not available.". New token and new playlist when less than 5 s remain: deadline = now + (`expires` × 1000 − server time) − 5000 ms. | source/twitch/TwitchStreamSegmentUrlProvider.java:50-53,73-76,84-110 | replay: near `expires`, count the tokens |
| SRC-171 | Playback: segments | As SRC-072 and SRC-075 to SRC-080, with both Twitch headers on each segment. Status rejected on the list of qualities: "Unexpected response code N from channel streams list". End of the live stream: the track ends after the wait of SRC-077. | source/twitch/TwitchStreamSegmentUrlProvider.java:79-82 | ws-diff: live stream that stops |

Bodies of the two requests (SRC-163, SRC-167), `%s` = channel name:

```json
{"operationName":"StreamMetadata","variables":{"channelLogin":"%s"},"extensions":{"persistedQuery":{"version":1,"sha256Hash":"ad022ca32220d5523d03a23cbcb5beaa1e0999889c1f8f78f9f2520dafb5cae6"}}}
```

```json
{"operationName":"PlaybackAccessToken_Template","query":"query PlaybackAccessToken_Template($login: String!,$isLive:Boolean!,$vodID:ID!,$isVod:Boolean!,$playerType:String!){streamPlaybackAccessToken(channelName:$login,params:{platform:\"web\",playerBackend:\"mediaplayer\",playerType:$playerType})@include(if:$isLive){value signature __typename}videoPlaybackAccessToken(id:$vodID,params:{platform:\"web\",playerBackend:\"mediaplayer\",playerType:$playerType})@include(if:$isVod){value signature __typename}}","variables":{"isLive":true,"login":"%s","isVod":false,"vodID":"","playerType":"site"}}
```

---

## 11. Vimeo

Goes through an anonymous token (`_next/viewer`) then the public API. The code is recent, but depends on internal points of the site: NOT CHECKED.

```
^https?://vimeo.com/([0-9]+)(?:\?.*|)$
```

| ID | Function | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| SRC-180 | Accepted forms | `http` or `https`, without `www.`, without trailing `/`, number only. `vimeo.com/123/abcdef` (private video), `player.vimeo.com`, `/channels/…`: not recognized. No search, no playlist. | source/vimeo/VimeoAudioSourceManager.java:39,57-62 | replay: similar forms |
| SRC-181 | Token | `GET https://vimeo.com/_next/viewer`, `jwt` field. Requested on **every** load and on every playback. Failure: cause "Invalid status code for fetch jwt: N". | source/vimeo/VimeoAudioSourceManager.java:221-227 | replay: simulated token |
| SRC-182 | Video | `GET https://api.vimeo.com/videos/{id}?fields=config_url,name,uploader.name,duration,pictures` (commas encoded `%2C`, observed), headers `Authorization: jwt {token}` and `Accept: application/json`. Failure: cause "Invalid status code for fetch video api: N". | source/vimeo/VimeoAudioSourceManager.java:173-189 | replay: URL and headers received |
| SRC-183 | Track | `title` = `name`; `author` = `uploader.name`, otherwise "Unknown artist"; `length` = `duration` × 1000, unknown if missing; `identifier` = **the number only**; `uri` = `https://vimeo.com/{id}`; `artworkUrl` = `pictures.base_link`; `isStream` false; `isrc` null. | source/vimeo/VimeoAudioSourceManager.java:156-171 | replay: complete video, without author |
| SRC-184 | Errors | Any network or status error, **404 included**: `SUSPICIOUS` "Loading Vimeo track information failed.". Never `empty`. | source/vimeo/VimeoAudioSourceManager.java:64-68 | replay: 404 and 403 |
| SRC-185 | Playback: address | Token and video requested again, then `GET` of `config_url` ("Invalid status code for fetch playback formats: N"). First choice: `request.files.progressive[0].url`, read as MP4. Otherwise: `request.files.hls.cdns[default_cdn].url`. Otherwise: `RuntimeException` "No supported formats". | source/vimeo/VimeoAudioTrack.java:48-66 ; source/vimeo/VimeoAudioSourceManager.java:191-219 | replay: `progressive`, then `hls` only |
| SRC-186 | Playback: HLS | In the master playlist, first `EXT-X-MEDIA` directive of `TYPE=AUDIO`: its `URI` becomes the segment playlist (SRC-075 and following). Missing: `SUSPICIOUS` "Failed to find audio playlist URL.", cause "Valid audio directive was not found". Status rejected: `SUSPICIOUS` "Server responded with an error.", cause "Response code for track access info is N". | source/vimeo/VimeoAudioTrack.java:78-105 | replay: master with two audio tracks |
| SRC-187 | Playback: relative address | Each leading `../` removes one piece of the base, then base + `/` + remainder. An absolute `URI` is **appended after the base**, hence wrong. | source/vimeo/VimeoAudioTrack.java:68-75,104 | unit: `../../a`, `a`, `/a`, `https://…` |
| SRC-188 | Old tracks | An old encoded track whose identifier is the URL (example D) decodes, but fails at playback: the URL is put in place of the number. | source/vimeo/VimeoAudioTrack.java:50 | ws-diff: example D played |

---

## 12. NicoNico (`niconico`)

Disabled by default, without an account on the Lavalink side. Playback relies on the old `api.dmc.nico` service: probably out of service, NOT CHECKED. Loading alone may still work.

```
^(?:http://|https://|)(?:www\.|)nicovideo\.jp/watch/(.{2}[0-9]+)(?:\?.*|)$
```

| ID | Function | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| SRC-200 | Accepted forms | **Any** two characters then digits (`sm9`, `so123`). These two characters may be digits: `watch/123` is accepted, `watch/9` is not (observed). `nico.ms`, `sp.nicovideo.jp`: not recognized. No search, no playlist. | source/nico/NicoAudioSourceManager.java:46,76-84 | replay: `sm9`, `9`, `nico.ms/sm9` |
| SRC-201 | Video | `GET http://ext.nicovideo.jp/api/getthumbinfo/{id}` (**in cleartext**), XML response, first `thumb` under the root. `title`; `author` = `user_nickname`; `length` = "m:ss" (NET-065); `artworkUrl` = `thumbnail_url`; `identifier` = identifier; `uri` = `https://www.nicovideo.jp/watch/{id}`; `isStream` false; `isrc` null. Missing tag: `NullPointerException`. | source/nico/NicoAudioSourceManager.java:86-121 | replay: simulated XML |
| SRC-202 | Deleted video | No `thumb`: **`null`, not `NO_TRACK`**. The `http` source then tries the page itself, and the result is "Unknown file format.". | source/nico/NicoAudioSourceManager.java:102-120 | replay: XML `status="fail"` |
| SRC-203 | Errors | `SUSPICIOUS` "Error occurred when extracting video info.", cause "Unexpected response code from video info: N". | source/nico/NicoAudioSourceManager.java:89-99 | replay: 503 |
| SRC-204 | Playback: data | `GET https://www.nicovideo.jp/api/watch/v3_guest/{id}?_frontendId=6&_frontendVersion=0&actionTrackId={follow}&i18nLanguage=en-us`, `data` field. `follow` is `S1G2fKdzOl_1702504390263` at the start, then the last `client.watchTrackId` received, shared by all tracks. Status rejected: "Invalid status code for api response: N". | source/nico/NicoAudioTrack.java:74-82,95-111 | replay: two playbacks, note `actionTrackId` |
| SRC-205 | Playback: fallback | `data` null: warn "Couldn't retrieve NicoNico video details from API, falling back to HTML page...", `GET` of `uri`, text between `data-api-data="` and `"`, HTML entities decoded, JSON. Status rejected: "Invalid status code for video main page: N". No `media.delivery.movie.session`: "Invalid response received from NicoNico when loading video details". | source/nico/NicoAudioTrack.java:84-101,140-143 | replay: `data: null` |
| SRC-206 | Playback: session | `POST https://api.dmc.nico/api/sessions?_format=json`, headers `Host: api.dmc.nico`, `Connection: keep-alive`, `Content-Type: application/json`, `Origin: https://www.nicovideo.jp`, body below. **201 required**, otherwise "Unexpected status code from playback parameters page: N". `data.session.content_uri` is read as MP4. | source/nico/NicoAudioTrack.java:113-137 | replay: body received |
| SRC-207 | Playback: heartbeat | `POST https://api.dmc.nico/api/sessions/{session id}?_format=json&_method=PUT`, same headers, body = last `data` received. Interval: `keep_method.heartbeat.lifetime` (default 120000) − 5000 ms. Failure: error log "Heartbeat error!", cause "Invalid status code for heartbeat page: N", and the stream is closed. | source/nico/HeartbeatingHttpStream.java:61-87 ; source/nico/NicoAudioTrack.java:132-134 | replay: clock moved forward |
| SRC-208 | Playback: lost heartbeat | A far seek or a reconnection closes the connection and **stops the heartbeats for good** (observed): the session then expires (inferred). Intended difference: keep them until the end of the track. | source/nico/HeartbeatingHttpStream.java:89-93 ; tools/io/PersistentHttpStream.java:279-283 | replay: seek, count the heartbeats |
| SRC-209 | Logging in to an account | Exists in lavaplayer, **unreachable from Lavalink** (constructor without account). `POST https://secure.nicovideo.jp/secure/login`, fields `mail`, `password`; 302 expected; `COMMON` "Login details for NicoNico are invalid."; `SUSPICIOUS` "Exception when trying to log into NicoNico". Not to be ported without a need. | source/nico/NicoAudioSourceManager.java:160-193 ; LL:config/AudioPlayerConfiguration.kt:179 | unit: none, out of scope |

Body of SRC-206; `S` = `media.delivery.movie.session`, field order irrelevant:

```
{"session":{
  "content_type":"movie", "timing_constraint":"unlimited",
  "recipe_id":S.recipeId, "content_id":S.contentId,
  "keep_method":{"heartbeat":{"lifetime":S.heartbeatLifetime or 120000}},
  "content_src_id_sets":[{"content_src_ids":[{"src_id_to_mux":{"video_src_ids":S.videos,"audio_src_ids":S.audios}}]}],
  "protocol":{"name":"http","parameters":{"http_parameters":{"parameters":{"http_output_download_parameters":{
    "use_well_known_port":"yes" if S.urls[0].isWellKnownPort else "no",
    "use_ssl":"yes" if S.urls[0].isSsl else "no"}}}}},
  "session_operation_auth":{"session_operation_auth_by_signature":{"token":S.token,"signature":S.signature}},
  "content_auth":{"auth_type":S.authTypes.http,"content_key_timeout":S.contentKeyTimeout or 120000,"service_id":"nicovideo","service_user_id":S.serviceUserId},
  "client_info":{"player_id":S.playerId}}}
```

---

## 13. Historical YouTube (built-in source)

Deprecated by lavaplayer, disabled in ours and replaced by the plugin (`50-youtube.md`). **Very probably out of service**: Android client 18.06.35 from 2023, dated decipher expressions, and any video load requires analyzing the player script. Recommendation: do not port this client; keep the name `youtube`, the options, the address forms and the texts, served by the rewrite of the plugin. The lines below describe what an API client would see.

```
identifier   ^(?<v>[a-zA-Z0-9_-]{11})$
playlist     ^(?<list>(PL|LL|FL|UU)[a-zA-Z0-9_-]+)$
site         ^(?:http://|https://|)(?:www\.|m\.|music\.|)youtube\.com/.*
short        ^(?:http://|https://|)(?:www\.|)youtu\.be/.*
embed, shorts, live: "site" followed by /embed/.*, /shorts/.* or /live/.*
```

| ID | Function | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| SRC-220 | Startup warning | If the source is active, four-line warn log: "The default Youtube source is now deprecated and won't receive further updates.", "You should use the new Youtube source plugin instead.", "https://github.com/lavalink-devs/youtube-source#plugin.", "To disable this warning, set 'lavalink.server.sources.youtube' to false in your application.yml.". | LL:config/AudioPlayerConfiguration.kt:116-124 | unit: startup log |
| SRC-221 | Options | `youtubeSearchEnabled` (default `true`), `youtubePlaylistLoadLimit` (pages of 100, missing = 6), `youtubeConfig.email` and `.password` (SRC-248), `ratelimit` (section 15). | LL:config/AudioPlayerConfiguration.kt:125-156 ; source/youtube/YoutubeAudioSourceManager.java:145-150 | replay: playlist of 8 pages, limit 2 |
| SRC-222 | Second attempt | If an error with a written message has as its **direct** cause a retryable dropped connection (NET-044), the whole load is redone once. | source/youtube/YoutubeAudioSourceManager.java:157-169 | replay: first connection dropped |
| SRC-223 | Search | `ytsearch:` and `ytmsearch:`, trimmed text. Search disabled: `null`. | source/youtube/DefaultYoutubeLinkRouter.java:15-16,38-42 ; source/youtube/YoutubeAudioSourceManager.java:292-312 | replay: both prefixes |
| SRC-224 | Bare identifiers | Eleven characters: video. Otherwise `PL`, `LL`, `FL`, `UU` then at least one character: playlist. Order matters: `PL123456789` is a video. | source/youtube/DefaultYoutubeLinkRouter.java:21-28,57-59 | replay: `PL123456789`, `PL1234567890` |
| SRC-225 | Site addresses | `/watch?v=`, `/playlist?list=`, `/watch_videos?video_ids=`. Other path: `null`, hence `http` source. Repeated parameter: the first one wins; without value: ignored. | source/youtube/DefaultYoutubeLinkRouter.java:61-84,133-136 | replay: `/@chaine`, duplicate `v` |
| SRC-226 | Short addresses | `youtu.be/{id}`, `/embed/{id}`, `/shorts/{id}`, `/live/{id}`: like `/watch?v=`, `list` parameter included. | source/youtube/DefaultYoutubeLinkRouter.java:107-125 | replay: one of each |
| SRC-227 | Approximate identifier | Cut to 11 characters if longer. Invalid or too short: `NO_TRACK`. | source/youtube/DefaultYoutubeLinkRouter.java:86-93 | replay: 12 characters, 10 characters |
| SRC-228 | Video in a playlist | `list` starting with `RD`: mix. Other `list`: whole playlist, `selectedTrack` = the video of `v`. | source/youtube/DefaultYoutubeLinkRouter.java:94-101 | replay: `list=RD…`, `list=PL…` |
| SRC-229 | Malformed address | Cut one character before the error and retried once; second failure: `COMMON` "Not a valid URL: X". | source/youtube/DefaultYoutubeLinkRouter.java:127-143 | unit: `watch?v=…&t=1 \|x` |
| SRC-230 | `watch_videos` | `GET https://www.youtube.com/watch_videos?video_ids={ids}`; the first redirect becomes a reference. None: `SUSPICIOUS` "Unable to process youtube watch_videos link", cause "Expected youtube to redirect watch_videos link to a watch?v={id}&list={list_id} link, but it did not redirect at all". "Invalid status code for playlist response: N". | source/youtube/YoutubeAudioSourceManager.java:314-333 | replay: simulated redirect |
| SRC-231 | Imitated clients | `ANDROID` 18.06.35 (default), `TVHTML5_SIMPLY_EMBEDDED_PLAYER` 2.0 (age), `WEB` 2.20220801.00.00 (trailers), `WEB_REMIX` 1.20220727.01.00 (music). API `https://youtubei.googleapis.com/youtubei/v1/{player,search,browse,next,visitor_id}` and `https://music.youtube.com/youtubei/v1/search`. Public keys not copied here. | source/youtube/YoutubeConstants.java:6-42 ; source/youtube/YoutubeClientConfig.java:13-39 | replay: bodies received |
| SRC-232 | Identity sent | Cookies cleared on each use. The client's `User-Agent` and `X-Goog-Visitor-Id` (kept 10 min). `Authorization: Bearer` if an account is configured, otherwise `key` parameter. | source/youtube/YoutubeHttpContextFilter.java:37-85 | replay: headers received |
| SRC-233 | 429, 401, dropped connection | 429: `COMMON` "This IP address has been blocked by YouTube (429).". 401: token renewed, one resend. "Connection reset": one resend. These rules do not apply to searches. | source/youtube/YoutubeHttpContextFilter.java:86-122 | replay: 429, 401 |
| SRC-234 | Video: steps | 1. Script address, read from `GET https://www.youtube.com/embed/{id}` ("Invalid status code for youtube embed video id: N") then kept; requested again by a playback if it is older than 10 min. 2. `GET` the script, analysis kept until shutdown. 3. `POST …/player`. | source/youtube/DefaultYoutubeTrackDetailsLoader.java:42-108,196-297 | replay: request order |
| SRC-235 | Video: states | `OK`. `ERROR` containing "This video is unavailable": not found. `ERROR`, `UNPLAYABLE`, `CONTENT_CHECK_REQUIRED`, `LIVE_STREAM_OFFLINE`: `COMMON`, text given by YouTube. Other: `COMMON` "This video cannot be viewed anonymously.". | source/youtube/DefaultYoutubeTrackDetailsLoader.java:110-163 | replay: one case per state |
| SRC-236 | Video: switches | Trailer: `WEB` client. `LOGIN_REQUIRED`: `TVHTML5…` client, except "This is a private video." (`COMMON`); second rejection: `SUSPICIOUS` "This video requires age verification.". "Playback on other websites has been disabled by the video owner": `ANDROID` client without embed. | source/youtube/DefaultYoutubeTrackDetailsLoader.java:42-163 | replay: age-restricted video |
| SRC-237 | Video: other errors | Not found: `NO_TRACK`. "Video returned by YouTube isn't what was requested" (`COMMON`). "Received unexpected response from YouTube." (`SUSPICIOUS`). "Invalid status code for video page response: N". Not written out: `FAULT` "Loading information for a YouTube track failed.". | source/youtube/YoutubeAudioSourceManager.java:239-255 ; source/youtube/DefaultYoutubeTrackDetailsLoader.java:42-297 | replay: different identifier in the response |
| SRC-238 | Video: fields | `title`, `author` from `videoDetails`; `length` = `lengthSeconds` × 1000, unknown if 0 or live stream; `isStream` = live stream in progress; `identifier` = identifier; `uri` = `https://www.youtube.com/watch?v={id}`; `isrc` null; `isSeekable` **always true**. | source/youtube/DefaultYoutubeTrackDetails.java:77-147 | replay: video, live stream |
| SRC-239 | Artwork | Last thumbnail if its address contains `maxresdefault`, otherwise `https://i.ytimg.com/vi/{id}/mqdefault.jpg`. Music: first thumbnail, everything after the first `=` replaced with `w1000-h1000`. | tools/ThumbnailTools.java:7-29 | replay: with and without `maxresdefault` |
| SRC-240 | Playlist | `POST …/browse`, `browseId` = `VL{id}`, then following pages by token. Unreadable entries ignored. Missing author: "Unknown artist". Missing duration (live stream): unknown, with `isStream` false. `selectedTrack` = the video in the link, otherwise -1. YouTube alert message: `COMMON`, as is. | source/youtube/DefaultYoutubePlaylistLoader.java:28-191 | replay: 3 pages, one private entry |
| SRC-241 | Mix | `POST …/next`. Name = given title, otherwise "YouTube mix". Stops at the first unreadable entry. `SUSPICIOUS` "Could not read mix page." (cause "Invalid status code for mix response: N"); empty list: `SUSPICIOUS` "Could not find tracks from mix.". | source/youtube/YoutubeMixProvider.java:37-104 | replay: simulated mix |
| SRC-242 | Search: result | `search`, one page; entries without duration (live streams) ignored; empty: `NO_TRACK`. "Invalid status code for search response: N", "Invalid status code for search music response: N". | source/youtube/YoutubeSearchProvider.java:50-125 ; source/youtube/YoutubeSearchMusicProvider.java:50-165 | replay: two searches |
| SRC-243 | Format choice | Order: WebM Opus, WebM Vorbis, MP4 AAC-LC, WebM video Vorbis, MP4 video AAC-LC; for the same type, the highest bitrate; default audio track only. None: "No supported audio streams available, available types: …". | source/youtube/YoutubeAudioTrack.java:110-147 ; source/youtube/YoutubeFormatInfo.java:10-56 | replay: list of formats |
| SRC-244 | Deciphering | The script gives the sequence of operations (reverse, cut, swap) and the `n` function, run by a JavaScript engine; `ratebypass=yes` is added. Errors: "Must find action functions from script: X", "Must find decipher function from script.", "Must find timestamp from script: X". A script that is not understood is **written to a temporary file** `lavaplayer-yt-player-script*.js`. | source/youtube/YoutubeSignatureCipherManager.java:39-299 | unit: the plugin's vectors, see 50 |
| SRC-245 | Playback: file | Requested in ranges of 11862014 bytes, `range=a-b` parameter in the address. | source/youtube/YoutubePersistentHttpStream.java:21-78 | replay: 25 MB file |
| SRC-246 | Playback: live stream | Numbered MP4 segments (`sq`, `rn`, `rbuf=0`); 204, empty response or network error: retry every 50 ms for 400 ms, then end of the track. Seek backward of 43200 s at most. Live WebM: `COMMON` "YouTube WebM streams are currently not supported.". | source/youtube/YoutubeMpegStreamAudioTrack.java:35-244 | replay: simulated live stream |
| SRC-247 | Other playback texts | "Unable to play this YouTube track." (`SUSPICIOUS`, cause "No track formats found."), "This video is not available" (`COMMON`). Recently ended live stream (`reason` contains "This live event has ended"): format without size accepted and read as a live stream. | source/youtube/YoutubeAudioTrack.java:85-88 ; source/youtube/DefaultYoutubeTrackDetails.java:54-75 ; source/youtube/format/StreamingDataFormatsExtractor.java:31-42 | replay: no format |
| SRC-248 | Google account | **Not to be reproduced.** `youtubeConfig` sends the email address and password, unencrypted in a JSON, to a third-party service (`https://youtube.minerea.su`), and writes the tokens to the log (info). Intentional difference: reject the option at startup with a clear message. | source/youtube/YoutubeAccessTokenTracker.java:78-148,248-328 ; source/youtube/YoutubeConstants.java:55-66 | unit: startup with `youtubeConfig` filled in |

---

## 14. Getyarn, Beam, Yandex Music

Present in lavaplayer, **never registered by Lavalink** (SRC-004): an encoded track from these sources gives error TRK-019, and their addresses go to the `http` source. Nothing to port for equivalence. Summary for the record:

| ID | Function | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| SRC-270 | Getyarn | Name `getyarn.io`. `https?://(?:www\.\|)getyarn\.io/yarn-clip/(.*)`. Page read, tags `og:video:secure_url` (`identifier`) and `og:title`; author "Unknown"; unknown duration; MP4. "Failed to load info for yarn clip" (`SUSPICIOUS`). Encoding impossible (null source), so even if enabled it would fail. | source/getyarn/GetyarnAudioSourceManager.java:35-119 | rest-diff: getyarn address, handled by `http` |
| SRC-271 | Beam, Mixer | Name `beam.pro`. Service closed in 2020 (known from elsewhere, not from the code). `^https://(?:www\.)?(?:beam\.pro\|mixer\.com)/([^/]+)$`, API `https://mixer.com/api/v1/channels/{name}`. | source/beam/BeamAudioSourceManager.java:34-48 | rest-diff: mixer.com address, handled by `http` |
| SRC-272 | Yandex Music | Name `yandex-music`. `music.yandex.*` addresses (track, album, artist, playlist) and `ymsearch:`. API `https://api.music.yandex.net`, optional token. Audio address signed with a salted MD5. No way to enable it in Lavalink. | source/yamusic/YandexMusicAudioSourceManager.java:32-58,210-211 | rest-diff: `ymsearch:x`, result `empty` |

---

## 15. IP route planner

Picks the **local** outbound IP address of requests to YouTube, and changes it when YouTube answers 429. Only serves the built-in `youtube` source and, separately, the plugin. Turned off in prod.

Three decisions to make, because the reference is defective: RP-003 (the API shows an unused planner), RP-062 (`RotateOnBan` unusable up to 128 addresses), RP-067 (`NanoSwitch` unusable outside `/64`). Proposal: fix all three and document it as an intentional difference.

### 15.1 Configuration

| ID | Function | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| RP-001 | Options | `lavalink.server.ratelimit`: `ipBlocks` (empty), `excludedIps` (empty), `strategy` (`RotateOnBan`), `retryLimit` (-1), `searchTriggersFail` (`true`). Missing section: no planner, debug "No rate limit config block found, skipping setup of route planner". `ipBlocks` empty: no planner, info "List of ip blocks is empty, skipping setup of route planner". | LL:config/RateLimitConfig.kt:3-9 ; LL:config/AudioPlayerConfiguration.kt:222-233 | rest-diff: `status` with empty section |
| RP-002 | Strategies | `rotateonban`, `loadbalance`, `nanoswitch`, `rotatingnanoswitch`, case and surrounding whitespace ignored. Other value: "Unknown strategy!", the server does not start. | LL:config/AudioPlayerConfiguration.kt:247-253 | unit: four names, one wrong |
| RP-003 | Two separate planners | The YouTube plugin builds **its own planner** from the same section. The API only knows the server's one. Built-in source disabled: `status` describes a planner that nothing uses (`failingAddresses` always empty, `rotateIndex` and `ipIndex` at `0`) and `free/*` frees nothing in the plugin. | YTP:YoutubePluginLoader.java:100-142,189-205 ; LL:config/AudioPlayerConfiguration.kt:144-154 | replay: 429 through the plugin, then `status` |
| RP-004 | Plugin specifics | Excluded address not found: warn "Failed to get excluded IP", **the following ones in the list are ignored**, startup continues. Strategy not trimmed; text "Unknown strategy 'x'!". `searchTriggersFail` has no effect: searches follow the general rule. Continued: YT-027 to YT-031, YT-425 to YT-429. | YTP:YoutubePluginLoader.java:111-141,194-196 | unit: `excludedIps` with two names, first one wrong |
| RP-005 | Excluded addresses | Resolved once, at startup, first address only; a hostname is accepted, a CIDR block is not. Not found: the server does not start. **Ignored by `NanoSwitch`.** | LL:config/AudioPlayerConfiguration.kt:235-250 | unit: address, name, CIDR |
| RP-006 | Number of attempts | Negative `retryLimit`: 10. Zero: 2147483647, so no practical limit. Positive: the value. | LL:config/AudioPlayerConfiguration.kt:145-153 ; ROT:YoutubeIpRotatorSetup.java:16 | replay: endless 429, limits -1 and 2 |
| RP-007 | IPv4 or IPv6 | A single family for all blocks. Mixed: "All Ip Blocks must have the same type for a combined block", the server does not start. | ROT:tools/ip/CombinedIpBlock.java:21-28 | unit: one block of each |

### 15.2 Effect on requests

| ID | Function | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| RP-020 | Scope | All the source's requests: pages, API, script, audio, searches. The address is chosen **for each request**. New connection every time, closed after the response. | ROT:YoutubeIpRotatorSetup.java:43-49,76-98 ; tools/http/SimpleHttpClientConnectionManager.java:39-67 | replay: count the connections |
| RP-021 | Remote address | DNS resolution on each request; one IPv4 and one IPv6 picked at random among the answers; **only one is tried**. Failure: "Could not resolve {host}". | ROT:tools/ip/IpAddressTools.java:17-43 ; ROT:planner/AbstractRoutePlanner.java:118-131 | replay: name with three addresses |
| RP-022 | IPv4 blocks | Host without IPv4: "Could not resolve host". | ROT:planner/RotatingIpRoutePlanner.java:84-93 | unit: IPv6-only host |
| RP-023 | IPv6 blocks | Host without IPv6: fallback to IPv4, with no imposed address, warn "Could not look up AAAA record for host. Falling back to unbalanced IPv4.". Exception, `RotateOnBan` after its first choice: the IPv6 address is imposed anyway, hence error NET-007, and the requested rotation is lost. | ROT:planner/RotatingIpRoutePlanner.java:94-114 ; ROT:planner/BalancingIpRoutePlanner.java:61-71 | unit: four strategies, IPv4-only host |
| RP-024 | 429 | Address marked, request resent immediately. Warn "YouTube rate limit reached, marking address {} as failing and retry". Search: warn "YouTube search rate limit reached, marking address as failing and retry"; with `searchTriggersFail: false`, resent **without marking**, so through the same address with `RotateOnBan`. | ROT:YoutubeIpRotatorFilter.java:63-89 | replay: 429 then 200, source address seen |
| RP-025 | Address missing from the machine | `BindException`: warn "Cannot assign requested address {}, marking address as failing and retry!", marked, resent. | ROT:YoutubeIpRotatorFilter.java:91-99 | unit: block not assigned to the host |
| RP-026 | Other rejections | 403, 5xx, timeouts, dropped connections: no rotation, the source's usual rules (SRC-233). | ROT:YoutubeIpRotatorFilter.java:84-105 | replay: repeated 403, same address |
| RP-027 | End of attempts | Counter reset to zero on each new request, +1 per resend, including the source's own (401). Reached: `RateLimitException` "Retry aborted, too many retries on ratelimit.". That is at most **1 + limit** sends. | ROT:YoutubeIpRotatorFilter.java:51-61,108-114 | replay: limit 2, three sends |
| RP-028 | Connection retries | Replaces NET-029 with the Apache rule alone (3 retries, NOT VERIFIED). Never after `BindException` or "Protocol family unavailable". | ROT:YoutubeIpRotatorRetryHandler.java:11-25 | replay: server that closes without answering |
| RP-029 | Marked address | Set aside for **7 days**, in memory: everything is forgotten at shutdown. Expiry is only seen when the address is drawn; until then the API still shows it. Draw of a marked address: warn "{} was chosen, but is marked as failing, retrying...". | ROT:planner/AbstractRoutePlanner.java:34,58-98 | unit: clock at 6 d 23 h, then 7 d 1 h |
| RP-030 | Nothing to mark | IPv4 fallback with no imposed address: warn "Call to markAddressFailing() without chosen IP set", nothing is marked, the resend still happens. | ROT:planner/AbstractRoutePlanner.java:66-72 | unit: 429 during the fallback |

### 15.3 Blocks and arithmetic

| ID | Function | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| RP-040 | IPv4 block | `(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})/(\d{1,2})`; without `/`: `/32`. Octet too large: "Value [300] not in range [0,255]". Prefix from 33 to 99: exception (deduced). **The address is not brought back to the start of the network**: `10.0.0.5/24` covers `10.0.0.5` to `10.0.1.4`. | ROT:tools/ip/Ipv4Block.java:15-55,69-84 | unit: `10.0.0.5/24`, ranks 1 and 255 |
| RP-041 | IPv6 block | `([\da-f:]+)/(\d{1,3})`; without `/`: `/128`. **Uppercase rejected** (RP-042). Prefix beyond 128: exception (deduced). Brought back to the network with **one bit too many**: `2001:db8:0:0:8000::/64` starts at `…:8000::` and overflows into the next `/64`. | ROT:tools/ip/Ipv6Block.java:19-59,79-94 | unit: uppercase, bit 65 set to 1 |
| RP-042 | Unreadable block | "Invalid IP Block 'X', make sure to provide a valid CIDR notation", the server does not start. IPv4 is tried before IPv6. | LL:config/AudioPlayerConfiguration.kt:239-245 | unit: `abc`, `10.0.0.0/8/8` |
| RP-043 | Size | Sum of the blocks, edges included (`/24` = 256). Info log: "Using Ipv4Block with {} addresses", "Using Ipv6Block with {} addresses", then "Active RoutePlanner: {Java class} using total of {} ips". | ROT:tools/ip/CombinedIpBlock.java:30-37 ; ROT:planner/AbstractRoutePlanner.java:47 | rest-diff: `size` of `status` |
| RP-044 | Address by rank | Blocks laid end to end, in configuration order. **Rank 0 is rejected**: "Index out of bounds for the CombinedBlock". The first address of each block is therefore never chosen by rank. | ROT:tools/ip/CombinedIpBlock.java:68-81 | unit: two blocks, ranks 0, 1, size |
| RP-045 | Random address | Block drawn in proportion to its size. IPv4: the whole block. IPv6: **lower half only**. IPv6 from `/98` to `/127`: 31 bits are always drawn, the address can **leave the block**. | ROT:tools/ip/CombinedIpBlock.java:40-66 ; ROT:tools/ip/Ipv4Block.java:57-67 ; ROT:tools/ip/Ipv6Block.java:64-72 ; ROT:tools/BigRandom.java:8-21 | unit: 10000 draws in `/64`, `/120` |
| RP-046 | Virtual prefix | Two blocks with the same prefix count as one block with the prefix minus one, step by step; the smallest prefix obtained is kept. Two `/64` = `/63`. Only used by `NanoSwitch`. | ROT:tools/ip/CombinedIpBlock.java:98-123 | unit: 1, 2, 3 and 4 `/64` blocks |

### 15.4 Strategies

| ID | Function | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| RP-060 | `RotateOnBan`: principle | The **same** address serves all requests until a marking. First choice on the first request. Info log "Selected {} as new outgoing ip". | ROT:planner/RotatingIpRoutePlanner.java:81-115 | replay: five requests, one 429 in the middle |
| RP-061 | `RotateOnBan`: next one | Rank + step; step = 1 up to 128 addresses, random from 10 to 19 beyond. Address = rank − 1. Out of bounds: rank 0 and carry on. Excluded or marked address: carry on. More than 2 × size attempts: "Can't find a free ip". | ROT:planner/RotatingIpRoutePlanner.java:127-153 | unit: `/24` block, series of failures |
| RP-062 | `RotateOnBan`: 128 addresses or fewer | **Always fails**: rank 1 gives address 0, rejected (RP-044), the rank falls back to 0, endlessly. Every request ends in "Can't find a free ip" (simulated: 1, 2, 16, 128 addresses; 256 works). A single IPv4 as `/32` is therefore unusable with the default strategy. | ROT:planner/RotatingIpRoutePlanner.java:135-150 ; ROT:tools/ip/CombinedIpBlock.java:71-80 | unit: `/32`, `/25`, `/24` on the real Java |
| RP-063 | `RotateOnBan`: grouped failures | The failing address is the last one already marked: warn "Address {} was already failing, not triggering next()", no rotation. Ten simultaneous rejected requests only advance by one step. `rotateIndex` counts the rotations requested. | ROT:planner/RotatingIpRoutePlanner.java:59-64,117-125 | unit: two markings of the same address |
| RP-064 | `RotateOnBan`: very large blocks | Beyond 2^64 addresses and 128 attempts in a row, `rotateIndex` jumps by 2^64 plus a random signed integer. **No effect on the chosen address.** | ROT:planner/RotatingIpRoutePlanner.java:141-144 | unit: `/48` block, 130 marked addresses |
| RP-065 | `LoadBalance` | Random address (RP-045) on **each request**, excluding excluded and marked ones. 2 × size attempts, then "Can't find a free ip". Works with a single address. | ROT:planner/BalancingIpRoutePlanner.java:50-89 | unit: `/32`, then `/30` with two excluded |
| RP-066 | `NanoSwitch` | At least 2^64 addresses, otherwise "Nano IP Route planner requires an IPv6Block which is greater or equal to a /64" and no startup. Rank = nanoseconds elapsed since the planner was created. Marking recorded but **never consulted**: the list only grows. | ROT:planner/NanoIpRoutePlanner.java:25-79 | unit: `/64`, increasing rank; `/65` rejected |
| RP-067 | `NanoSwitch` outside `/64` | Virtual prefix other than 64: the computed rank falls outside the block, **every request fails** "Index out of bounds for the CombinedBlock" (simulated: `/63`, `/48`, `/32`, two and four `/64`). Intended calculation, according to the code comment: a random `/64` within the block, plus the nanoseconds. | ROT:planner/NanoIpRoutePlanner.java:71-79 ; ROT:tools/BigRandom.java:8-21 | unit: `/48` on the real Java |
| RP-068 | `RotatingNanoSwitch` | IPv6, at least 2^64 addresses, otherwise "Please use a bigger IPv6 Block!" and no startup. Rank = `/64` number × 2^64 + nanoseconds since the last change. Marking: next `/64`, clock at zero. End of the block: back to the first. Exclusions and markings honored. | ROT:planner/RotatingNanoIpRoutePlanner.java:36-116 | unit: `/48`, three markings |

### 15.5 API

| ID | Function | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| RP-080 | `GET /v4/routeplanner/status` | Without a planner: 204, empty body. Otherwise 200 and the JSON below. | LL:io/RoutePlannerRestHandler.kt:24-31,64-113 | rest-diff: without a planner, then the four strategies |
| RP-081 | Numbers | `size`, `rotateIndex`, `ipIndex`, `blockIndex`, `currentAddressIndex` are **strings** (integers beyond 64 bits). `failingTimestamp` is a number, in ms. | `protocol/src/commonMain/kotlin/dev/arbjerg/lavalink/protocol/v4/routeplanner.kt`:54-125 | rest-diff: `/48` block |
| RP-082 | Address format | `InetAddress.toString()`: a slash then the address. IPv4 `/1.2.3.4`. IPv6 **not shortened**, without leading zeros: `/2001:db8:0:0:0:0:0:1`. | ROT:planner/AbstractRoutePlanner.java:73 ; LL:io/RoutePlannerRestHandler.kt:72-84 | rest-diff: IPv6 block, one marked address |
| RP-083 | `failingTime` | Java's `Date.toString()`: `Sat Dec 26 15:46:40 UTC 2026`, in English, server time zone. | LL:io/RoutePlannerRestHandler.kt:73 | unit: three dates, two time zones |
| RP-084 | Order | `failingAddresses` follows the order of a Java `HashMap`. No point reproducing it: sort in comparisons. | ROT:planner/AbstractRoutePlanner.java:44 | rest-diff: three marked addresses, sorted |
| RP-085 | `currentAddress` | `RotateOnBan` only. Before the first request, the address is null: error 500 (observed). This is the permanent state of RP-003. | LL:io/RoutePlannerRestHandler.kt:83 ; ROT:planner/RotatingIpRoutePlanner.java:66-70 | rest-diff: `status` right after startup |
| RP-086 | `POST /v4/routeplanner/free/address` | Body `{"address":"1.2.3.4"}`. 204, even if the address was not marked. Any IPv6 notation works. A hostname is resolved (NET-116) but frees nothing. Not found: 400 "Invalid address: {JDK text}". | LL:io/RoutePlannerRestHandler.kt:36-49 ; ROT:planner/AbstractRoutePlanner.java:77-79 | rest-diff: address, short IPv6 form, wrong text |
| RP-087 | `POST /v4/routeplanner/free/all` | 204, empties the list. Neither of the two changes the current address. | LL:io/RoutePlannerRestHandler.kt:54-59 | rest-diff: `free/all` then `status` |
| RP-088 | Without a planner | Both `free`: **500** "Can't access disabled route planner". | LL:io/RoutePlannerRestHandler.kt:41,56,115-116 | rest-diff: both routes without `ratelimit` |

`details` always contains `ipBlock` and `failingAddresses`, then depending on `class`:

| `class` | Additional fields |
|---|---|
| `RotatingIpRoutePlanner` | `rotateIndex`, `ipIndex`, `currentAddress` |
| `NanoIpRoutePlanner` | `currentAddressIndex` |
| `RotatingNanoIpRoutePlanner` | `blockIndex`, `currentAddressIndex` |
| `BalancingIpRoutePlanner` | none |

`type` is `Inet4Address` or `Inet6Address`. Example built by hand, after one rotation (ranks 18 then 31):

```json
{"class":"RotatingIpRoutePlanner","details":{"ipBlock":{"type":"Inet6Address","size":"18446744073709551616"},"failingAddresses":[{"failingAddress":"/2001:db8:0:0:0:0:0:11","failingTimestamp":1798300000000,"failingTime":"Sat Dec 26 15:46:40 UTC 2026"}],"rotateIndex":"1","ipIndex":"31","currentAddress":"/2001:db8:0:0:0:0:0:1e"}}
```

---

## 16. SSRF entry points

Lavalink filters **no** address. Each row is a path through which a value coming from a client, a site or a list triggers a request, including to the internal network. Our server must reject each of these cases: the Evidence column describes the attack to replay against it. The YouTube plugin has its own (`50-youtube.md`, notably YT-331).

### 16.1 Paths

| ID | Function | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| NET-101 | Given address | Identifier `http://`, `https://` or `icy://`: any host, any port. `GET` on load, then on playback. | source/http/HttpAudioSourceManager.java:63-123 | replay: `http://127.0.0.1:{port}/a.mp3` |
| NET-102 | Redirect | A public address answers `Location: http://10.0.0.1/`: followed (SRC-032). `Location` can also contain an identifier of another kind (`scsearch:x`), replayed against all sources. | source/http/HttpAudioSourceManager.java:123-126 ; tools/io/HttpClientTools.java:118-148 | replay: redirect to `127.0.0.1` |
| NET-103 | List entry | Public M3U, PLS or text whose entry targets the internal network (SRC-065, SRC-067, SRC-070). | player/DefaultAudioPlayerManager.java:419-433 | replay: PLS to `127.0.0.1` |
| NET-104 | HLS | Variant and segments to any host (SRC-074, SRC-075). Requests made **during playback**, by a different HTTP client than the `http` source (SRC-072). | source/stream/M3uStreamSegmentUrlProvider.java:52-54,98-133 | replay: segment on `127.0.0.1` |
| NET-105 | HLS reread | The list is reread on each segment: public at first, internal afterwards. Checking on load is not enough. | source/stream/M3uStreamSegmentUrlProvider.java:72-104 | replay: third segment internal |
| NET-106 | Local list | An M3U, PLS or text file read by `local` triggers an HTTP request (SRC-094). | container/playlists/M3uPlaylistContainerProbe.java:74-104 | replay: text file to `127.0.0.1` |
| NET-107 | SoundCloud short link | Unescaped dot in the expression: `https://on/soundcloud.com/abc` sends a `HEAD` to the internal host `on`; `https://on-soundcloud.com/abc` to a domain anyone can buy. The `client_id` is attached. | source/soundcloud/SoundCloudAudioSourceManager.java:49 ; source/soundcloud/SoundCloudHelper.java:59-72 | replay: `https://on/soundcloud.com/abc` |
| NET-108 | Bandcamp address | `[^.]+` accepts a host without a dot followed by a fake path (verified): `http://localhost:9000/a.bandcamp.com/track/b`, `http://2130706433/x.bandcamp.com/track/b`, `http://[::1]:80/x.bandcamp.com/album/b`, `https://redis:6379/x.bandcamp.com/album/y`. `GET`, then the `mp3-128` address read from the response, not checked either. | source/bandcamp/BandcampAudioSourceManager.java:44,224-240 ; source/bandcamp/BandcampAudioTrack.java:42-67 | replay: the four addresses |
| NET-109 | SoundCloud responses | `url` field of the transcoding, segments, `EXT-X-MAP`, target of the mobile link: used as is. The client only chooses them through NET-112. | source/soundcloud/SoundCloudHelper.java:32-57 ; OVR:SoundCloudM3uAudioTrack.java:52-68 | replay: `url` to `127.0.0.1` |
| NET-110 | Automatic redirects | Outside the `http` source, Apache follows redirects on its own (NET-023): the source does not see the steps. Our client must check **every hop**. | dependency `httpclient` 4.5.14 | replay: SoundCloud API redirected to the internal network |
| NET-111 | Changing DNS | Name resolved again on each connection (NET-006): public on load, internal on playback or resume (NET-043). Checking a name then letting the client resolve it again can be bypassed. | tools/http/ExtendedConnectionOperator.java:57-91 | replay: DNS alternating between two answers |
| NET-112 | Crafted encoded track | `decodetrack` makes no request, **playback does**, without going through the sources' expressions again: `http` and HLS (`identifier`), SoundCloud (`O:`, `U:`, `M:`, `A:` followed by a URL, then the `url` field of the response, which can in turn target the internal network), Bandcamp (`identifier`), NicoNico (`uri`, SRC-205). | player/DefaultAudioPlayerManager.java:242-270 ; source/soundcloud/SoundCloudAudioTrack.java:50-86 | replay: modified example, `M:http://127.0.0.1/` |
| NET-113 | `local` encoded track | Same door, to files: any path readable by the server (SRC-096). | source/local/LocalAudioTrack.java:26-48 | rest-diff: `/etc/hostname`, to be rejected |
| NET-114 | Bypassed proxy | A filtering proxy set in `httpConfig` sees neither HLS nor the other sources (NET-012, SRC-083). | LL:config/AudioPlayerConfiguration.kt:199-214 | replay: fake proxy, HLS and SoundCloud |
| NET-115 | Chatty responses | `empty` for 404, different text for each status, 3 s timeout or immediate refusal, and resolved internal addresses in `causeStackTrace` (NET-008): enough to map the internal network. | source/http/HttpAudioSourceManager.java:111-131 ; tools/http/ExtendedConnectionOperator.java:231-291 | replay: open and closed port, identical responses |
| NET-116 | Resolution only | `POST /v4/routeplanner/free/address` with a name triggers a DNS query (only if a planner exists). Intentional difference: only accept literal addresses. | LL:io/RoutePlannerRestHandler.kt:41-48 | rest-diff: hostname, to be rejected with 400 |
| NET-117 | Addresses given by a service | Vimeo (`config_url`, `progressive[].url`, CDN), NicoNico (`content_uri`), YouTube (script, DASH, audio): host chosen by the response. Same check. | source/vimeo/VimeoAudioTrack.java:48-105 ; source/nico/NicoAudioTrack.java:113-137 | replay: `config_url` to `127.0.0.1` |
| NET-118 | Deceptive notations | `http://2130706433/`, `http://0x7f000001/`, `http://127.1/`, `http://[::1]/`, `http://[::ffff:10.0.0.1]/`, `http://site.fr@127.0.0.1/`, `http://localhost./`, public name pointing to `169.254.169.254`. The forms accepted by the JDK are NOT VERIFIED: judge the **resolved address**, never the text. | `java.net.InetAddress` (JDK) | unit: table of notations |
| NET-119 | Resources | No maximum size (NET-068), no total duration (NET-001), no number of segments: a hostile site holds memory and connections. | tools/DataFormatTools.java:140-143 | replay: infinite body, drop by drop |

### 16.2 What our client must do

| ID | Function | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| NET-130 | A single check | Intentional difference, laid down by `docs/design.md`. On opening **each** connection: resolve, reject any private, local, link-local, reserved address or IPv4 disguised as IPv6, then connect to the checked address, TLS and `Host` keeping the name. No source opens a connection any other way. | docs/design.md:55 | replay: all the attacks of 16.1 |
| NET-131 | Where it applies | Initial request, redirect, list entry, variant, segment, `EXT-X-MAP`, resume, second attempt, address read from a page or a response, encoded track. A connection kept open only serves the same host **and** the same checked address. | docs/design.md:55 | replay: one attack per place |
| NET-132 | Response of a rejection | The same as for an impossible connection (SRC-037), without the resolved address, at the same pace whatever the reason. | docs/design.md:55 | replay: internal open, internal closed |
| NET-133 | With a proxy | The proxy resolves the names: our check no longer sees the address. Reject at least the forbidden literal addresses, and write it in the option's documentation. | LL:config/HttpConfig.kt:3-8 | replay: proxy and `http://127.0.0.1/` |

### 16.3 Who can use it

"Link": it is enough for a bot user to paste an address. "API": the Lavalink password is required.

| Controlled by | Paths | When | Active in prod |
|---|---|---|---|
| link, or called site | NET-101, NET-102, NET-103 | load and playback | yes |
| called site | NET-104, NET-105 | playback | yes |
| link | NET-107 | load | yes |
| link | NET-108 | load and playback | no (`bandcamp` off) |
| owner of a domain name | NET-111 | any connection | yes |
| called service | NET-109, NET-110, NET-117 | load and playback | yes for SoundCloud |
| API | NET-112 | playback | yes for `http` and SoundCloud |
| API, server files | NET-106, NET-113 | load and playback | no (`local` off) |
| API | NET-116 | on demand | no (`ratelimit` missing) |

---

## 17. NOT VERIFIED points

None could be settled by reading alone. Most are resolved in one session: the real Lavalink facing a fake site that records what it receives.

| Point | Rows | How to settle |
|---|---|---|
| Apache HttpClient 4.5.14: default headers, decompression, number and loops of redirects, retries, URL encoding by `URIBuilder`, null `client_id`, `Content-Type` of text `POST` | NET-004, NET-005, NET-023, NET-029, RP-028, SRC-107, SRC-109 | capture of the real server's requests |
| Texts of the JDK and Apache exceptions, copied into `causeStackTrace` (DNS, refusal, timeout, TLS, `NullPointerException`) | SRC-037, SRC-103, SRC-114, SRC-150, SRC-201, RP-086 | read the real server's responses, one case per failure |
| `java.net.URI`: rejected characters, resolution of an empty or `?x=y` reference | NET-022, SRC-038 | table of cases, small Java program |
| `java.net.InetAddress`: decimal or short notations, IPv4 and IPv6 order | NET-006, NET-118 | same |
| `java.util.Base64`: missing padding, non-zero trailing bits | TRK-026 | `decodetrack` on the real server |
| Character set of icy headers (Latin-1 or UTF-8) | NET-049 | fake site, accented name |
| Examples A to E, order of PLS, anomalies of `RotateOnBan` and `NanoSwitch`: **simulated**, not run in Java | TRK, SRC-068, RP-062, RP-067 | `unit` tests on the real classes |
| **Deduced** from the code, never observed: short link without timeout, `+` in `decodetrack`, out-of-bounds prefixes | SRC-104, TRK-026, RP-040, RP-041 | `ws-diff` and `replay` planned on each row |
| Purpose of the `A:` format | YK-SC-01 | to ask the maintainer |
| Actual state of the services: `soundcloud.app.goo.gl` links, Bandcamp pages, Twitch and Vimeo playback, NicoNico (old playback service), built-in YouTube. Vimeo and NicoNico metadata work on 26 December 2026 | sections 7 and 9 to 13 | `live` tests, by hand |

---

## 18. Compatibility pitfalls

From most surprising to least surprising.

1. **The message of a load error is always the same** ("Something went wrong while looking up the track.", `fault`). The real text and the real severity are elsewhere: the text only in `causeStackTrace`, in Java stack trace format, which clients parse. The original severity is lost. SRC-012, SRC-013.
2. **An ordinary radio M3U (`#EXTINF` then an MP3 URL) is taken for HLS**: it loads, then ends with no sound and no error. SRC-062.
3. **The default address rotation always fails with 128 addresses or fewer**, and `NanoSwitch` always fails outside `/64`. RP-062, RP-067.
4. **`/v4/routeplanner/*` drives a planner that the YouTube plugin does not use.** RP-003.
5. **The entry played from a PLS depends on the order of a Java `HashMap`**: `File11` before `File1` from eleven entries on. SRC-068.
6. **A redirect is not followed: it is replayed against all sources.** Four at most, then `empty` without error; 308 rejected; the list title is lost. On playback and in HLS, no redirect is followed. SRC-005, SRC-032 to SRC-034, SRC-048, SRC-072.
7. **The meaning of a failure changes with the source**: 404 gives `empty` through `http` and Bandcamp, an error through SoundCloud and Vimeo; 410 is an error; a SoundCloud search rejected with 429 gives `empty`. SRC-035, SRC-112, SRC-125, SRC-141, SRC-184.
8. **The SoundCloud `client_id` is only looked up once per hour, even after a failure**: a one-second outage cuts SoundCloud off for an hour. SRC-109.
9. **Our overrides change encoded tracks**: `O:` where bare Lavalink writes `U:`. Compare with the modified image, not with bare Lavalink. YK-SC-02, YK-SC-12.
10. **Encoded tracks are not UTF-8**: modified UTF-8, emoji on six bytes, lengths in bytes; versions 0 to 255 accepted, version 1 without a version byte. TRK-004, TRK-014 to TRK-017.
11. **`decodetrack` accepts anything, playback executes it**: a crafted track bypasses all the sources' expressions, including to a local file. TRK-029, NET-112, NET-113.
12. **`ICY 200 OK`**: old radios answer this way, and an ordinary Rust HTTP client sees a parse error in it. NET-010.
13. **Resume after a dropped connection checks nothing**: a server that ignores `Range` makes the file start over in the middle of playback. A drop in `chunked` is not resumed. NET-043 to NET-045.
14. **No total timeout**: 3 s of silence cuts, one drop every 2 s does not. NET-001.
15. **Any 11-character text goes to YouTube**, and stops there if it does not exist: `hello-world` never goes further. SRC-009.
16. **NicoNico returns `null` for a deleted video**: the page goes to the `http` source, hence "Unknown file format.". SRC-202.
17. **A single faulty track makes everything fail**: an album without an artist, a SoundCloud search with a track without a format. SRC-015, SRC-126.
18. **HLS**: starts at the first listed segment and not at the live edge; relative variant concatenated and not resolved; `#EXT-X-ENDLIST` ignored, hence waiting at end of list; list reread on each segment. SRC-073 to SRC-077.
19. **The proxy only covers the `http` source**, not even the HLS it detects. NET-012, SRC-083.
20. **`java.net.URI` rejects what the `url` crate accepts** (space, braces, `|`), and resolves relative addresses according to RFC 2396. SRC-038, NET-022.
21. **Regular expressions**: full match, `.` and `\d` the Java way, unescaped dots that accept unexpected hosts. SRC-028, NET-107, NET-108.
22. **Unknown duration = 9223372036854775807**, a number that JavaScript rounds; `bcsearch:` and Vimeo give it with `isStream` false. SRC-149, SRC-183.
23. **`Content-Type` compared as a whole**: `audio/mpeg; charset=x` is not a hint. CNT-003, SRC-042, SRC-116.
24. **The `EXT-X-MAP` segment is requested again on each seek** in our AAC version. YK-SC-07.
25. **API texts the Java way**: address `/1.2.3.4`, IPv6 not shortened, date `Sat Dec 26 15:46:40 UTC 2026`, integers as strings, decimals `1.0E10`. RP-081 to RP-083, NET-062.
26. **IP configuration**: `excludedIps` ignored by `NanoSwitch`, uppercase IPv6 block rejected, `10.0.0.5/24` which starts at `.5`. RP-005, RP-040, RP-041.
27. **The Twitch token is rewritten as JSON before sending**: a library that sorts keys breaks the signature. SRC-168.
28. **The Bandcamp artist is cut at each "by"**: "Toby Smith" becomes "Smith". SRC-148.
29. **NicoNico heartbeats stop at the first far seek.** SRC-208.
30. **`youtubeConfig` sends the Google password to a third party.** To reject, not to reproduce. SRC-248.
31. **The defaults in the code and in the example file contradict each other** for `youtube` and `nico`. SRC-003.

### Decisions

Rule: we fix what cuts the sound, misleads the client or opens a door, we keep the rest.

**Fixed**

| Pitfall | Decision |
|---|---|
| 2, 5 | Like pitfalls 1 and 21 of `20-media-and-player.md`. |
| 3, 26 | `RotateOnBan` and `NanoSwitch` work whatever the block size, and honor `excludedIps`. An uppercase IPv6 block is accepted. |
| 4 | A single address planner for all sources, YouTube included: `/v4/routeplanner/*` therefore drives everything. |
| 6 | On load, a redirect goes through all sources again, like the reference. On playback and in HLS, it is followed. |
| 8 | After a failure, the `client_id` is looked up again after one minute. |
| 13 | Resume only if the response really is the requested continuation. Otherwise, the bytes already read are skipped. Without a known length, so for a radio, the response is read as is: the live stream resumes immediately (SRC-049). |
| 14 | A total limit is added to the read timeout. |
| 17 | A faulty track in a list or a search is skipped and noted in the log. |
| 19 | The `httpConfig` proxy serves all requests of the `http` source, HLS included. |
| 21 | Hosts compared exactly. |
| 24 | The initialization segment is kept during playback. |
| 28, 29 | Full Bandcamp artist, NicoNico heartbeats maintained after a seek. |
| 30 | `youtubeConfig` is rejected at startup, with a clear message. |

**Kept**: all the others. A crafted encoded track (11) remains readable, but goes through the protected HTTP client like the others. A local path is only readable if `local` is enabled.
