# 81 — LavaSearch, LavaLyrics, SponsorBlock and LavaDSPX

Complement to [PLG-001 to 008](80-plugins.md) and [LS-120 to 130](82-lavasrc.md).
Short routes start from `/v4`. P stands for `/v4/sessions/{sessionId}/players/{guildId}`.
Events have `op: "event"`, their `type` and the `guildId` as a string.

References for the classes cited in the tables

- [LavaSearch 1.0.0](https://github.com/topi314/LavaSearch/tree/1.0.0), [LavaLyrics 1.1.0](https://github.com/topi314/LavaLyrics/tree/1.1.0) and [SponsorBlock 3.0.1](https://github.com/topi314/Sponsorblock-Plugin/tree/3.0.1). The local copies of LavaLyrics (`9a49528`) and SponsorBlock (`e6569ce`) are newer than the JARs.
- [LavaDSPX-Plugin README](https://github.com/Devoxin/LavaDSPX-Plugin) and [LavaDSPX 2.0.1](https://github.com/devoxin/LavaDSPX/tree/2.0.1) **library**, Apache-2.0, Copyright 2023 devoxin. No plugin code consulted, no decompilation. The six measured PCM outputs match the library.
- `TrackMarkerTracker` from lavaplayer, `FilterChain` and `PluginManager` from Lavalink 4.3.0 under `.refs/`.

**JAR** denotes an observation from December 27, 2026 on the 4.3.0 reference alone
(`sha256:8fa81eeb4d7599536a4dfc2a4f1faab1b963280f63ae8c96805bc48672a85a8d`).
Two startups with the four JARs and the HTTP source, then one with in addition
YouTube 1.18.2, LavaSrc 4.8.3, `sources.youtube` and `lyrics-sources.lrclib`.
Simulated TLS sites on an internal network, synthetic 5 s YouTube tracks paused.
The fake site of this probe does not provide the video player. After the start
events, YouTube therefore reports `TrackExceptionEvent` (`no jsUrl found`).
The probe alone proves neither the audio nor Rust parity. **JAR bench** indicates
a comparison with Rust by `tools/bench plugins`, iOS player and WebM of
8 s, on the same version. **PCM bench** denotes its direct audio test.

## Declaration and startup

| ID | Function | Behavior | Source | Evidence |
|---|---|---|---|---|
| PC-001 | Coordinates | `com.github.topi314.lavasearch:lavasearch-plugin`, `com.github.topi314.lavalyrics:lavalyrics-plugin`, `com.github.topi314.sponsorblock:sponsorblock-plugin`, `com.github.Devoxin:LavaDSPX-Plugin`, followed by the version. | README of the four plugins, PLG-008 | Unit `known_plugins` for the coordinates, JAR bench for the manifests |
| PC-002 | Native resolution | Coordinates or local manifest with name, path and version. The declared version takes precedence. No download or execution of the JAR. An unknown one without a host blocks startup with its name. | PLG-001 to 008, design | Configuration and JAR units of the bench |
| PC-003 | Protected names | Reserve the names and sections without the `-plugin` suffix against WebAssembly module collisions. | `sources::native::reserved`, work package 11 | Reservation unit |
| PC-004 | Presence | `GET /info` lists `lavasearch-plugin` 1.0.0, `lavalyrics-plugin` 1.1.0 and `sponsorblock-plugin` 3.0.1. | Manifests, InfoRestHandler | JAR bench, comparison of `/info` |
| PC-005 | Two manifests | The single LavaDSPX-Plugin 0.0.5 JAR announces **two** entries, `plugin-template` then `lavadspx-plugin`, both at version 0.0.5 and with path `me.devoxin.lavadspx.plugin`. The filters appear only once. | Manifests, GET /info | JAR bench, two entries in `/info` |
| PC-006 | YouTube rotation | Empty block list with configuration present, info `Ratelimit config present but no IP blocks were specified, route planner will not initialised.` Without configuration, no info-level message. | YoutubePluginLoader.getRoutePlanner, YT-027 | JAR and Rust, configuration present and missing |
| PC-007 | YouTube exclusions | First unresolvable exclusion, warning `Failed to get excluded IP`, ignore the following ones. The server's planner stays separate. | YoutubePluginLoader.getRoutePlanner, YT-029 | Unit `separate_youtube_planners`. With `192.0.2.0/24` and `invalid host`, both servers exit with code 1. Java fails in its main planner before the plugin's warning, Rust also shows this warning. |

## LavaSearch

| ID | Function | Behavior | Source | Evidence |
|---|---|---|---|---|
| PC-010 | GET /loadsearch | Without `query`, 400 and `Required parameter 'query' is not present.` | AudioSearchRestHandler.loadSearch | JAR bench, without `query` |
| PC-011 | Types | `types` optional, comma separator followed by optional whitespace. Keep the exact values `track`, `album`, `artist`, `playlist`, `text`, only once. Empty set if missing, blank or all unknown. | AudioSearchRestHandler, AudioSearchResult.Type | JAR bench, text, track, duplicate, unknown type and mix |
| PC-012 | No manager | 500 and `Request processing failed: java.lang.IllegalStateException: No search managers registered`. | SearchManager.loadSearch | JAR, query=hello |
| PC-013 | Selection | First non-null result. If no manager recognizes the query, empty 204. | SearchManager.loadSearch, LavaSrcPlugin.configure | JAR, query=hello with YouTube |
| PC-014 | Empty result | A recognized result, even empty, gives 200, arrays `tracks`, `albums`, `artists`, `playlists`, `texts` and object `plugin`. | SearchItem.kt, Util.kt | JAR bench, empty response after HTTP 500 from the fake site |
| PC-015 | Content | v4 tracks with `pluginInfo`, lists without tracks with `info` and `pluginInfo`, texts with `text` and `plugin`. | Util.toSearchResult, Util.toText | JAR bench for `texts` and the empty arrays |
| PC-016 | Providers | Spotify, Apple Music, Deezer, YouTube, Yandex Music, VK Music then JioSaavn, depending on activation. YouTube suggestions by GET, YouTube Music by POST. | LavaSrcPlugin.configure, LS-120, 121, 124, 125 | JAR bench, YouTube GET and YouTube Music POST |

## LavaLyrics

| ID | Function | Behavior | Source | Evidence |
|---|---|---|---|---|
| PC-020 | GET /lyrics | Without `track`, 400 and `Required parameter 'track' is not present.` | LavaLyricsPlugin.loadLyrics | JAR bench, without `track` |
| PC-021 | Decoding | Standard Base64. `abc`, `QUJD` and the empty string give 500 `No message available`. With `xxx-`, 500 and `Request processing failed: java.lang.IllegalArgumentException: Illegal base64 character 2d`. | LavaLyricsPlugin.decodeTrack | JAR |
| PC-022 | Missing source | 500 and `Request processing failed: java.lang.IllegalStateException: Failed to decode track due to a mismatching version or missing source manager`. | LavaLyricsPlugin.decodeTrack | JAR, examples B and C from 30-sources |
| PC-023 | GET P/track/lyrics | 404 with `Session not found`, `Player not found` or `No track playing`, in this order. Non-numeric guild in an existing session, 500 NumberFormatException. | LavaLyricsPlugin.loadCurrentTrackLyrics | JAR, missing session, player without a track and guild x |
| PC-024 | Option | On both GETs and the POST, `skipTrackSource` is false by default, invalid boolean 400 `Bad Request`. | LavaLyricsPlugin | JAR, GET with wat |
| PC-025 | POST P/lyrics/subscribe | Keep the option per session and guild. Unknown session 204. Open session without a player 404 `Player not found`, including on the first POST. Player without a track 204. | LavaLyricsPlugin.subscribeToLyrics | JAR, two POSTs in a row |
| PC-026 | Subscription during playback | Search immediately for the current track, respond 204 and emit the result on the socket. Search at each track start if subscribed. | LavaLyricsPlugin, LavaLyricsPluginEventHandler.PlayerListener | JAR bench, subscription before and during the track |
| PC-027 | DELETE P/lyrics/subscribe | Remove the subscription, 204 even without a session or subscription. The JAR does not explicitly remove markers already set. | LavaLyricsPlugin.unsubscribeFromLyrics | JAR, status |
| PC-028 | Without a provider | Valid track, 500 and `Request processing failed: java.lang.IllegalStateException: No lyrics managers registered`. The requested standalone LRCLIB extends this case. | LyricsManager.loadLyrics, planned additions | JAR, example A without LavaSrc |
| PC-029 | Order | LavaSrc registration in the order Spotify, Deezer, YouTube, Yandex Music, VK Music, LRCLIB. 1.1.0 sorts on the boolean of membership in `plugins.lavalyrics.sources`. The unlisted ones come **before** the listed ones, with a stable order within each group. | [LyricsManager 1.1.0](https://github.com/topi314/LavaLyrics/blob/1.1.0/main/src/main/java/com/github/topi314/lavalyrics/LyricsManager.java), LavaSrcLyricsConfiguration | JAR, `[youtube]` gives LRCLIB first and `[lrclib]` gives YouTube first, differs from 9a49528 |
| PC-030 | Priority | The code first tries the track's source unless `skipTrackSource=true`, then the whole list, even that source. The first exception interrupts the search. With YouTube Source and LavaSrc, **the JAR** directly follows the order of PC-029 in both cases, with no second request to YouTube if the first returns nothing. | LyricsManager.loadLyrics and TLS requests of the bench | JAR for YouTube, source for the others |
| PC-031 | Response | 204 if no lyrics, otherwise 200 with `sourceName`, `provider`, `text`, `lines`, `plugin`. A line contains `timestamp`, nullable `duration` in ms, `line` and `plugin`. | Lyrics.kt, util.kt | JAR bench, 204, 200 LRCLIB and YouTube Music |
| PC-032 | LRCLIB | GET /api/search with `track_name` and `artist_name`. First result, `sourceName` and `provider` are `LRCLIB`. Plain text and LRC lines, milliseconds truncated, duration null. | LrcLibLyricsManager, LS-123 and 130 | JAR, lines at 0 and 10 ms |
| PC-033 | Without an account | LRCLIB available without LavaSrc as soon as lyrics are enabled. No request before a lookup or subscription. Optional word timings if provided. | additions.md, work package 11 | Rust extension, example A and two words |
| PC-034 | Lyrics found | If lines exist, `LyricsFoundEvent` with `lyrics`, then a marker on the first. | LavaLyricsPluginEventHandler, Events.kt | JAR, after TrackStartEvent |
| PC-035 | Lyrics missing | Null result, null or empty lines, `LyricsNotFoundEvent` without a lyrics field. | LavaLyricsPluginEventHandler, Events.kt | JAR bench, empty LRCLIB then YouTube without lyrics |
| PC-036 | Line | `LyricsLineEvent` with `lineIndex` from zero, `line`, `skipped` true for LATE and BYPASSED, false for REACHED. Then set the next marker. | LineHandler.handle | JAR, line 0 at 0 ms, skipped=true |
| PC-037 | Lifetime | 1.1.0 resets on open even when resumed and deletes on session destruction. On player destruction, its lookup by guild identifier instead of session can leave the subscription. The work package requires its removal. | LavaLyricsPluginEventHandler 1.1.0 | JAR bench, session resume with the player kept |
| PC-038 | Fallback | If LavaSrc does not enable LRCLIB, try LRCLIB after all registered sources. An explicit `false` value forbids this fallback. If LavaSrc enables it, apply PC-029. | Work package 11 decision | JAR bench, YouTube first and empty fake site, with and without explicit disabling |
| PC-039 | Provider unavailable | Both GETs return 500. A 500 status from the site gives FriendlyException, its silence gives SocketTimeoutException. At track start, no lyrics notification. | LavaLyrics 1.1.0, routes and WebSocket | JAR bench, three calls per failure, checks of the Rust warnings |

## SponsorBlock

| ID | Function | Behavior | Source | Evidence |
|---|---|---|---|---|
| PC-040 | GET P/sponsorblock/categories | 404 `Session not found` or `Guild not found`, otherwise 200 array, including empty. Non-numeric guild, 400. | SponsorBlockPlugin.getCategoriesToSkip | JAR |
| PC-041 | PUT same route | Missing session 404. Accept before the player is created. Replace with the strings received, deduplicated in order, even unknown ones. Empty 200. | SponsorBlockPlugin.setCategoriesToSkip | JAR, sponsor, intro, intro, x |
| PC-042 | Body | Object or array mixing number, boolean and text, 400 `Bad Request`. | Set<String>, Spring conversion | JAR |
| PC-043 | DELETE same route | Empty 200, even without a session. The next GET returns 404. | SponsorBlockPlugin.removeCategoriesToSkip | JAR |
| PC-044 | Lifetime | 3.0.1 resets on open even when resumed, after `ready` is sent on Java. It removes the categories on destruction of the player or the session. | SponsorBlockPlugin.onWebSocketOpen, onDestroyPlayer, onSocketContextDestroyed | JAR bench, player destruction and session resume |
| PC-045 | Trigger | In 3.0.1, track from the YouTube source and categories set, even an empty array. Without PUT, neither segments nor chapters. No live stream test in this version. | [PlayerListener 3.0.1](https://github.com/topi314/Sponsorblock-Plugin/blob/3.0.1/src/main/java/com/github/topi314/sponsorblock/plugin/SponsorBlockPlugin.java) | JAR, no PUT |
| PC-046 | Segments | GET sponsor.ajay.app/api/skipSegments with `videoID` and `categories` (encoded JSON array). Float seconds converted to truncated ms. | SponsorBlockPlugin.retrieveVideoSegments | JAR, sponsor from 0 to 1.25 s |
| PC-047 | Segment list | `SegmentsLoaded` if non-empty, `segments` with `category`, `start`, `end`. Precedes chapter loading. | PlayerListener, Events.kt | JAR, 0 to 1250 ms |
| PC-048 | Chapters | POST www.youtube.com/youtubei/v1/search?prettyPrint=false, client WEB 2.20220502.01.00, query equal to the identifier. First videoRenderer with the same videoId. | inntertube/requests.kt | JAR, path and selection |
| PC-049 | Duration | horizontalCardListRenderer cards, concatenate the runs of the title and time. End at the next start or at the track duration. | requestVideoChaptersById, Chapter.kt | JAR, chapter from 0 to 5000 ms |
| PC-050 | Chapter list | `ChaptersLoaded` if non-empty, `chapters` with `name`, `start`, `end`, `duration` in ms. | PlayerListener, Events.kt | JAR |
| PC-051 | Order | Stable sort by start, segments before chapters on a tie. With both at zero, after TrackStartEvent, `SegmentsLoaded`, `ChaptersLoaded`, `SegmentSkipped`, `ChapterStarted`. | PlayerListener, SegmentHandler | JAR, WebSocket order |
| PC-052 | Seek | At REACHED, LATE or BYPASSED, position the track at the end of the segment and send `SegmentSkipped` with `segment`. The Java PATCH may already reflect this new position. When paused, the end may carry 1,250 ms in the encoded track and 0 ms in `info.position` read afterwards (PLY-037). Rust keeps the target in both fields. | SegmentHandler.handle | JAR, PATCH position 1250 ms |
| PC-053 | Chapter start | In the same three states, `ChapterStarted` with `chapter`, then next marker. | SegmentHandler.handle | JAR |
| PC-054 | Load failure | The 3.0.1 JAR has only **four** events. Chapter POST cut after the segments, only `SegmentsLoaded` arrives, with no seek and no `ChaptersLoadFailed`. The fifth event with `message` belongs to revision e6569ce. | [Events.kt 3.0.1](https://github.com/topi314/Sponsorblock-Plugin/blob/3.0.1/protocol/src/commonMain/kotlin/Events.kt), PlayerListener | JAR, TLS break after receiving the POST, position 0 |
| PC-055 | Intentional difference | If chapters fail, Rust warns in the log and keeps the seeks. The client sees `SegmentsLoaded` then `SegmentSkipped`. Adopt the fifth event and the category-independent chapters from e6569ce when a version publishes them. | Work package 11 decision | POST cut, JAR at 0 ms and Rust at 1,250 ms |

## Markers and audio

| ID | Function | Behavior | Source | Evidence |
|---|---|---|---|---|
| PC-060 | Marker | When set, position greater than or equal to the target, immediate LATE. During playback, REACHED. On seek, BYPASSED. Consume each marker once. | TrackMarkerTracker.add, checkPlaybackTimecode, checkSeekTimecode | JAR bench for LATE, player units for REACHED and BYPASSED |
| PC-061 | End | OVERWRITTEN, REMOVED, STOPPED and ENDED trigger neither a line nor a SponsorBlock action. The JAR uses setMarker on the SponsorBlock side and addMarker on the lyrics side. | TrackMarkerTracker, LineHandler, SegmentHandler | Unit `marker_in_tail_or_after_last_frame`, stop and replace in the bench |
| PC-062 | Native execution | Markers sorted on the source position. No network wait on the PATCH or the audio thread. Ignore late results from another track. | Work package 11 | Unit, held POST and measurements with 25 players |
| PC-063 | Lyrics and chapters | Order remains guaranteed within each plugin. Both loads progress together on the Rust side. The chapter POST may still be pending when the first line arrives. | Work package 11 decision, `start_plugins` | JAR bench, two lines, four SponsorBlock events and seek at 3 s. No marker lost in this case. |
| PC-064 | Missing segments | An HTTP 404 is not a failure. On HTTP 500, warn with the service and the status, without logging the response. | Work package 11 decision | Rust bench, 404 followed by chapters then 500, a single segment warning |
| PC-070 | Announced order | After `lowPass`, GET /info gives `low-pass`, `high-pass`, `echo`, `normalization`. Plugin processing before `lowPass`. | GET /info, FLT-003 | JAR bench, `/info` and PCM output with `lowPass` |
| PC-071 | PATCH | `filters.pluginFilters` keeps the values of known names, even `{}`, null cutoff, amplitude 2, echo of length -1 or scalar value. Unknown key alone, `filters: {}`. | Player PATCH without a track | JAR bench, PATCH alone and three invalid ones during playback with fake Discord |
| PC-072 | high-pass | `cutoffFrequency` in Hz, `boostFactor` multiplicative on output, saturation at ±1. Second-order high-pass, Q 0.707. | README, HighPassFilter, GenericPassFilter | PCM bench, mask 2 |
| PC-073 | low-pass | Same parameters, second-order low-pass, distinct from the native `lowPass`. | README, LowPassFilter, GenericPassFilter | PCM bench, mask 1 |
| PC-074 | normalization | `maxAmplitude` between 0 and 1. Attenuation beyond the peak, peak kept if `adaptive`, otherwise reset per block. | README, NormalizationFilter | PCM bench, mask 8, adaptive |
| PC-075 | echo | Delay of `echoLength` seconds per channel. Add the delayed output multiplied by `decay` between 0 and 1. | README, EchoConverter | PCM bench, mask 4, first echo at 1,440 samples |
| PC-076 | Combination | Last registered filter first, before the usual filters. Check by the signal the four effects together and with `lowPass`. | FilterChain.buildChain, FLT-003 | PCM bench, masks 15 and 31, same samples after conversion to i16 |

Tolerance set before the audio comparison on a synthetic stereo signal at
48 kHz, for each effect alone and the combinations. Compare the same PCM
frames before Opus, require the same length and a root mean square error
of at most 0.001 of full scale per channel. Also check
that the effect actually changes the control and that the first echo is placed
within one sample.

## Comparison bench

`tools/bench plugins` loads the JARs above from `$LVRS_REFS/plugins` (by
default `.refs/plugins` of the reference repository). The reference and the Rust server
run one after the other on an internal network with the same TLS authority,
the same fake services and the same calls. Session identifiers and
clocks vary. Errors are compared along with their path.
`playerUpdate` messages and statistics are not plugin
events. The bench accepts 0 or 1,250 ms in the startup PATCH, then checks
the effective position after the events. When the POST is cut, it
also checks the eight position bytes at the end of the encoded track.

- PC-001 to 005. Test `known_plugins` for the coordinates, test
  `known_sources_and_plugin_sections_are_reserved_even_when_disabled` for
  the names and real comparison of `/v4/info` with four then six JARs.
- PC-010 to 016. Missing parameter, missing manager, null result, YouTube
  queries with single, multiple, duplicated and unknown types.
- PC-020 to 039. Decoding errors, statuses depending on the presence
  of the session, player and track, synchronized text, subscription before
  and after the start, no-result cases. The order of requests to both sites
  is compared for both lists of PC-029. PC-033 is an extension checked
  separately on example A. The JAR responds 500, Rust adds `words` on the
  line when the LRC contains `<mm:ss.xx>` marks. Each entry gives
  `word` and `timestamp` in ms from the start of the track.
- PC-040 to 055. Comparison of the three routes, player destruction,
  start without categories, full success and POST cut. PC-062
  uses a barrier on the POST, released after the track is replaced.
- PC-060 to 064. `marker_lifetime_and_source_clock` exercises the player and the
  speed change. `marker_in_tail_or_after_last_frame` checks the end
  with a marker at 60 ms then at 61 ms for a last frame at 60 ms.
  The mixed case compares the ordered events of each plugin. When
  the track stays paused until the stop after the 3 s seek, the JAR
  returned 0 in `TrackEndEvent`, Rust 3,000. The bench checks the agreement between
  the displayed position and the last eight bytes of each encoding
  and also accepts the target of 3,000 on the Java side if the seek is still pending.
- PC-070 to 076. In addition to the PATCHes without a track, `Dsp.java` uses the
  server's public entry points to collect the PCM output of the JAR.
  `dsp_jar_pcm` compares 9,600 samples per channel on six configurations.
  `plugin_playback` applies, after the first RTP packet, `echoLength: -1`,
  a zero low cutoff and a scalar high-pass. The JSON stays present,
  the signal continues and the only events are the start and the normal end.

The SponsorBlock and chapter network responses are each limited
to 1 MiB and 3 s, with at most 1,024 entries per list. A session keeps at
most 16,384 guilds using it, each with at most 32 categories of
64 bytes. Echo is limited to 10 s. No new crate.

Each row has at least one test, sometimes limited to a Rust unit or to an
observation of the JAR. The following variants remain without a differential test
in this profile.

- PC-001 to 003 and 007, loading by coordinates without download,
  WebAssembly collision and continuation of exclusions after an error.
- PC-015, 016, 029 and 030, non-empty tracks and lists and order of providers
  other than YouTube, YouTube Music and LRCLIB on the plugin routes.
- PC-027 and 037, markers already set after unsubscribing and residual subscription
  after destruction then recreation of the Java player.
- PC-045, 049 and 061, playback with empty categories, several chapters,
  explicit overwriting and removal of markers.
- PC-064, the log and 404 check is specific to Rust.
  PC-074 covers only adaptive normalization.
