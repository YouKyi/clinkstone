# 50. YouTube (youtube-plugin 7e11ffa8)

Functional inventory of the YouTube plugin, commit `7e11ffa8e378047f92cf6f61306be769d3bddb80`. It serves as the reference for the rewrite in Rust: each line describes an observable behavior, with its values, its order and its exact texts.

**Sources read**: youtube-source at the commit above; lavaplayer 2.2.7 (`9431946`) and Lavalink 4.3.0 (`cb2b3b4`) for what the plugin inherits.

**Conventions**

- Paths without a prefix: relative to `common/src/main/java/dev/lavalink/youtube/`. `P:` = `plugin/src/main/java/dev/lavalink/youtube/plugin/`. `V2:` = `v2/src/main/java/dev/lavalink/youtube/clients/`. `LP:` = `main/src/main/java/com/sedmelluq/discord/lavaplayer/`. `LL:` = `LavalinkServer/src/main/java/lavalink/server/`. `ROT:` = `extensions/youtube-rotator/src/main/java/com/sedmelluq/lava/extensions/youtuberotator/` (in lavaplayer).
- Errors: `SEVERITY` "exact text". "Unknown" for a duration = `9223372036854775807`.
- "Prod": configuration retained for the tests. Clients, in order: `TVHTML5_SIMPLY, MWEB, WEB, ANDROID_VR, WEBEMBEDDED, IOS, ANDROID_MUSIC, ANDROID`. No `pot`, no `oauth`, no `remoteCipher`, no `clientOptions`, no `ratelimit`; built-in source disabled.
- "Deduced": established by following the code, not observed at runtime. "NOT CHECKED": the source alone does not allow a decision.
- "Intended difference": behavior of the Java **not** to copy (security), with the proposed replacement.
- The numbers have deliberate gaps, to add lines without renumbering.

**Contacted hosts** (all to be simulated for a `replay`)

| Host | Purpose |
|---|---|
| `youtubei.googleapis.com` | `/player`, `/search`, `/next`, `/browse`, `/visitor_id` |
| `music.youtube.com` | `/youtubei/v1/search`, client `MUSIC` only |
| `www.youtube.com` | home page (`WEB`), `/embed/`, `/embed/<id>`, player script, `/watch_videos`, OAuth |
| `*.googlevideo.com` | the sound |
| `api.github.com` | version check at startup |
| host of `remoteCipher.url` | remote deciphering, if configured |
| host of `jsUrl` | any host written in the page if the URL is not relative (YT-331) |

---

## 1. Configuration

Everything is under `plugins.youtube`, read once at startup. Environment variables must work too, for example `PLUGINS_YOUTUBE_ENABLED`. The binding of keys by Spring (hyphens, lists) is not in these repositories: NOT CHECKED here, to be proven against the reference.

| ID | Function | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| YT-001 | `enabled` | Boolean, default `true`. `false`: the `youtube` source is not registered. It disappears from `sourceManagers`, encoded `youtube` tracks no longer decode, the plugin's REST endpoints respond 400 (YT-441). The plugin stays listed in `plugins`. The version check (YT-034) still takes place. | P:YoutubeConfig.java:13; P:YoutubePluginLoader.java:59-63,146-148 | rest-diff: `/v4/info` with `enabled: false` |
| YT-002 | `allowSearch` | Boolean, default `true`. `false`: `ytsearch:` and `ytmsearch:` are no longer recognized, the next source is tried. Usual result: `empty`, not an error. | P:YoutubeConfig.java:14; YoutubeAudioSourceManager.java:298-317 | rest-diff: search with `allowSearch: false` |
| YT-003 | `allowDirectVideoIds` | Boolean, default `true`. `false`: a bare 11-character identifier is no longer recognized. URLs and `youtu.be/<id>` still work. | P:YoutubeConfig.java:15; YoutubeAudioSourceManager.java:360-364 | replay: bare identifier, then URL of the same video |
| YT-004 | `allowDirectPlaylistIds` | Boolean, default `true`. `false`: bare `PL…` and `UU…` are no longer recognized. | P:YoutubeConfig.java:16; YoutubeAudioSourceManager.java:366-370 | replay: bare `PL…`, then URL of the same playlist |
| YT-005 | `clients` | List of names, default missing. The order of the list is the order of attempts. Accepted names, **exact case**: `ANDROID`, `ANDROID_MUSIC`, `ANDROID_VR`, `IOS`, `MUSIC`, `TV`, `WEB`, `WEBEMBEDDED`, `MWEB`, `TVHTML5_SIMPLY`. A repeated name creates two clients, tried twice. | P:YoutubeConfig.java:19; P:ClientProvider.java:17-49; P:ClientProviderV4.java:12-22 | replay: order of the requests received by the fake YouTube |
| YT-006 | Unknown name | Ignored, warn log `Failed to resolve {} into a Client`. If no name is valid, the source starts with zero clients: every load returns `null` (next source: `empty` for a search, failure of the `http` source for a URL) and every playback fails with "This video cannot be played" (YT-272). | P:ClientProvider.java:22-31 | rest-diff: `clients: [web]` in lowercase |
| YT-007 | `clients` missing | Warn log `Missing "youtube.clients" or ClientProvider not initialised! Default clients will be used.` then `MUSIC, ANDROID_VR, WEB, WEBEMBEDDED`. These four clients are the variants **without artwork**: `artworkUrl` is `null` everywhere. `clientOptions` is ignored. | P:YoutubePluginLoader.java:161-163; YoutubeAudioSourceManager.java:57-59; clients/skeleton/Client.java:177 | replay: load without a `clients` key, read `artworkUrl` |
| YT-008 | `clientOptions.<NAME>` | Key = exact configuration name of the client (YT-005), not its internal identifier. Four booleans, default `true`. Client missing from the table: everything `true`. Client of the table missing from `clients`: ignored without a message. | P:YoutubePluginLoader.java:80-88; clients/ClientOptions.java:6-9 | replay: options on `WEB_REMIX` (wrong name) and `MUSIC` |
| YT-009 | `….playback` | `false`: the client is no longer used for playback or for `/youtube/stream`. It still loads the metadata. | clients/skeleton/Client.java:210-212; track/YoutubeAudioTrack.java:96-99 | replay: playback with a single allowed client |
| YT-010 | `….videoLoading` | `false`: loading a video fails for this client with "Video loading is disabled for this client". It is a **counted failure**: the loop moves to the next client, and the text appears in the final error. Playback is not affected. | clients/skeleton/NonMusicClient.java:428-430 | replay: only client disabled, read the returned stack trace |
| YT-011 | `….searching` | `false`: "Searching is disabled for this client", counted failure. Exception: for `MUSIC`, the client is discarded **before** the loop, without an error; as the only configured client, the result is `empty`. | clients/skeleton/NonMusicClient.java:452-454; clients/skeleton/MusicClient.java:124-127 | replay: `ytsearch:` and `ytmsearch:` disabled |
| YT-012 | `….playlistLoading` | `false`: "Playlist loading is disabled for this client" for a playlist, "Mix loading is disabled for this client" for a mix. Counted failure. | clients/skeleton/NonMusicClient.java:471-473,500-502 | replay: playlist and mix disabled |
| YT-013 | `pot.token`, `pot.visitorData` | Two strings, default missing, empty string = missing. Both are necessary. Only one: nothing is applied, warn log `Both "youtube.pot.token" and "youtube.pot.visitorData" must be specified and valid for pot to apply.` Effects: YT-390. | P:Pot.java:7-13; P:YoutubePluginLoader.java:171-181 | replay: body of `/player` with and without `pot` |
| YT-014 | `remoteCipher.url` | String, default missing. Present and non-empty: local deciphering is replaced by the remote service. **For us: ignored with a warning (section 7).** Info log `Using remote cipher server with URL "{}"`. Empty string: the line is logged but deciphering **stays local**. | P:YoutubePluginLoader.java:183-186; YoutubeAudioSourceManager.java:161-166 | replay: fake deciphering service, then empty URL |
| YT-015 | `remoteCipher.password`, `.userAgent` | Password: default missing, no `Authorization` header. Agent: default `yt-source`. | P:YoutubeRemoteCipherConfig.java:4-6 | replay: headers received by the fake service |
| YT-016 | `oauth.enabled` | Boolean, default `false`. `false` or missing block: `tv` and `vr` are ignored. | P:YoutubeOauthConfig.java:4; P:YoutubePluginLoader.java:213-216 | replay: `tv` filled, `enabled` missing |
| YT-017 | `oauth.tv.refreshToken`, `.skipInitialization` | Defaults: missing, `false`. Non-empty token: exchanged immediately for an access token (YT-405); a failure **prevents the server from starting** (deduced: exception not caught during construction of the manager). Empty token and `skipInitialization: false`: device flow (YT-400). Empty token and `true`: nothing. | P:YoutubeOauthClientsConfig.java:4-5; P:YoutubePluginLoader.java:220-222; http/YoutubeOauth2Handler.java:47-64 | replay: token rejected at startup |
| YT-018 | `oauth.vr.…` | Same keys, for the Android VR account, distinct from the TV account. `enabled: true` without `tv` or `vr` starts the **TV** flow. With `vr` alone, no TV flow. No flat `oauth.refreshToken` key: the old form is ignored without a message. | P:YoutubePluginLoader.java:216-231 | replay: four `tv`/`vr` combinations |
| YT-019 | OAuth without a compatible client | Warn log `OAuth has been enabled for {} without registering a client that can use it. Please consult https://github.com/lavalink-devs/youtube-source?tab=readme-ov-file#available-clients for a list of OAuth-compatible clients.` with `TV` or `VR`. Compatible: `TV` for TV, `ANDROID_VR` for VR. | YoutubeAudioSourceManager.java:190-206 | replay: `oauth.tv` without a `TV` client |
| YT-020 | Startup log | Info `YouTube source initialised with clients: {} `, internal identifiers joined by `, `, with a trailing space. In prod: `TVHTML5_SIMPLY, MWEB, WEB, ANDROID_VR, WEB_EMBEDDED_PLAYER, IOS, ANDROID_MUSIC, ANDROID`. `ANDROID` adds the warn `ANDROID is broken with no known fix. It is no longer advised to use this client.` | P:YoutubePluginLoader.java:234; clients/Android.java:38-40 | unit: expected log line |

### 1.1 Interactions with the server

| ID | Function | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| YT-021 | Built-in source | `lavalink.server.sources.youtube` is `true` by default. Both sources are called `youtube`. If both are active, the old one is registered **first**: it handles everything, and decodes all `youtube` tracks. The plugin then only serves for what the old one does not recognize. Prod disables it. | LL:config/AudioSourcesConfig.kt:12; LL:config/AudioPlayerConfiguration.kt:116-159,190-193; LP:player/DefaultAudioPlayerManager.java:313-323 | replay: `/v4/info` and `ytsearch:` with both sources |
| YT-022 | Source order | built-in youtube, soundcloud, bandcamp, twitch, vimeo, nico, local, sources provided by other plugins, **plugin YouTube**, http last. An unrecognized YouTube URL therefore ends up in `http`, which downloads the page and fails, with "Unknown file format." as the cause. | LL:config/AudioPlayerConfiguration.kt:160-217 | replay: `/channel/x`, HTML page served in response |
| YT-023 | `youtubeSearchEnabled`, `youtubeConfig` | Only act on the built-in source. No effect on the plugin. | LL:config/AudioPlayerConfiguration.kt:125-143 | replay: `ytsearch:` with `youtubeSearchEnabled: false` |
| YT-024 | `youtubePlaylistLoadLimit` | Taken over by the plugin: maximum number of **pages** per playlist, the first included. Plugin default: 6. `0` and `1` give one page. No effect on mixes and searches. | P:YoutubePluginLoader.java:207-211; clients/skeleton/NonMusicClient.java:49,526 | replay: eight-page playlist, limits 0, 1, 3 |
| YT-025 | `timeouts` | Taken over: connect, connection wait, read, default 3000 ms each. Exceptions: the `/embed/<id>` page (YT-109), without a timeout, and the segments of live streams (YT-290), always 3000 ms. | LL:config/AudioPlayerConfiguration.kt:54-56; LP:tools/io/HttpClientTools.java:40-66,85-96 | replay: fake YouTube that responds in 5 s |
| YT-026 | `httpConfig` (proxy) | **Never** applied to the plugin: only to the `http` source. | LL:config/AudioPlayerConfiguration.kt:199-214; YoutubeAudioSourceManager.java:48 | replay: proxy configured, count its connections |
| YT-027 | `ratelimit` | Taken over if `ipBlocks` is not empty. Empty list: info `Ratelimit config present but no IP blocks were specified, route planner will not initialised.` The plugin creates **its own** planner, distinct from the server's: `/v4/routeplanner/status` and the two `free` endpoints concern the server's, which nothing uses if the built-in source is disabled. | P:YoutubePluginLoader.java:100-109,189-205; LL:config/AudioPlayerConfiguration.kt:222-254 | replay: 429 then `/v4/routeplanner/status` |
| YT-028 | Strategies | `RotateOnBan` (default), `LoadBalance`, `NanoSwitch`, `RotatingNanoSwitch`, case-insensitive. Other value: `Unknown strategy '…'!`. Invalid block: `Invalid IP Block '…', make sure to provide a valid CIDR notation`. Mixed IPv4 and IPv6 blocks: "All Ip Blocks must have the same type for a combined block". `NanoSwitch` below a /64: "Nano IP Route planner requires an IPv6Block which is greater or equal to a /64"; `RotatingNanoSwitch`: "Please use a bigger IPv6 Block!". All prevent startup. Operation: YT-425. | P:YoutubePluginLoader.java:90-98,128-141; LL:config/RateLimitConfig.kt:3-9; ROT:tools/ip/CombinedIpBlock.java:21-26 | rest-diff: startup with unknown strategy |
| YT-029 | `excludedIps` | Addresses never chosen (`NanoSwitch` ignores them). An unresolvable entry: warn `Failed to get excluded IP`, and the **following** ones are no longer excluded. The server, for its part, fails at startup on the same entry. | P:YoutubePluginLoader.java:111-122,136; LL:config/AudioPlayerConfiguration.kt:235 | unit: list with an invalid entry in the middle |
| YT-030 | `retryLimit` | Number of **retries** after the first request. `-1` (default): 10, so 11 requests. `0`: no limit (2147483647). Positive: that value. | P:YoutubePluginLoader.java:193-202; ROT:YoutubeIpRotatorSetup.java:16 | replay: continuous 429, count the requests |
| YT-031 | `searchTriggersFail` | **No effect** on the plugin: all its requests are declared "not a search". A 429 always marks the address. | P:YoutubePluginLoader.java:194-196; ROT:YoutubeIpRotatorSetup.java:76-98 | replay: 429 on `/search` with `false` |
| YT-032 | Version | The plugin reads its version from `yts-version.txt`. It appears in the final error (YT-170), in the `Plugin-Version` header and in `/v4/info`, where the name is `youtube-plugin`. In prod: the full commit. | YoutubeSource.java:14-31; build.gradle.kts:15-19; plugin/build.gradle.kts:11-17 | rest-diff: `/v4/info`, `plugins` array |
| YT-033 | Variants with artwork | Chosen if the `ThumbnailTools` class of lavaplayer 2 exists: always true with Lavalink 4. The clients of `clients` therefore provide `artworkUrl` (except `TV`, which loads nothing). | P:YoutubePluginLoader.java:45-55,71-78 | replay: `artworkUrl` non-null in prod |
| YT-034 | Version check | At startup, **blocking** GET `https://api.github.com/repos/lavalink-devs/youtube-source/releases`, without a timeout, every error ignored. A newer tag (excluding drafts) displays an info banner `YOUTUBE-SOURCE VERSION {} AVAILABLE`. In prod the version starts with `7e11…`, greater than any `1.x` tag: request made, banner never displayed. **Intended difference**: do not make this request; no client sees it. | P:PluginInfo.java:20-60; P:YoutubePluginLoader.java:59-63 | direct: none, decision to record |

---

## 2. Accepted identifiers

Four regular expressions, applied to the **whole** string (`matches()`), case-sensitive. The dot does not match line terminators.

```text
VIDEO     ^(?<v>[a-zA-Z0-9_-]{11})$
PLAYLIST  ^(?<list>(PL|UU)[a-zA-Z0-9_-]+)$
DOMAIN    ^(?:http://|https://|)(?:www\.|m\.|music\.|)youtube\.com/.*
SHORT     ^(?:http://|https://|)(?:(?:www\.|m\.|music\.|)youtube\.com/(?:live|embed|shorts)|(?:www\.|)youtu\.be)/(?<videoId>.*)
```

**Processing order**: `ytsearch:`; `ytmsearch:`; `DOMAIN` with a known path; `VIDEO`; `PLAYLIST`; `SHORT`; otherwise the next source. A string that starts with one of the two prefixes never goes further, even if search is disabled.

| ID | Function | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| YT-050 | `ytsearch:` | Exact prefix, lowercase, at the very start. The rest is stripped of spaces and control characters (code ≤ U+0020) at both ends. Empty rest: `empty`, with no network request. | YoutubeAudioSourceManager.java:54,298-307 | rest-diff: `ytsearch:`, `ytsearch:   `, `YTSEARCH:a` |
| YT-051 | `ytmsearch:` | Same rules. Only the `MUSIC` client accepts it. Without it (the case in production), no client is tried and the result is `empty`, with no error. | YoutubeAudioSourceManager.java:55,308-317; clients/skeleton/NonMusicClient.java:415-417 | replay: `ytmsearch:x` with and without `MUSIC` |
| YT-052 | URL reading | `https://` is added if the identifier does not start with `http://` or `https://`. Parameters separated by `&` **or** `;`, decoded as UTF-8, `+` = space. The first occurrence wins in case of a duplicate. Parameter without `=`: ignored. Empty `list=`: counts as present. | UrlTools.java:16-34 | unit: `v=a;list=b`, duplicates, `v`, `list=` |
| YT-053 | Invalid URL | Only if `DOMAIN` matches: `COMMON` "Not a valid URL: <url>", including `https://` if it was added. The attempt stops there, with no client or next source. Example: a space in the URL. A `youtu.be` URL is not parsed, so it is never rejected. | UrlTools.java:27-33; YoutubeAudioSourceManager.java:321-322 | rest-diff: `watch?v=a b`, space in the URL |
| YT-054 | `/watch?v=` | Path exactly `/watch`, `v` present. Applies to `www.`, `m.`, `music.` and no subdomain. Next: YT-060 to YT-065. | YoutubeAudioSourceManager.java:324-327 | replay: one URL per subdomain |
| YT-055 | `/playlist?list=` | Path exactly `/playlist`. Any list (`PL`, `UU`, `OLAK5uy_`, `LL`…): playlist, **no track selected**. No `LL`/`WL`/`LM` filter here: the request is sent, YouTube answers with an error. | YoutubeAudioSourceManager.java:328-338 | replay: `/playlist` with `list=OLAK5uy_x`, then `list=WL` |
| YT-056 | `/playlist?list=RD…` | Mix. Mix identifier = the whole value; seed video = everything after `RD`, with no check or cut (`RDMMabc…` gives `MMabc…`, `RDCLAK5uy_…` gives `CLAK5uy_…`). This value is sent and is also used to choose the selected track. | YoutubeAudioSourceManager.java:332-335 | replay: `list=RD<id>`, `/next` body |
| YT-057 | `/watch_videos?video_ids=` | GET `https://www.youtube.com/watch_videos?video_ids=<decoded value>`, redirects followed. The **first** redirect address is treated as a new identifier (usually `/watch?v=…&list=TLGG…`, so a playlist with a selected track). No redirect: `SUSPICIOUS` "Unable to process youtube watch_videos link", cause "Expected youtube to redirect watch_videos link to a watch?v={id}&list={list_id} link, but it did not redirect at all". Code other than 200, 203, 206: "Invalid status code for playlist response: N". An error here stops the load. | YoutubeAudioSourceManager.java:339-356 | replay: redirect, direct 200, 404 |
| YT-058 | Bare identifier | 11 characters of `[a-zA-Z0-9_-]`: video. Tested before the playlist: `PLabcdefghi` (11 characters) is a video, unless `allowDirectVideoIds: false`. | YoutubeAudioSourceManager.java:360-364 | replay: `PLabcdefghi` with and without the option |
| YT-059 | Bare playlist | Starts with `PL` or `UU`: playlist with no selected track. Bare `RD…`, `OLAK5uy_…`, `FL…`: not recognized. | YoutubeAudioSourceManager.java:366-370 | replay: bare `PL…`, `RD…` |
| YT-060 | Short forms | `youtu.be/`, `www.youtu.be/`, and `/live/`, `/embed/`, `/shorts/` on the four domains. Everything after the slash is taken, then cut to 11. **Parameters are ignored**, `list` included: `youtu.be/<id>?list=PL…` loads the video alone. | YoutubeAudioSourceManager.java:372-376 | replay: `youtu.be/<id>?list=PL…&t=3`, `/player` body |
| YT-061 | Cut to 11 | For `v=` and the short forms, only the first 11 characters count. `v=<id>xyz` loads `<id>`. | YoutubeAudioSourceManager.java:386 | replay: identifier followed by text |
| YT-062 | Invalid identifier | Fewer than 11 characters, or a forbidden character in the first 11: `empty`, with no request **or next source**. | YoutubeAudioSourceManager.java:388-389 | rest-diff: `watch?v=abc`, then `youtu.be/` with no identifier |
| YT-063 | `v` + `list=RD…` | Mix, seed video = `v` cut to 11. The selected track is this video. | YoutubeAudioSourceManager.java:390-395 | replay: `watch?v=<id>&list=RD<id>`, `/next` body |
| YT-064 | `v` + `list=LL…`, `WL…`, `LM…` | Private list: `list` is ignored, the video alone is loaded. | YoutubeAudioSourceManager.java:397-404 | replay: `watch?v=<id>&list=WL`, no `/browse` request |
| YT-065 | `v` + other `list` | Playlist, with `v` as the selected track if it is in the loaded pages. Even an empty `list=` goes through here (fails on the YouTube side). | YoutubeAudioSourceManager.java:397-400 | replay: track on page 1, on page 7, missing |
| YT-066 | Selected track | First track whose identifier is equal. Lavalink returns its index, `-1` if it is missing. Only three cases produce one: `v` + `list`, `v` + mix, `/playlist?list=RD…`. | clients/skeleton/Client.java:131-139; LL:util/util.kt:78-80 | replay: `selectedTrack` in the three cases |
| YT-067 | `t`, `index`, `start`, `si`, `pp` | Never read. The track starts at 0 and the playlist is not offset. | YoutubeAudioSourceManager.java:297-405 | replay: `watch?v=<id>&t=90&index=4`, returned position |
| YT-068 | Unrecognized forms | Passed to the next source, so to `http` (YT-022): `/watch?list=…` without `v`, `/watch/`, `/v/<id>`, `/e/<id>`, `/channel/…`, `/@name`, `/results?…`, `/browse/…`, `youtube-nocookie.com`, `gaming.youtube.com`, `HTTPS://…` in uppercase. | YoutubeAudioSourceManager.java:63-72,379 | replay: the whole list, HTML page served |
| YT-069 | `/embed/videoseries?list=PL…` | `videoseries` has 11 valid characters: it is loaded as **the video** `videoseries`, which does not exist. | YoutubeAudioSourceManager.java:372-376 | replay: this URL, `/player` body |
| YT-070 | Client filter | Before each attempt, the client examines the **literal** identifier received by the API, not the parsed URL. It is skipped without an error if it rejects it. Rules in table 3.1, column "Accepts". | YoutubeAudioSourceManager.java:249-252 | replay: `ytsearch:list=x`, clients queried |
| YT-071 | Consequences of the filter | `ytsearch:… list= …` excludes `TVHTML5_SIMPLY` and `ANDROID_MUSIC`. A bare `PL…` playlist or a `watch_videos` link does not contain `list=`: `TVHTML5_SIMPLY` is tried first, and `WEBEMBEDDED` and `ANDROID_MUSIC` fail with "This client cannot load playlists". | clients/TvHtml5Simply.java:49-51; clients/WebEmbedded.java:83-85; clients/AndroidMusic.java:118-122 | replay: bare `PL…`, client order |
| YT-072 | No global second attempt | The code plans to start again after a network error, but only if a `FriendlyException` carries this error as its direct cause. No path produces one: **do not implement**. The real retries are in 8.1. | YoutubeAudioSourceManager.java:220-231; AllClientsFailedException.java:20 | replay: network outage, count the requests |

---

## 3. Clients

A "client" is an identity borrowed from a YouTube application. Each has its own JSON responses, formats and blocks. The plugin tries them in configuration order.

### 3.1 Comparison table

**Identity sent.** All the fields below are in `context.client` unless stated otherwise.

| Configuration name | `clientName` = identifier in messages | `clientVersion` | Other fields | `User-Agent` | `params` of `/player` | Source |
|---|---|---|---|---|---|---|
| `ANDROID` | `ANDROID` | `21.02.35` | `androidSdkVersion: 30`; `context.user.lockedSafetyMode: false` | `com.google.android.youtube/21.02.35 (Linux; U; Android 11) gzip` | none | clients/Android.java:15-23,49-53 |
| `ANDROID_MUSIC` | `ANDROID_MUSIC` | `7.27.52` | — | `com.google.android.apps.youtube.music/7.27.52 (Linux; U; Android 11) gzip` | `CgIIAdgDAQ%3D%3D` | clients/AndroidMusic.java:22-27,43-47 |
| `ANDROID_VR` | `ANDROID_VR` | `1.64.34` | `androidSdkVersion: 29`, `deviceMake: "Pico"`, `deviceModel: "A8110"`, `osName: "Android"`, `osVersion: "10"` | `com.google.android.apps.youtube.vr.pico/1.64.34 (Linux; U; Android 10; en_US; A8110 Build/5.13.7) gzip` | none | clients/AndroidVr.java:10-21 |
| `IOS` | `IOS` | `21.32.4` | `context.user.lockedSafetyMode: false` | `com.google.ios.youtube/21.32.4 (iPhone16,2; U; CPU iOS 18_1_0 like Mac OS X;)` | `2AMB` | clients/Ios.java:9-15,60-64 |
| `MUSIC` | `WEB_REMIX` | `1.20240724.00.00` | — | default | never called | clients/Music.java:8-10 |
| `MWEB` | `MWEB` | `2.20240726.11.00` | — | default | `2AMB` | clients/MWeb.java:18-20 |
| `TV` | `TVHTML5` | `7.20250319.10.00` | — | `Mozilla/5.0 (PlayStation; PlayStation 4/12.00) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/16.0 Safari/605.1.15` | `2AMB` | clients/Tv.java:16-19 |
| `TVHTML5_SIMPLY` | `TVHTML5_SIMPLY` | `1.0` | at the root: `attestationRequest: {"omitBotguardData": true}` | default | `2AMB` | clients/TvHtml5Simply.java:15-18 |
| `WEB` | `WEB` | `2.20250403.01.00`, then the version read on youtube.com | `context.user.lockedSafetyMode: false` | default | `2AMB` | clients/Web.java:36-39 |
| `WEBEMBEDDED` | `WEB_EMBEDDED_PLAYER` | `1.20250401.01.00` | `context.user.lockedSafetyMode: false` | default | `2AMB` | clients/WebEmbedded.java:20-23 |

"Default": the agent of the Java HTTP library, `Apache-HttpClient/4.5.14 (Java/<version>)` (YT-381). `2AMB` and `CgIIAdgDAQ%3D%3D` are sent as is (clients/skeleton/NonMusicClient.java:46-47).

**Capabilities.**

| Name | Accepts the identifier if… | Video | Search | Playlist | Mix | Playback | Script required | Embedded | OAuth | Opus (README) | What it is for |
|---|---|---|---|---|---|---|---|---|---|---|---|
| `ANDROID` | not `ytmsearch:` | yes | yes | yes | yes | yes | no | no | no | yes | Fallback. "Heavily restricted, frequently dysfunctional". |
| `ANDROID_MUSIC` | not `ytmsearch:`, and (no `list=` or contains `list=RD`) | yes | yes | no | yes | yes, without live streams (README) | no | no | no | yes | URLs readable without JavaScript. |
| `ANDROID_VR` | not `ytmsearch:` | yes | yes | yes | yes | yes | no | no | VR | yes | URLs readable without JavaScript; account possible. |
| `IOS` | not `ytmsearch:` | yes | yes | yes | yes | yes | no | no | no | **no** | No JavaScript, but everything is transcoded from AAC. |
| `MUSIC` | starts with `ytmsearch:` and `searching` enabled | no | music | no | no | no | — | no | no | no | The only one that handles `ytmsearch:`. |
| `MWEB` | not `ytmsearch:` | yes | yes | yes | yes | yes | yes | no | no | yes | Like `WEB`, without the home page. |
| `TV` | never | no | no | no | no | yes | yes | no | TV | yes | Playback with an account, age included. |
| `TVHTML5_SIMPLY` | not `ytmsearch:`, no `list=` | yes | yes | only YT-071 | no: a mix URL contains `list=` (the README says yes) | yes | yes | yes | no | yes | First in production. |
| `WEB` | not `ytmsearch:` | yes | yes | yes | yes | yes | yes | no | no | yes | Full metadata, version updates by itself; `pot`. |
| `WEBEMBEDDED` | neither `ytsearch:`, nor `ytmsearch:`, nor `list=` | yes | no | no | no | yes | yes | yes | no | yes | Some age-restricted videos; `pot`. |

Sources of the capabilities: `canHandleRequest`, `isEmbedded`, `supportsOAuth`, `requirePlayerScript` and the `load…` methods of each class; "README" columns: README.md:187-202.

**Actual order in production**, once the filters are applied:

| Request | Clients tried, in order |
|---|---|
| `ytsearch:text` | `TVHTML5_SIMPLY`, `MWEB`, `WEB`, `ANDROID_VR`, `IOS`, `ANDROID_MUSIC`, `ANDROID` |
| `watch?v=<id>`, `youtu.be`, bare identifier | all eight, in configuration order |
| `playlist?list=PL…`, `watch?v=…&list=PL…` | `MWEB`, `WEB`, `ANDROID_VR`, `IOS`, `ANDROID` |
| `playlist?list=RD…`, `watch?v=…&list=RD…` | `MWEB`, `WEB`, `ANDROID_VR`, `IOS`, `ANDROID_MUSIC`, `ANDROID` |
| bare `PL…`, `watch_videos` | all eight |
| track playback | all eight |

### 3.2 Requests

`/player` body for `TVHTML5_SIMPLY`, first client in production:

```json
{
  "context": {
    "client": {"clientName": "TVHTML5_SIMPLY", "clientVersion": "1.0", "clientScreen": "EMBED"},
    "thirdParty": {"embedUrl": "https://google.com"}
  },
  "attestationRequest": {"omitBotguardData": true},
  "videoId": "<id>",
  "racyCheckOk": true,
  "contentCheckOk": true,
  "params": "2AMB",
  "playbackContext": {"contentPlaybackContext": {"encryptedHostFlags": "<if found>", "signatureTimestamp": "20403"}}
}
```

The order of the JSON keys comes from a Java hash table: compare bodies as objects, never as bytes.

| ID | Function | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| YT-100 | Endpoints | `POST https://youtubei.googleapis.com/youtubei/v1/{player,search,next,browse}?prettyPrint=false`. `MUSIC`: `POST https://music.youtube.com/youtubei/v1/search?prettyPrint=false`. **No API key**, for any client. | clients/skeleton/Client.java:32-40; clients/skeleton/NonMusicClient.java:236 | replay: log of URLs received |
| YT-101 | Headers | `Content-Type: text/plain; charset=UTF-8` on JSON bodies (`StringEntity` default), not `application/json`. No `Origin`, `Referer` or `X-Youtube-Client-Name`. Exception: `MUSIC` sends `Referer: music.youtube.com`. The rest: 8.1. | clients/skeleton/NonMusicClient.java:152-153,236-237; clients/skeleton/MusicClient.java:41-43 | replay: headers received, one client per type |
| YT-102 | Response check | Code other than 200, 203, 206: "Invalid status code for <context>: <code>". `Content-Type` that does not start exactly with `application/json`: "Expected JSON content type, got <type> EID: <uuid>, responseContent<redacted>" and the whole body in a warn. `MUSIC` does not check the type. Contexts: `player api response`, `search response`, `mix response`, `playlist response`, `search music response`, `client config fetch`, `fetch player script (embed)`, `youtube visitor id`, `device code fetch`, `oauth2 token fetch`. In the final error (YT-170), the first text is bare for `player api response`; it is preceded by `java.io.IOException: ` for `search response`, `playlist response`, `search music response`, `client config fetch` and `fetch player script (embed)`; for `mix response`, see YT-233. | clients/skeleton/NonMusicClient.java:62-82,239-243,297-301; LP:tools/io/HttpClientTools.java:164-170,190-205; LP:tools/ExceptionTools.java:63-69,128-138 | replay: 400, 429, 500, HTML page with 200 |
| YT-103 | Language and country | `hl`, `gl`, `timeZone` are **never** sent. Titles and failure reasons arrive in the language YouTube chooses; the text comparisons of 4.2 assume English. | clients/ClientConfig.java:144-164 (no call with these fields) | replay: bodies received, fields missing |
| YT-104 | `/player`: fields | Root: `videoId`, `racyCheckOk: true`, `contentCheckOk: true`, and `params` if the client has one. | clients/skeleton/NonMusicClient.java:124-132 | replay: `/player` body per client |
| YT-105 | `/player`: `EMBED` | For every client **without** OAuth (so all except `ANDROID_VR` and `TV`): `context.client.clientScreen: "EMBED"` and `context.thirdParty.embedUrl: "https://google.com"`. The code means to remove them on the "not embeddable" retry (YT-157). | clients/skeleton/NonMusicClient.java:117-122 | replay: `/player` body per client |
| YT-106 | `EMBED` leak | The configuration is shallow-copied: `context` is shared with the static template. From a client's first `/player` on, `EMBED` and `thirdParty` stay in **all** its requests (`/search`, `/next`, `/browse`, retry of YT-157, and `/visitor_id` for `ANDROID`) until the server stops. So a search before and after a first playback does not send the same body. Choose: reproduce it, or set `EMBED` everywhere from the start (steady state of the reference). | clients/ClientConfig.java:61-63,109-126,150-156; clients/skeleton/NonMusicClient.java:115-122 | replay: `/search`, then `/player`, then `/search` |
| YT-107 | `/player`: script | "Script required" clients: `playbackContext.contentPlaybackContext.signatureTimestamp`, a **string** of digits. Getting this value costs two GETs when the cache is empty (YT-330). The other clients do not send it. | clients/skeleton/NonMusicClient.java:144-150; clients/ClientConfig.java:128-133 | replay: JSON type of the field |
| YT-108 | `/player`: embedded clients | `TVHTML5_SIMPLY` and `WEBEMBEDDED`: before **each** `/player`, GET `https://www.youtube.com/embed/<id>`. First occurrence of `"encryptedHostFlags":"([^"]+)"` copied into `contentPlaybackContext.encryptedHostFlags`. Nothing found or network error: field missing, processing continues. The HTTP code is not checked. | clients/skeleton/NonMusicClient.java:134-140,196-225 | replay: page with, without the field, 404 |
| YT-109 | GET `/embed/<id>`: particulars | Done by a **separate** HTTP client, created and closed on each call: no response timeout, no IP address rotation, agent `Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36`. A YouTube that does not answer blocks the load forever. **Intended difference**: same timeout and same client as the rest. | clients/skeleton/NonMusicClient.java:204-222 | replay: `/embed/<id>` that does not answer |
| YT-110 | `/search` | Root: `query` (text as is), `params: "EgIQAfABAQ=="` (videos only, without the warning filter). A single page. | clients/skeleton/Client.java:42-44; clients/skeleton/NonMusicClient.java:227-244 | replay: `/search` body |
| YT-111 | `/next` | Root: `videoId` and `playlistId`. | clients/skeleton/NonMusicClient.java:260-277 | replay: `/next` body |
| YT-112 | `/browse` | First page: `browseId: "VL" + list`. Following ones: `continuation: "<token>"`, without `browseId`. | clients/skeleton/NonMusicClient.java:287-302,526-542 | replay: three-page playlist |
| YT-113 | `MUSIC`: search | Root: `query`, `params: "Eg-KAQwIARAAGAAgACgAMABqChADEAQQCRAFEAo="`. | clients/skeleton/Client.java:45; clients/skeleton/MusicClient.java:34-43 | replay: body received by `music.youtube.com` |
| YT-114 | What is not sent | No `cpn`, no statistics call (`/api/stats/…`), no `contentPlaybackContext.referer`. | clients/ClientConfig.java:14-16; exhaustive search for `cpn` and `stats` | replay: full log of a playback |

### 3.3 Particulars of certain clients

| ID | Function | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| YT-117 | `WEB`: version read online | Before its first request, GET `https://www.youtube.com`. First match of `ytcfg\.set\((\{.+})\);` (dot without line terminators, greedy), read as JSON. A non-empty `INNERTUBE_CONTEXT.client.clientVersion` replaces the version for **the whole life of the process**. The page's `visitorData` is ignored. | clients/Web.java:34,69-138 | replay: home page with another version |
| YT-118 | `WEB`: failures of this read | HTTP or network error: the client fails ("Invalid status code for client config fetch: N") and retries on the next request. Page read but regex without a result: warn `Unable to find youtube client config in base page, html: {}` with the whole page, original version kept, never tried again. `INNERTUBE_API_KEY` or `clientVersion` missing: `NullPointerException`, so client failure, only once; after that the original version is used. | clients/Web.java:70-90,108-112,121-135 | replay: 500, page without `ytcfg`, incomplete JSON |
| YT-119 | `MWEB` | Inherits from `WEB`: pagination, `pot=`, `params`. Does not read the home page; fixed version. | clients/MWeb.java:17-35 | replay: no request to the home page |
| YT-120 | `ANDROID` | Warn log at creation (YT-020). `ANDROID_MUSIC` and `ANDROID_VR`, which inherit from it, do not print it. | clients/Android.java:35-41 | unit: expected log line |
| YT-121 | `TV` | Rejects every load: it never appears in the loading loop, only at playback. The planned warn `!!! You are using an OAuth-enabled client without a valid OAuth token! This client may not play videos!` is never printed: the test is placed after the filter that excludes `TV` (inferred). | clients/Tv.java:49-52; YoutubeAudioSourceManager.java:249-260 | replay: `clients: [TV, WEB]`, clients queried |
| YT-122 | Explicit rejections | `COMMON`: "This client cannot load playlists" (`WEBEMBEDDED`, `ANDROID_MUSIC`, `TV`), "This client cannot load searches" and "This client cannot load mixes" (`WEBEMBEDDED`), "This client cannot load videos", "This client cannot load mixes" and "This client cannot search" (`TV`), "This client cannot search music" (all except `MUSIC`). Only the first one is reachable, through YT-071. | clients/WebEmbedded.java:87-111; clients/AndroidMusic.java:130-138; clients/Tv.java:65-90; clients/skeleton/NonMusicClient.java:553-559 | replay: bare `PL…` with `WEBEMBEDDED` alone |
| YT-123 | Cost of a first load | `watch?v=` in production, empty cache: GET `/embed/<id>`, GET `/embed/`, GET of the script, POST `/player`; four requests in series. After that: GET `/embed/<id>` and POST `/player`. | YT-107, YT-108, YT-330 | replay: ordered log of requests |

---

## 4. Client order, failover, errors

### 4.1 Loading loop

| ID | Function | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| YT-150 | Loop | For each configured client, in order: filter (YT-070), then attempt. The first non-null result stops the loop. One client at a time, never in parallel. | YoutubeAudioSourceManager.java:249-278 | replay: two clients failing, the third answers |
| YT-151 | Empty result | "No result" is a **non-null** result: an empty search on the first client gives `empty` right away, without trying the following ones. In production, a JSON change on `TVHTML5_SIMPLY` would therefore turn all searches into `empty`, with no error. | clients/skeleton/NonMusicClient.java:459-461; YoutubeAudioSourceManager.java:275-277 | replay: `/search` empty then full on two clients |
| YT-152 | Failure of a client | Any exception, even an internal one, is kept and the loop continues. Exceptions: YT-153 and the errors raised before the loop (YT-053, YT-057). | YoutubeAudioSourceManager.java:266-273 | replay: one error type per client |
| YT-153 | Only immediate stop | Private video (YT-164). The load stops with `COMMON` "This is a private video.". | YoutubeAudioSourceManager.java:268-269; CannotBeLoaded.java:14-16 | replay: private `LOGIN_REQUIRED`, without `videoDetails` |
| YT-154 | Failure then success | The previous failures are not returned to the API client, only to the debug log. | YoutubeAudioSourceManager.java:283-293 | replay: first client failing, response unchanged |
| YT-155 | No client accepts | Result `null`, next source. No error. | YoutubeAudioSourceManager.java:249-252,293 | rest-diff: `ytmsearch:x` in production |

### 4.2 Playability statuses

The status is read in `playabilityStatus`. "Detailed reason" = `errorScreen.playerErrorMessageRenderer.subreason`, `simpleText`, otherwise the `runs` joined with line breaks; failing that, `reason` (clients/skeleton/Client.java:112-129). Except for YT-164, each error moves on to the next client.

| ID | Function | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| YT-156 | When it is checked | **Playback**: always. **Loading** of a video: only if `videoDetails` is missing from the response. So a blocked, age-restricted or upcoming video loads without an error as soon as YouTube returns `videoDetails`, and fails only at playback. | clients/skeleton/NonMusicClient.java:159-163,432; clients/skeleton/StreamingNonMusicClient.java:35 | replay: `UNPLAYABLE` with then without `videoDetails` |
| YT-157 | `UNPLAYABLE`, video not embeddable | Detailed reason containing "Playback on other websites has been disabled by the video owner". First pass: second `/player` request, also checked; a second rejection returns the reason, `COMMON`. Embedded client (`TVHTML5_SIMPLY`, `WEBEMBEDDED`): no second request, `COMMON` "Loading information for video failed". The second request was supposed to be sent without `EMBED`, but it stays in it (YT-106). | clients/skeleton/Client.java:75-77; clients/skeleton/NonMusicClient.java:165-177 | replay: rejection then `OK`, count the `/player` |
| YT-158 | `OK` | Continue. | clients/skeleton/Client.java:57-58 | replay: full `/player`, status `OK` |
| YT-159 | Block or `status` missing | "No playability status block." (internal error, without severity). | clients/skeleton/Client.java:50-54 | replay: `/player` without `playabilityStatus` |
| YT-160 | `ERROR` | `COMMON`, `reason` as is (usually "This video is unavailable", NOT CHECKED). Does **not** stop the loop: a deleted video costs one attempt per client. | clients/skeleton/Client.java:59-66 | replay: `ERROR` on all clients |
| YT-161 | `UNPLAYABLE` | Detailed reason, `COMMON`. Without a reason: `SUSPICIOUS` "This video is unplayable.". A **region** block ends up here: no special handling, it is YouTube's text. | clients/skeleton/Client.java:67-79 | replay: region reason, reason missing |
| YT-162 | `LOGIN_REQUIRED`, age limit | `reason` contains "This video may be inappropriate for some users": `SUSPICIOUS` "This video requires age verification.". | clients/skeleton/Client.java:87-89 | replay: `LOGIN_REQUIRED` with this text |
| YT-163 | `LOGIN_REQUIRED`, other | `COMMON` "This video requires login.". YouTube's text ("Sign in to confirm you're not a bot") is **lost**. | clients/skeleton/Client.java:91-96 | replay: `LOGIN_REQUIRED` with the anti-bot reason |
| YT-164 | `LOGIN_REQUIRED`, private | `reason` contains "This video is private": stop of the whole loop, `COMMON` "This is a private video.". | clients/skeleton/Client.java:80-85 | replay: this text on the first client |
| YT-165 | `CONTENT_CHECK_REQUIRED` | `COMMON`, detailed reason. | clients/skeleton/Client.java:97-98 | replay: this status with its detailed reason |
| YT-166 | `LIVE_STREAM_OFFLINE` | `errorScreen.ypcTrailerRenderer` present: `COMMON` "This trailer cannot be loaded.". Otherwise `COMMON`, detailed reason. | clients/skeleton/Client.java:99-106 | replay: upcoming live stream, trailer |
| YT-167 | Other status | `COMMON` "This video cannot be viewed anonymously.". | clients/skeleton/Client.java:107-108 | replay: status `AGE_CHECK_REQUIRED` on all clients |
| YT-168 | Inconsistent response | `videoDetails` missing with an `OK` status: `SUSPICIOUS` "Loading information for video failed". After a second request (YT-157), it is the **first** response that is tested: the failure happens even if the second one is complete. Different `videoDetails.videoId`: `SUSPICIOUS` "The video returned is not what was requested.". | clients/skeleton/NonMusicClient.java:155-157,180-191 | replay: swapped identifier, `videoDetails` missing |

### 4.3 Final text and what the API client receives

Text produced when all clients fail (line breaks `\n`, tab before `at`):

```text
(yts.version: 7e11ffa8e378047f92cf6f61306be769d3bddb80) All clients failed to load the item.

Client [TVHTML5_SIMPLY] failed: This video requires login.
	at dev.lavalink.youtube.clients.skeleton.Client.getPlayabilityStatus(Client.java:96)
	at …
	at …
	at …
	at …

Client [MWEB] failed: Invalid status code for player api response: 429
	at …
```

| ID | Function | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| YT-170 | Final error | Severity `SUSPICIOUS`, without a cause. First line `(yts.version: <version>) All clients failed to load the item.`, then for each client **tried and failed**, in order: an empty line, `Client [<identifier>] failed: <message>`, then at most 5 stack lines. Null Java message: the word `null`. The identifier is the internal one (`WEB_EMBEDDED_PLAYER`, `TVHTML5`, `WEB_REMIX`). | AllClientsFailedException.java:19-42; ClientException.java:15-18 | replay: three clients failing, compare without the `at` lines |
| YT-171 | Nested causes | For each cause, up to three levels: `Caused by: ` then, on the next line, 5 stack lines. **Neither the class nor the message** of the cause appears. | ClientException.java:26-49 | unit: exception with four levels |
| YT-172 | Stack lines in Rust | Impossible to reproduce identically. Keep the first line and the `Client [...] failed: ...` lines exact, omit `at …`. A bot can classify failures by looking for words in `message` and `cause`, in this order: country, login required, unavailable, rejection (`all clients failed`, 401, 403, 429), dropped connection. | AJO-032 | unit: run both texts through these regexes |
| YT-173 | `/v4/loadtracks` | Every load error is rewrapped. Response 200, `loadType: "error"`, `data.message` = "Something went wrong while looking up the track.", `severity: "fault"`, `cause` = `com.sedmelluq.discord.lavaplayer.tools.FriendlyException: Something went wrong while looking up the track.`. YouTube's text is only in `causeStackTrace`, after `Caused by: `. | LL:util/loading.kt:14-25; LL:util/util.kt:155-160; LL:player/AudioLoaderRestHandler.kt:60-66 | replay: private video, then all failing |
| YT-174 | Event at playback | `TrackExceptionEvent`: `message` and `severity` of the error (not rewrapped if it is a `FriendlyException`), `cause` = class and message of the deepest cause, `causeStackTrace` = its stack. For YT-170, `cause` = `dev.lavalink.youtube.AllClientsFailedException: (yts.version: …`. Followed by `TrackEndEvent`, reason `loadFailed` if no frame has been sent. | LL:player/EventEmitter.kt:78-89; LP:track/playback/LocalAudioTrackExecutor.java:112-127 | replay: failing playback, events received |
| YT-175 | Logs | Loading: error `Failed to load track for identifier <id>` with the stack. Playback: warn `Suspicious exception for playback of <id>` for `SUSPICIOUS`, error `Error in playback of <id>` for `FAULT`, debug for `COMMON`. | LL:player/AudioLoaderRestHandler.kt:63; LP:tools/ExceptionTools.java:109-122 | unit: three expected log lines |

---

## 5. Metadata

JSON reading: a missing path gives "null", never an error; a number written as a string is accepted where a number is expected; an object read as text returns its raw JSON (LP:tools/JsonBrowser.java:51-71,207-262). Comments and unquoted keys are tolerated (line 332).

### 5.1 Fields of a track

| ID | Function | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| YT-200 | Constant fields | `sourceName: "youtube"`; `uri` = `https://www.youtube.com/watch?v=<id>`, even for a short, a live stream or YouTube Music; `isrc: null`, always; `isSeekable: true`, **even for a live stream**; `position: 0`; `pluginInfo: {}`. | clients/skeleton/Client.java:32,177; V2:skeleton/NonMusicClientWithThumbnail.java:21; track/YoutubeAudioTrack.java:268-271; LL:util/util.kt:51-76 | replay: video, short, live stream |
| YT-201 | Video alone | Title `videoDetails.title`. Author `videoDetails.author`, otherwise `Unknown artist`. Identifier: the one that was requested. | clients/skeleton/NonMusicClient.java:432-445 | replay: full `/player`, then without `author` |
| YT-202 | Duration | `videoDetails.lengthSeconds` × 1000. Missing or `0`: unknown (9223372036854775807). The duration announced at load is therefore rounded to the second; at playback, it is replaced by the one from the container. | track/TemporalInfo.java:25-45; LP:tools/Units.java:15-23 | replay: 0, missing, 213 |
| YT-203 | Live stream | `isStream` = `videoDetails.isLive` is `true`. Then duration unknown, even if `lengthSeconds` exists (premiere in progress). `isLiveContent` (past live stream) and `liveStreamability` do **not** count. | track/TemporalInfo.java:29-45 | replay: live stream, rebroadcast, premiere |
| YT-204 | Artwork, clients other than `MUSIC` | Last entry of `thumbnail.thumbnails[]` of the item (or of `videoDetails`), **only** if its URL contains `maxresdefault`, parameters included. Otherwise `https://i.ytimg.com/vi/<id>/mqdefault.jpg`. In practice: large image for a video alone, `mqdefault` for a search or a playlist (NOT CHECKED on the real YouTube). | LP:tools/ThumbnailTools.java:17-29; V2:skeleton/NonMusicClientWithThumbnail.java:20-21 | replay: `maxresdefault` last, then first |
| YT-205 | Artwork, `MUSIC` | `musicResponsiveListItemRenderer.thumbnail.musicThumbnailRenderer.thumbnail.thumbnails[0].url`, everything after the first `=` replaced by `=w1000-h1000` (URL without `=` unchanged). Missing: `mqdefault.jpg` as above. | LP:tools/ThumbnailTools.java:7-15; V2:MusicWithThumbnail.java:28-30 | replay: URL with and without `=` |

### 5.2 Search

| ID | Function | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| YT-210 | Result | `loadType: "search"`, `data` = list of tracks. The internal name "Search results for: …" is not visible. No cap: everything the first page contains. Empty list: `empty` (YT-151). | clients/skeleton/NonMusicClient.java:448-464; LL:player/AudioLoaderRestHandler.kt:77-86 | replay: page of 20 videos |
| YT-211 | Where the results are | Table below. **All** sections are read, in order; items of another type (channels, ads, playlists) are ignored. | clients/skeleton/NonMusicClient.java:246-258; clients/Web.java:159-174; clients/MWeb.java:37-50; clients/AndroidMusic.java:69-81 | replay: one page per client, with an ad in the middle |
| YT-212 | Ignored item | `lengthText` missing (so **live streams and upcoming videos never appear** in a search) or `unplayableText` present. | clients/skeleton/NonMusicClient.java:390-391 | replay: live stream in the middle of the results |
| YT-213 | Title | `headline` if present, otherwise `title`; `runs[0].text` then `simpleText`. Only the **first** piece is taken: a title split into several `runs` is truncated. | clients/skeleton/NonMusicClient.java:393-395 | replay: title in two `runs` |
| YT-214 | Author | `longBylineText.runs[0].text`, otherwise `shortBylineText.runs[0].text`, otherwise `Unknown artist`. | clients/skeleton/NonMusicClient.java:396-404 | replay: the three cases |
| YT-215 | Duration | `lengthText.runs[0].text`, otherwise `lengthText.simpleText`. Split on `:` and `.`, base 60: `1:02:03` = 3723000. A non-numeric piece makes **the whole client** fail, not only the item. | clients/skeleton/NonMusicClient.java:406-409; LP:tools/DataFormatTools.java:151-159 | unit: `3:07`, `1:02:03`, `3.07`, `LIVE` |
| YT-216 | `ANDROID_MUSIC` | General rule first. Otherwise, from the card: identifier `onTap.watchEndpoint.videoId` (missing: ignored), author `menu.menuRenderer.title.musicMenuTitleRenderer.secondaryText.runs[0].text`, duration `…runs[2].text`. Gives at most one track per card, often only one in all (inferred). | clients/AndroidMusic.java:83-115 | replay: response with a `musicCardShelfRenderer` card |
| YT-217 | `ytmsearch:` | First tab, first section that has `musicShelfRenderer`, its `contents[]`. Per row: title and identifier in `flexColumns[0]`, `…text.runs[0]` (`navigationEndpoint.watchEndpoint.videoId`); author = first piece of `flexColumns[1]`; duration = **last** piece. Row ignored: no columns, no identifier, last piece carrying a link. Second column empty: the whole client fails. | clients/skeleton/MusicClient.java:53-122 | replay: song, artist, album mixed |

| Client | Search sections | Item |
|---|---|---|
| `ANDROID`, `ANDROID_VR`, `IOS`, `TVHTML5_SIMPLY` | `contents.sectionListRenderer.contents[].itemSectionRenderer.contents[]` | `compactVideoRenderer` |
| `MWEB` | same path | `videoWithContextRenderer` |
| `WEB` | `contents.twoColumnSearchResultsRenderer.primaryContents.sectionListRenderer.contents[].itemSectionRenderer.contents[]` | `videoRenderer` |
| `ANDROID_MUSIC` | `contents.tabbedSearchResultsRenderer.tabs[].tabRenderer.content.sectionListRenderer.contents[]` | `musicCardShelfRenderer` |
| `MUSIC` | `contents.tabbedSearchResultsRenderer.tabs[0].tabRenderer.content.sectionListRenderer.contents[]` | `musicShelfRenderer.contents[].musicResponsiveListItemRenderer` |

### 5.3 Playlist

| ID | Function | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| YT-220 | Announced error | First entry of `alerts[]` whose `alertRenderer.type` is `ERROR`: `COMMON`, text `text.simpleText`, otherwise the `runs` concatenated. Checked before everything else. Client failure, the following ones are tried. | clients/skeleton/NonMusicClient.java:304-325,505-509 | replay: private or unknown playlist |
| YT-221 | Name | Paths below. Missing: "Failed to extract playlist name", client failure, even if the tracks are readable. | clients/skeleton/NonMusicClient.java:511-516 | replay: response without a name |
| YT-222 | Pages | At most 6 by default (YT-024), the first one included; about 100 tracks per page, so 600 (NOT CHECKED on the real YouTube). Pages follow one another in series. Beyond that: cut without a message. A following page in error makes **the whole client** fail, and the tracks already read are lost. | clients/skeleton/NonMusicClient.java:523-542 | replay: 8 pages, then error on page 3 |
| YT-223 | Kept track | `isPlayable` present (its value is not read: `false` is kept) and `shortBylineText` present. Otherwise ignored without a message: video deleted, private or blocked in the region. | clients/skeleton/NonMusicClient.java:367-381 | replay: `isPlayable` missing, `false`, `true` |
| YT-224 | Fields | Title `title.simpleText` then `title.runs[0].text` (**reverse** order from search). Author `shortBylineText.runs[0].text`, otherwise `Unknown artist`. Duration `lengthSeconds` × 1000, missing: unknown. `isStream: false` always, even for a live stream: it will play like a video of unknown size (YT-265). | clients/skeleton/NonMusicClient.java:374-379 | replay: live stream in a playlist |
| YT-225 | `TVHTML5_SIMPLY` | `videoRenderer` items. Ignored without an author (`shortBylineText`, otherwise `longBylineText`) or without an identifier. `isPlayable` is not checked. Duration from `lengthText`, otherwise unknown. | clients/TvHtml5Simply.java:85-142 | replay: bare `PL…`, first production client |
| YT-226 | No track | `SUSPICIOUS` "Could not find tracks from playlist.", client failure. | clients/skeleton/NonMusicClient.java:544-548 | replay: empty playlist on all clients |
| YT-227 | Response | `loadType: "playlist"`, `data.info.name`, `data.info.selectedTrack` (YT-066), `data.pluginInfo: {}`, `data.tracks`. Duplicates kept, YouTube's order. | clients/skeleton/NonMusicClient.java:550; LL:player/AudioLoaderRestHandler.kt:77-86 | replay: playlist with a duplicate |

| Client | Playlist name | List of the first page | Next page token | Next page |
|---|---|---|---|---|
| `ANDROID` | `header.pageHeaderRenderer.content.elementRenderer.newElement.type.componentType.model.youtubeModel.viewModel.pageHeaderViewModel.title.dynamicTextViewModel.text.content` | **A** | **C** | **D** |
| `ANDROID_VR` | `header.playlistHeaderRenderer.title.runs[0].text` | **A** | **C** | **D** |
| `IOS` | `header.pageHeaderRenderer.pageTitle` | **B** | **C** | **D** |
| `MWEB` | `header.pageHeaderRenderer.pageTitle` | **B** | **E** | **F** |
| `WEB` | `metadata.playlistMetadataRenderer.title` | **B**, with `twoColumnBrowseResultsRenderer` | **E** | **F** |
| `TVHTML5_SIMPLY` | `header.playlistHeaderRenderer.title.runs[0].text` | `contents.sectionListRenderer.contents[0].playlistVideoListRenderer` | **C** | **D** |

- **A**: `contents.singleColumnBrowseResultsRenderer.tabs[0].tabRenderer.content.sectionListRenderer.contents[0].playlistVideoListRenderer`
- **B**: same beginning up to `contents[0]`, then `.itemSectionRenderer.contents[0].playlistVideoListRenderer`
- **C**: in the list, `continuations[0].nextContinuationData.continuation`
- **D**: `continuationContents.playlistVideoListContinuation`
- **E**: first element of the list that has `continuationItemRenderer`; inside it, `continuationEndpoint.continuationCommand.token`, otherwise `continuationEndpoint.commandExecutorCommand.commands[1].continuationCommand.token`
- **F**: `onResponseReceivedActions[0].appendContinuationItemsAction.continuationItems`

In each page, the tracks are in `contents[]` if this field exists, otherwise in the list itself; each element carries `playlistVideoRenderer` (`videoRenderer` for `TVHTML5_SIMPLY`). Sources: clients/skeleton/NonMusicClient.java:327-365; clients/Android.java:67-86; clients/AndroidVr.java:56-60; clients/Ios.java:33-58; clients/MWeb.java:61-85; clients/Web.java:185-241; clients/TvHtml5Simply.java:64-83.

### 5.4 Mix

| ID | Function | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| YT-230 | Content | A single `/next` request, a single page (usually 25 tracks, NOT CHECKED). List: `contents.singleColumnWatchNextResults.playlist.playlist`; `WEB`: `contents.twoColumnWatchNextResults.playlist.playlist`; `ANDROID_MUSIC`: in `contents.singleColumnMusicWatchNextResultsRenderer.tabbedRenderer.watchNextTabbedResultsRenderer.tabs[]`, tab whose `tabRenderer.title` is `Up next` (case-insensitive), then `tabRenderer.content.musicQueueRenderer.content.playlistPanelRenderer`. | clients/skeleton/NonMusicClient.java:279-285; clients/Web.java:176-183; clients/AndroidMusic.java:49-67 | replay: one mix per client |
| YT-231 | Tracks | `contents[].playlistPanelVideoRenderer`, search rules (YT-212 to YT-215). | clients/skeleton/NonMusicClient.java:481-484 | replay: element without `lengthText` |
| YT-232 | Name | `title` of the list, otherwise `YouTube mix`. If `title` is an object, the name is its raw JSON. | clients/skeleton/NonMusicClient.java:478-479 | replay: title missing, string, object |
| YT-233 | Mix not found | `SUSPICIOUS` "Could not find tracks from mix.". Network or HTTP error: `SUSPICIOUS` "Could not read mix page." (the HTTP code is only in the cause, so invisible in the final text). | clients/skeleton/NonMusicClient.java:272-276,486-490 | replay: empty mix, then 429 |
| YT-234 | Response | `loadType: "playlist"`, like a playlist. `selectedTrack`: index of the seed video, `-1` if missing. | clients/skeleton/NonMusicClient.java:492 | replay: `watch?v=<id>&list=RD<id>`, video present then missing |

---

## 6. Formats and playback

The track contains no audio URL: everything is requested again from YouTube at playback time, client by client. Containers and codecs: `20-media-and-player.md` (CNT-034 to CNT-059). Common HTTP stream: `30-sources.md` 3.3; the plugin replaces its range handling (YT-268, YT-269).

### 6.1 Format choice

| ID | Function | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| YT-250 | Retrieval | The client's `/player`, playability checked (4.2), then the player script (YT-330), **required for all clients**, even `ANDROID`, `ANDROID_VR`, `IOS`, `ANDROID_MUSIC` which do not use it. If `https://www.youtube.com/embed/` or the script is unreachable, nothing plays any more. Possible difference, invisible from outside: request the script only for the clients that use it. | clients/skeleton/StreamingNonMusicClient.java:35-38 | replay: `/embed/` returns 500, `ANDROID_VR` client alone |
| YT-251 | Lists read | `streamingData.formats[]` then `streamingData.adaptiveFormats[]`, in the order received. `hlsManifestUrl`, `dashManifestUrl` and `serverAbrStreamingUrl` are **never** read: neither HLS nor DASH, even for a live stream (YT-290). | clients/skeleton/StreamingNonMusicClient.java:48-65 | replay: live stream with an HLS manifest only |
| YT-252 | URL of a format | `url`, otherwise `signatureCipher` (parameters `url`, `s`, `sp`; `sp` missing: `signature`). Neither one: format ignored, which is the case of SABR. The old `cipher` field is not read. | clients/skeleton/StreamingNonMusicClient.java:81-95,113-116 | replay: `url`, `signatureCipher`, neither |
| YT-253 | Format without `contentLength` | Ignored, except live stream (YT-254) and `itag` 18. This is what excludes the "OTF" formats; no other processing for them. | clients/skeleton/StreamingNonMusicClient.java:98-105 | replay: Opus without `contentLength` and AAC with |
| YT-254 | Treated as a live stream | `videoDetails.isLive` true, or status `OK` with a `reason` containing "This live event has ended". | clients/skeleton/StreamingNonMusicClient.java:40-46 | replay: live stream that has just ended |
| YT-255 | Default values | `itag` −1, `bitrate` −1, `audioChannels` 2, `audioTrack.audioIsDefault` true, `isDrc` false. `mimeType` missing or unreadable, or known type without a `codecs` parameter: format ignored. | clients/skeleton/StreamingNonMusicClient.java:97-125; track/format/FormatInfo.java:39-58 | unit: formats without `itag`, `mimeType` or `codecs` |
| YT-256 | `n` parameter | Read by splitting the **whole** URL on `&` and `;`. So it is not seen if it is the first parameter, and the last one wins if it is repeated. | clients/skeleton/StreamingNonMusicClient.java:93-95,114; LP:tools/DataFormatTools.java:112-118 | unit: `n` first, in the middle, duplicated |
| YT-257 | Accepted types, best to worst | 1. `audio/webm` `opus`; 2. `audio/webm` `vorbis`; 3. `audio/mp4` `mp4a.40.2`; 4. `video/webm` `vorbis`; 5. `video/mp4` `mp4a.40.2` (`itag` 18). `codecs` compared as a whole, then by inclusion. Never chosen: HE-AAC (`mp4a.40.5`), AC-3, E-AC-3, video only. | track/format/FormatInfo.java:12-58 | unit: one format per type |
| YT-258 | Dubbed languages | Tracks with `audioTrack.audioIsDefault: false` are excluded. No language choice possible. | track/format/TrackFormats.java:34-37; clients/skeleton/StreamingNonMusicClient.java:117 | replay: video in three languages |
| YT-259 | Tie-breaking | A single pass, in the order received. A candidate replaces the selected one if its type is better (YT-257); for the same type, if its `bitrate` is **strictly** higher. On a tie, the first one stays. | track/format/TrackFormats.java:39-72 | unit: same formats, several orders |
| YT-260 | DRC (compressed volume) | An `isDrc` format never replaces a normal format of the same type. The reverse is not true: if the DRC one arrived first, the normal format replaces it only with a higher bitrate. | track/format/TrackFormats.java:65-71 | unit: DRC before, DRC after |
| YT-261 | More than 2 channels | An `audio/webm` with more than 2 channels never replaces the selected one. If it arrives first, it is still accepted, then rarely replaced because its bitrate is high. | track/format/TrackFormats.java:58-62 | unit: Opus 5.1 first, second |
| YT-262 | No format | "No supported audio streams available, available types: " then a space and the types separated by `, `; empty list if everything was in SABR (the text then ends with a space). Next client. | track/format/TrackFormats.java:44-48 | replay: `streamingData` without any URL |
| YT-263 | Log | Nothing usable, with at least one format without a URL or unreadable: warn `Loading formats either failed to load or were skipped due to missing fields, json: {}` with the whole `streamingData`, signed URLs included. **Intentional difference**: log the `itag` values and the reason, not the URLs. | clients/skeleton/StreamingNonMusicClient.java:67-69 | unit: log line |

### 6.2 Playing a video

| ID | Function | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| YT-265 | Live stream or file | Treated as a live stream (6.3) if the track has `isStream: true`, or if the chosen format has no `contentLength` and the URL does not contain `itag=18`. So a live stream found in a playlist (`isStream: false`, YT-224) is read in segments, but **from its first segment** (`sq=1`), not in real time. | track/YoutubeAudioTrack.java:143-162; track/YoutubeMpegStreamAudioTrack.java:109-111 | replay: live stream with `isStream` false |
| YT-266 | Container | Type ending in `/webm`: Matroska (CNT-034 to CNT-046). Otherwise MP4 (CNT-047 to CNT-059). Opus without filter or volume: packets passed through as is. AAC: always transcoded. | track/YoutubeAudioTrack.java:182-186 | voice-diff: Opus then AAC of the same song |
| YT-267 | Final URL | "Script required" clients (3.1): signature and `n` solved by the plugin (7), then `pot` (YT-390). The others: URL as received, `n` **not** transformed. | track/YoutubeAudioTrack.java:248-253 | replay: URLs received by the fake googlevideo |
| YT-268 | Block reads | GET with, as the **last parameter of the URL**, `range=<position>-<end>`. No `Range` header. `end` = min(position + 11862014, `contentLength`), bounds included. About ten minutes of Opus at 160 kbit/s: an ordinary song fits in one request. The other parameters are decoded then re-encoded (letters, digits and `-_.*` as is, space as `+`, the rest as `%XX`). If the URL already contains the text `rn=`, nothing is added. | track/YoutubePersistentHttpStream.java:21-46,111-123,133-136 | replay: 30 MB file, successive URLs |
| YT-269 | Moving to the next block | If `position + 1.5 × L` (`L` = bytes requested by the current read) reaches the end of the block, the connection is closed without reading the end, and the next one starts from the exact position: the blocks overlap a little. The last block is read to the end. | track/YoutubePersistentHttpStream.java:48-78,125-131 | replay: 30 MB, identical audio, start of block 2 |
| YT-270 | `itag` 18 | Without `contentLength`: one more request, GET with the header `Range: bytes=0-0`, size read after the `/` of `Content-Range`. Failure: playback stops around 11.86 MB (inferred). Full video downloaded for its sound alone. | track/YoutubeAudioTrack.java:149-155,211-231 | replay: 20 MB `itag` 18, `Content-Range` present, missing |
| YT-271 | Headers to googlevideo | Nothing added, whatever the client: default Apache agent (YT-381), no `Origin`, no `Referer`, no visitor, no token. HTTP/1.1. | http/YoutubeHttpContextFilter.java:103-112 | replay: received headers, one client per type |
| YT-272 | No playback client | All at `playback: false`, only `MUSIC`, or zero clients: `COMMON` "This video cannot be played", cause "None of the registered clients supports loading of formats". | track/YoutubeAudioTrack.java:70-73 | replay: `clients: [MUSIC]`, encoded track |
| YT-273 | HTTP codes | 200, 203 and 206 accepted. 500 and above: a second immediate request. The rest: "Not success status code: N". | LP:tools/io/PersistentHttpStream.java:83-111 | replay: 503 then 200; 404 |
| YT-274 | Dropped connection | One retry at the position reached, on the errors of NET-044. A second error in a row, or a connection failure, makes the client fail. | track/YoutubePersistentHttpStream.java:74-77,125-131 | replay: dropped connection at 40% |
| YT-275 | Seek | Forward by 512 KiB or less: bytes read and discarded. Otherwise: new `range=` request. `isSeekable` is always true. | LP:tools/io/SeekableInputStream.java:85-102; track/YoutubePersistentHttpStream.java:138-141 | replay: near seek, far, backward |
| YT-276 | Fallback at playback | The `playback` clients in order, each with its own `/player`. Any failure moves to the next one; all failed: YT-170. Private video: immediate stop, `COMMON` "This is a private video. ". | track/YoutubeAudioTrack.java:94-133 | replay: first client with 403 |
| YT-277 | Fallback exceptions | Three errors stop everything if the player position is 3000 ms or more: unreadable script, "Not success status code: 403", "Invalid status code for player api response: 400". Result: `FAULT` "Something broke when playing the track. ". **The threshold counts the requested position**: a track started with `position` ≥ 3000 (session resume) therefore tries no other client after a 403 at opening (inferred). | track/YoutubeAudioTrack.java:110-123; LP:track/playback/LocalAudioTrackExecutor.java:175-199 | replay: 403 from the first client, `position` 0 then 60000 |
| YT-278 | Failure during playback | A 403, a 404 or a dropped connection after the sound has started is rewrapped as `FAULT` "Something went wrong when decoding the track. ". The "403" text is therefore no longer recognized, the 3000 ms threshold does not apply, and **the next client restarts the track at 0** (inferred). Difference to decide: request the URL again and resume at the position. | LP:track/playback/LocalAudioTrackExecutor.java:272-281; track/YoutubeAudioTrack.java:104-126 | replay: 403 on the second block, position received afterwards |
| YT-279 | Expired URL | Intended: 403, URL whose `expire` parameter (seconds) has passed, then a new `/player` with the same client and resume at the byte. In reality it only happens at opening, so almost never; after a long pause YT-278 applies. Local clock ahead and repeated 403: unbounded loop (inferred). Bound it. | track/YoutubeAudioTrack.java:163-165,187-191,283-293 | replay: `expire` passed, 403 then 200 |
| YT-280 | Token supplied by the bot | Track `userData`: `oauth-token` (`TV` client) and `vr-oauth-token` (`ANDROID_VR`). See YT-410. Unreadable JSON: ignored. | track/YoutubeAudioTrack.java:76-92 | replay: `userData` with token, received header |
| YT-281 | What does not exist | No `cpn`, no `ratebypass`, no fallback to the second host of `mn` (code present, never called), no volume correction (`loudnessDb` ignored), no quality choice. | track/YoutubeAudioTrack.java:295-321; exhaustive search | replay: URLs received by the fake googlevideo |

### 6.3 Live streams

A live stream is read as MP4 AAC segments, requested one by one on the URL of the chosen format. Never Opus, so always a transcode.

| ID | Function | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| YT-290 | Timeouts | 3000 ms for connect, wait and read, whatever the Lavalink `timeouts`. | track/YoutubeMpegStreamAudioTrack.java:36-40,62 | replay: segment served in 4 s |
| YT-291 | First request | GET of the URL with `range=0-11862014`: reads the number of the last segment from the `emsg` box, then discards the rest. An HTTP error or unreadable content makes the client fail. | track/YoutubeMpegStreamAudioTrack.java:53-64,92-106; LP:container/mpeg/MpegFileLoader.java:50-72 | replay: log of the startup requests |
| YT-292 | Segment request | Base URL, plus `rn=<counter from 0>`, `rbuf=0`, and `sq=<last number read + 1>` (missing for the first one, YouTube then sends the most recent). No `range`. After a redirect, the final URL becomes the base. One segment after another, without reading ahead. | track/YoutubeMpegStreamAudioTrack.java:165-191,219-233 | replay: five segments, one redirect |
| YT-293 | Number and duration | `emsg` text: after `Sequence-Number: ` and `Target-Duration-Us: `, up to `\r\n`. Duration converted to ms. Missing: the previous number stays, the same segment would be requested again. | track/YoutubeMpegStreamAudioTrack.java:199-205,235-249 | unit: real `emsg`, incomplete |
| YT-294 | End of the live stream | No segment = 204, length 0 or network error. Immediate retry, then every 50 ms; beyond 400 ms, **normal** end: `TrackEndEvent` `finished`, without exception. A network outage of half a second therefore ends a live stream as if it were over. **Rust difference, work package 24.** During a live stream, a 204 or zero length before the first byte of the segment follows this wait, including empty 403 and 404. The first call keeps the status error. A network failure, a 429 or a 5xx, even empty, follows NET-043, without advancing the segment number. A permanent error goes up to the player. | track/YoutubeMpegStreamAudioTrack.java:41-42,113-118,140-163,185-188 | replay: 204 for 200 ms, then for 1 s |
| YT-295 | Position and duration | During playback: duration = global number × duration of one segment, position = current number × duration of one segment, segment duration **truncated to the second** (0 below one second). `playerUpdate` and `GET /players/…` give these values (the encoded track too, for its position), not the time elapsed since listening started. Until YT-291 has been answered: unknown duration. | track/YoutubeMpegStreamAudioTrack.java:78-90; LP:track/DelegatedAudioTrack.java:44-71; LL:util/util.kt:62-76 | replay: 5 s segments, then 1 s |
| YT-296 | Seek | Accepted. A blocking request on the base URL, made within the REST call, then the **requested seconds are taken as a segment number**: correct only with one-second segments. Limited to the last number and to 43200 segments back. | track/YoutubeMpegStreamAudioTrack.java:71-76,128-138 | replay: seek to −60 s, segments of 1 then 5 s |
| YT-297 | WebM format | Best format in `audio/webm`: `COMMON` "YouTube WebM streams are currently not supported. ". Typical case: track encoded during the live stream, played again after it ended. | track/YoutubeAudioTrack.java:203-205 | replay: `isStream` true, formats of a normal video |
| YT-298 | Unreadable segment | The HTTP code of a segment is not checked (except 204): a 403 page is read as an MP4. `SUSPICIOUS` "Unknown MP4 format. " or text of CNT-059; the next client resumes live. Exact text for a 403: NOT CHECKED. | track/YoutubeMpegStreamAudioTrack.java:172-184,193-217; LP:tools/io/PersistentHttpStream.java:62-66 | replay: segment with 403 and an HTML page |
| YT-299 | Decoder | A single one for the whole live stream, set up on the first segment; each segment has its own `moov`. | track/YoutubeMpegStreamAudioTrack.java:207-216 | voice-diff: junction between two segments |

---

## 7. JavaScript

YouTube protects its audio URLs in two ways: a signature to transform (`s`), without which the URL is rejected, and an `n` parameter to transform, without which the bitrate is throttled. Both functions are in the player script, which changes several times a week (frequency NOT CHECKED). The plugin cuts them out of it with regular expressions and runs them with Rhino, without isolation.

**In our server, the profiles of the plugin only read direct URLs.** For them, a format that requires a signature or a computation is discarded and the next client is tried. `remoteCipher.url` is ignored with a warning. Lines YT-338 to YT-364, which described the plugin's method, are not ported and have been removed.

One profile of ours, `TV_SAMSUNG`, reads protected URLs when everything else has failed. It does not use the plugin's method: `yt-dlp/ejs` finds the two functions, in an isolated process ([details](../../crates/sources/reference/youtube/README.md#protected-addresses)).

### 7.1 Getting the script

| ID | Function | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| YT-330 | Address and timestamp | GET `https://www.youtube.com/embed/` (without identifier). Script address: text between `"jsUrl":"` and the next `"`, first occurrence. Then GET of the script, read in full, from which the `signatureTimestamp` is taken (YT-335). One thread at a time; the other loads wait. | cipher/CipherManager.java:40-62 | replay: synthetic page and script |
| YT-331 | Script host | `//x` becomes `https://x`; `/x` becomes `https://www.youtube.com/x`; **any other value is taken as is, whatever the host**. **Intentional difference**: accept only hosts from a list (`www.youtube.com` by default), over HTTPS, with the project's protected HTTP client. | cipher/CipherUtils.java:15-27 | unit: four address forms; internal host rejected |
| YT-332 | Cache | Address and timestamp kept **24 hours** after they were obtained, in memory. On expiry, the next request reloads them and waits; if this reload fails, the old value is **not** reused. A failure is not cached: each request starts over. | cipher/CipherManager.java:64-74; cipher/LocalSignatureCipherManager.java:170-188 | unit: clock advanced by 24 h |
| YT-333 | Second download | On the first playback, the same script is downloaded **a second time** to extract the functions from it. Result kept per address, with no limit and no purge. Several simultaneous playbacks on an empty cache each download and analyze the script, one after another. A failed extraction is not kept: the script is downloaded again on each playback and for each client. | cipher/LocalSignatureCipherManager.java:190-213 | replay: count the GETs of the script |
| YT-334 | Errors | "no jsUrl found EID: <uuid>, html<redacted> " (whole page in a warn). `java.io.IOException: Invalid status code for fetch player script (embed): N`. "Received non-success response code N from script url <jsUrl> ( <full address> ) ", preceded by `java.io.IOException: ` when the error comes from the first download. | cipher/CipherManager.java:43-60; cipher/LocalSignatureCipherManager.java:174-182,201-204,264-267 | replay: 404 on the script, page without `jsUrl` |
| YT-335 | `signatureTimestamp` | First match of `(signatureTimestamp\|sts):(\d+)`, second group, kept as text. | cipher/LocalSignatureCipherManager.java:52,274-281 | unit: synthetic script |

---

## 8. HTTP, tokens, address rotation

### 8.1 HTTP headers and retries

Everything goes through a single HTTP client, separate from those of the other sources (common bases: `30-sources.md` 3.1 and 3.2). Only exception: `/embed/<id>` (YT-109).

| ID | Function | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| YT-380 | Client | HTTP/1.1 only. Timeouts: YT-025. Cookies rejected, and cleared at each opening: YouTube never sees a cookie again. A load or a playback = a sequence of requests, never in parallel. | YoutubeAudioSourceManager.java:147; http/YoutubeHttpContextFilter.java:59-70 | replay: `Set-Cookie`, second request |
| YT-381 | Default agent | `Apache-HttpClient/4.5.14 (Java/<version>)`. This is what YouTube sees for `WEB`, `MWEB`, `WEBEMBEDDED`, `TVHTML5_SIMPLY`, `MUSIC`, `/embed/`, the script, the sound, `/visitor_id` and OAuth. The Java version is the server's (25 in prod). Other headers: NET-004. **To keep as a setting**: this agent is what YouTube accepts today for these clients. | http/YoutubeHttpContextFilter.java:103-112 | replay: received agent, one request per type |
| YT-382 | Own agents | `ANDROID`, `ANDROID_MUSIC`, `ANDROID_VR`, `IOS`, `TV`: `User-Agent` from table 3.1 and `X-Goog-Visitor-Id` (YT-388), on every API request. If `TV` is the one filling the script cache, its GET `/embed/` also goes out with these two headers. | http/YoutubeHttpContextFilter.java:91-112; clients/ClientConfig.java:166-176; clients/skeleton/NonMusicClient.java:142-150 | replay: `/player` and `/search` of `IOS` |
| YT-383 | Consent cookie | The code provides for `CONSENT=YES+…` but **never** sends it: the method that adds it is overridden without being called. A consent page served instead of `/embed/` therefore gives "no jsUrl found" (YT-334). | http/BaseYoutubeHttpContextFilter.java:20-25; http/YoutubeHttpContextFilter.java:72-137 | replay: no `Cookie` |
| YT-384 | Retries | Error whose text is exactly `Connection reset`: the request is redone once, right away. The rest: NET-029 (another rule with rotation, YT-430). No pause, no progressive backoff. A 429 or a 5xx from the API is **not** retried: next client (except with rotation, YT-427). No global second attempt (YT-072). | http/YoutubeHttpContextFilter.java:166-179 | replay: connection dropped once, twice |

### 8.2 `visitorData` and `poToken`

| ID | Function | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| YT-388 | Visitor identifier | POST `https://youtubei.googleapis.com/youtubei/v1/visitor_id` (without `prettyPrint`), body = `context` of `ANDROID`, default agent. Read from `responseContext.visitorData`. Requested on first need, kept 10 minutes, shared by the five clients of YT-382. Info `Updating YouTube visitor id succeeded, new one is {}, next update will be after {} seconds.` (600). | http/YoutubeAccessTokenTracker.java:20-85 | replay: two `IOS` loads, clock advanced |
| YT-389 | Failure | Error `YouTube visitor id update failed.` and the request goes out anyway. The time is recorded **before** the attempt: no new attempt before 10 minutes. Without a previous value, the header goes out empty (NOT CHECKED: it may also be missing). | http/YoutubeAccessTokenTracker.java:38-63; http/YoutubeHttpContextFilter.java:107-108 | replay: `/visitor_id` with 500, received header |
| YT-390 | Effects of `pot` | `WEB` and `WEBEMBEDDED` clients: root `serviceIntegrityDimensions: {"poToken": "<pot>"}` and `context.client.visitorData`, in **all** their API requests. `WEB`, `MWEB`, `WEBEMBEDDED` clients: `pot=<pot>` added at the end of the sound URL, before `range`. `MWEB` has it in the URL but not in the JSON. Never in a header. | clients/Web.java:41,55-67,140-157; clients/WebEmbedded.java:29-41,48-65; YoutubeSource.java:41-45 | replay: body and URL, three clients |
| YT-391 | Removal | `poToken` null: everything is removed. `poToken` present and `visitorData` null: the JSON fields are removed but `pot=` **keeps** being added. Reachable through REST only (YT-446). | clients/Web.java:55-62,143-145 | replay: POST with `poToken` alone |
| YT-392 | Token production | The plugin cannot produce one: it comes from an external tool, and stays fixed until the next POST. Nothing checks its validity. | README.md:283-296 | live: token produced by hand |

### 8.3 OAuth

Two separate accounts, `TV` (`TV` client) and `VR` (`ANDROID_VR` client), same mechanism. **In prod OAuth is off.** The application identifiers are public constants of the plugin (http/OauthClient.java:6-14); the two secrets are not copied here: read them at lines 7 and 12.

| | `TV` | `VR` |
|---|---|---|
| `client_id` | `861556708454-d6dlm3lh05idd8npek18k6be8ba3oc68.apps.googleusercontent.com` | `652469312169-4lvs9bnhr9lpns9v451j5oivd81vjvu1.apps.googleusercontent.com` |
| `scope` | `http://gdata.youtube.com https://www.googleapis.com/auth/youtube` | `https://www.googleapis.com/auth/youtube` |
| `device_model` | `ytlr::` | `PICO4` |

| ID | Function | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| YT-400 | Device flow: code | POST `https://www.youtube.com/o/oauth2/device/code`, JSON `client_id`, `scope`, `device_id` (fresh UUID without hyphens), `device_model`. All OAuth requests are in `Content-Type: application/json; charset=UTF-8`, unlike the API (YT-101). Response: `verification_url`, `user_code`, `device_code`, `interval`. Failure: "java.io.IOException: Invalid status code for device code fetch: N"; at startup, the server does not start (like YT-017). | http/YoutubeOauth2Handler.java:89-138 | replay: fake OAuth service |
| YT-401 | Prompt | Five info lines: `==================================================`, `!!! DO NOT AUTHORISE WITH YOUR MAIN ACCOUNT, USE A BURNER !!!`, `OAUTH INTEGRATION ({}): To give youtube-source access to your account, go to {} and enter code {}`, the warning again, the bar again. First `{}`: `TV` or `VR`. | http/YoutubeOauth2Handler.java:99-103 | unit: log lines |
| YT-402 | Waiting | Background thread: POST `https://www.youtube.com/o/oauth2/token`, JSON `client_id`, `client_secret`, `code` (the `device_code`), `grant_type: "http://oauth.net/grant_type/device/1.0"`. First attempt immediate, then every `interval` seconds (5 if missing or 0). `slow_down` does not lengthen the interval. The server works during this time, without an account. | http/YoutubeOauth2Handler.java:105-107,151-200 | replay: `authorization_pending` three times |
| YT-403 | End of the wait | `expired_token`: error `OAUTH INTEGRATION ({}): The device token has expired. OAuth integration has been canceled.`; `access_denied`: error `OAUTH INTEGRATION ({}): Account linking was denied. OAuth integration has been canceled.`; other: error `Unhandled OAuth2 error: {}`. Permanent stop, to be restarted through REST. Success: info `OAUTH INTEGRATION ({}): Token retrieved successfully. Store your refresh token as this can be reused. ({})`, **with the refresh token in plain text**. **Intentional difference**: announce success without the token; it is read with `GET /youtube` (YT-442). | http/YoutubeOauth2Handler.java:183-208 | replay: four outcomes, log lines |
| YT-404 | Error during the wait | Network failure or HTTP error code: error `Failed to fetch OAuth2 token response` then a new attempt **immediately, without pause, without end**. **Intentional difference**: wait `interval`. | http/YoutubeOauth2Handler.java:209-211 | replay: continuous 500, count per second |
| YT-405 | Refresh | Same address, JSON `client_id`, `client_secret`, `refresh_token`, `grant_type: "refresh_token"`. Response: `access_token`, `token_type`, `expires_in` (300 if missing), `refresh_token` (replaces the old one if present). Token considered expired 60 s before its end. Info `YouTube access token refreshed successfully`. 200 response with `error`: "Refreshing access token returned error <error> ". Other code: "java.io.IOException: Invalid status code for oauth2 token fetch: N". | http/YoutubeOauth2Handler.java:224-301 | replay: short token, clock advanced |
| YT-406 | Token use | `Authorization: <token_type> <access_token>`, only on requests whose URL is exactly that of `/player`, and only for `TV` and `ANDROID_VR`. Not search, not playlist, not sound. | http/YoutubeHttpContextFilter.java:114-137; http/YoutubeOauth2Handler.java:303-336 | replay: header on `/player`, missing elsewhere |
| YT-407 | Failed refresh | Done during the `/player` request that needs it; that request then goes out without a token. Error `Refreshing YouTube access token failed`, at most three times in a row (counter shared by both accounts), then debug. New attempt after 15 s, during which **the old, expired token is sent**. If no token was ever obtained: new attempt on every `/player`, without backoff. | http/YoutubeOauth2Handler.java:70-72,308-335 | replay: `/token` with 400 after expiry |
| YT-408 | Hot change | Through REST: YT-445, YT-447. The new token is tried right away. | http/YoutubeOauth2Handler.java:47-64 | replay: POST then `/player` |
| YT-409 | Secrets in logs | At debug, the plugin writes the access tokens, refresh tokens, the `poToken`, request bodies and the `Authorization` header. **Intentional difference**: never write them, at any level. | http/YoutubeOauth2Handler.java:92,170,249,300,333; P:YoutubePluginLoader.java:176,221,228; P:YoutubeRestHandler.java:216,225,237 | unit: logs at trace, search for the tokens |
| YT-410 | Token given per track | A track's `userData`, at playback: `{"oauth-token": "…"}` for `TV`, `{"vr-oauth-token": "…"}` for `ANDROID_VR`. Sent as `Authorization: Bearer <token>` on `/player`, instead of the configured account. No effect at loading. | track/YoutubeAudioTrack.java:76-92; http/YoutubeHttpContextFilter.java:121-129; http/YoutubeOauth2Handler.java:338-340 | replay: track with token, received header |
| YT-411 | Leak between tracks | This token stays attached to the execution thread and is never cleared: another track, from another Discord server, played later by the same thread goes out with the first one's token (inferred). **Intentional difference**: token limited to its track. | track/YoutubeAudioTrack.java:82-88; LP:tools/io/ThreadLocalHttpInterfaceManager.java:27-49 | replay: track with token then track without |

### 8.4 IP address rotation

Active if `lavalink.server.ratelimit.ipBlocks` is not empty (YT-027 to YT-031); off in prod. Common operation of the planners: `30-sources.md`; REST routes: `10-server.md` 9. Here, what concerns the plugin.

| ID | Function | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| YT-425 | Affected requests | All of the plugin's: API, `/embed/`, script, sound, OAuth, `/visitor_id`, and also the remote deciphering service. Exception: `/embed/<id>` (YT-109), which always goes out from the default address. Each request opens its own connection, never reused. | P:YoutubePluginLoader.java:192-205; ROT:YoutubeIpRotatorSetup.java:76-98; LP:tools/http/SimpleHttpClientConnectionManager.java:39-67 | replay: source addresses seen by the fake YouTube |
| YT-426 | Address choice | `RotateOnBan`: the same one until the first rejection, then the next (+1, or +10 to +19 at random if the block exceeds 128 addresses); info `Selected … as new outgoing ip`. `LoadBalance`: at random on each request. `NanoSwitch` (IPv6, /64 or larger): offset = clock in nanoseconds, so a new one on each request. `RotatingNanoSwitch`: same within a /64, then the next /64 after a rejection (the same one if there is only one). **Two failures of the reference**, established by simulating its computation: `RotateOnBan` with 128 addresses or fewer fails on every request, "Can't find a free ip"; `NanoSwitch` with a block larger than a /64 too, "Index out of bounds for the CombinedBlock". In our server, make them work. | ROT:planner/RotatingIpRoutePlanner.java:80-153; ROT:planner/BalancingIpRoutePlanner.java:50-89; ROT:planner/NanoIpRoutePlanner.java:42-79; ROT:planner/RotatingNanoIpRoutePlanner.java:64-116; ROT:tools/ip/CombinedIpBlock.java:68-81 | replay: ten requests per strategy, /29, /64, /48 |
| YT-427 | 429 | Whatever the request, search included: warn `YouTube rate limit reached, marking address {} as failing and retry`, address set aside for 7 days (no effect with `NanoSwitch`), same request redone right away, up to `retryLimit` (YT-030), then "Retry aborted, too many retries on ratelimit. ". A **403 is not handled**: the address stays. | ROT:YoutubeIpRotatorFilter.java:63-114; ROT:planner/AbstractRoutePlanner.java:34,66-98 | replay: 429 twice then 200; 403 |
| YT-428 | Address cannot be assigned | Same handling: warn `Cannot assign requested address {}, marking address as failing and retry!`. | ROT:YoutubeIpRotatorFilter.java:91-99 | replay: block not configured on the machine |
| YT-429 | Address family | IPv6 block, host without IPv6: warn `Could not look up AAAA record for host. Falling back to unbalanced IPv4.`, outbound through ordinary IPv4. With `RotateOnBan`, however, the already chosen IPv6 address stays imposed as the source to an IPv4 destination: the connection fails (inferred). Case of a deciphering service reachable over IPv4 only. IPv4 block, host without IPv4: "Could not resolve host". All addresses set aside: "Can't find a free ip". | ROT:planner/RotatingIpRoutePlanner.java:81-115,131-134 | replay: host without AAAA |
| YT-430 | Network retries with rotation | The NET-029 rule is replaced by Apache's: a POST already sent is **not** redone. A server that closes without answering therefore makes `/player` fail, whereas without rotation the request is resent up to 5 times. Never a retry on "Protocol family unavailable". Details of Apache's rules: NOT CHECKED here. | ROT:YoutubeIpRotatorRetryHandler.java:11-26; ROT:YoutubeIpRotatorSetup.java:87-94 | replay: close without response, with and without rotation |

---

## 9. The plugin's REST endpoints

Outside `/v4`, on the Lavalink port. Same check as the API: missing `Authorization` header 401, wrong one 403, empty body. Errors in the common format (SRV-003): for a planned rejection, `message` is the text given below; for an exception, it is preceded by `Request processing failed: <Java class>: ` (SRV-012). The README (lines 361-400) announces 500 when the source is missing: this is wrong, see YT-441.

| ID | Function | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| YT-441 | Source missing (`enabled: false`) | All endpoints below: 400 "The YouTube source manager is not registered. ". | P:YoutubeRestHandler.java:43-52 | rest-diff: `GET /youtube` with `enabled: false` |
| YT-442 | `GET /youtube` | 200, JSON `{"refreshToken": "<TV token>"}` or `{"refreshToken": null}`. **Token in plain text**, including the one obtained through the device flow. Nothing about `pot` or the account state. | P:YoutubeRestHandler.java:186-189 | rest-diff: without OAuth configured; replay: token posted just before |
| YT-443 | `GET /youtube/vr` | Same for the VR account. | P:YoutubeRestHandler.java:191-194 | rest-diff: without OAuth configured |
| YT-444 | `GET /youtube/oauth/{refreshToken}`, `GET /youtube/oauth/vr/{refreshToken}` | Exchanges the given token for an access token, without changing anything in the configuration; returns Google's JSON. Works even if OAuth is off. Type `text/plain;charset=ISO-8859-1`, same mechanism as `/version` (SRV-002); `application/json` if `Accept` requires it (inferred). Rejection by Google or failure: 500, `Request processing failed: java.lang.RuntimeException: ` then a text of YT-405. A token containing `/` matches no route: 404. The token is in the URL, so in the access logs: mask it. | P:YoutubeRestHandler.java:196-206; LL:config/WebConfiguration.kt:19-23 | replay: good token, rejected; read `Content-Type` |
| YT-445 | `POST /youtube`: token | JSON body `refreshToken`, `skipInitialization`, `poToken`, `visitorData`, all optional. 204 without body. `refreshToken` missing (or equal to `x`): account unchanged. Non-empty text: tried right away, OAuth enabled even if it was off. Empty or `null`: account forgotten; if in addition `skipInitialization` is `false` (default **`true`** here, `false` in the configuration), device flow. Rejected token: 500 as in YT-444, `pot` not processed, and the bad token is **kept** (visible through `GET`). | P:YoutubeRestHandler.java:208-217; P:rest/MinimalConfigRequest.java:4-7; http/YoutubeOauth2Handler.java:47-64 | replay: five different bodies |
| YT-446 | `POST /youtube`: `pot` | Applied if `poToken` is missing or null, **or** `visitorData` missing or null, **or** if both are non-empty. Consequence: **posting only `refreshToken` erases the `pot`** in place. To keep it, send two empty strings. `poToken` alone: YT-391. One empty string and one filled: unchanged. | P:YoutubeRestHandler.java:219-226 | replay: seven combinations, `/player` body afterwards |
| YT-447 | `POST /youtube/vr` | Same body, VR account. `poToken` and `visitorData` ignored. 204. | P:YoutubeRestHandler.java:229-239 | replay: VR token, then `/player` of `ANDROID_VR` |
| YT-448 | Invalid body | Unreadable or missing JSON: 400 `Bad Request` (SRV-009). Non-JSON `Content-Type`: 415 (SRV-010). Unknown field: ignored (inferred). The changes last until shutdown: nothing is written to disk. | P:YoutubeRestHandler.java:208-210,229-231 | rest-diff: empty body, raw text, extra field |
| YT-450 | `GET /youtube/stream/{videoId}`: choice | Optional parameters `itag` (integer, otherwise 400 `Bad Request`, inferred) and `withClient`. `withClient` is compared to the **internal identifier**, case-insensitive: `WEB_EMBEDDED_PLAYER`, not `WEBEMBEDDED`. The playback clients are tried in order. Without `itag`: best format (6.1). With it: first format with that `itag`, **video without sound included**. OAuth token, signature, `n` and `pot` as for a playback. | P:YoutubeRestHandler.java:54-126 | replay: `itag` present, missing; two clients |
| YT-451 | `GET /youtube/stream/…`: response | 200, original bytes, without transcoding. `Content-Length` = `contentLength` of the format, or `9223372036854775807` if it is unknown (`itag` 18, live stream). `Content-Type` without `codecs`, for example `audio/webm`. Ranges requested by the client are ignored. A failure along the way cuts the response. Duration limit imposed by the web server: NOT CHECKED. | P:YoutubeRestHandler.java:128-168 | replay: 30 MB file, `itag` 18 |
| YT-452 | `GET /youtube/stream/…`: rejection by googlevideo | Only 200 is accepted: any other code, 206 included, moves to the next client. The next client chooses its own format. | P:YoutubeRestHandler.java:130-151 | replay: 403 then 200 |
| YT-453 | `GET /youtube/stream/…`: errors | In the order of the checks: 400 "None of the registered clients supports format loading. "; private video, right away: 400 "This video cannot be loaded. Reason: This is a private video. "; at the end, format found but not the `itag`, or rejection of YT-452: 400 "No formats found with the requested itag. "; no format and at least one client in error: 500 "This video cannot be loaded"; no format without error: 400 "Could not find formats for the requested videoId. " (case of an unknown `withClient`). Exceptions, without trying the other clients: network failure at opening, unreadable script, no usable format without a requested `itag` (YT-262): 500 (SRV-012). | P:YoutubeRestHandler.java:61-64,90-98,122-146,170-184 | replay: one case per text |

---

## 10. Encoded tracks

Common format, versions and error cases: `30-sources.md` 2 (TRK-001 to TRK-030). The plugin adds nothing to it.

| ID | Function | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| YT-480 | Name and own fields | Name `youtube`. **No** own field between the name and the position: no client, no format, no URL. | YoutubeAudioSourceManager.java:169-172,480-494 | unit: encoded example below |
| YT-481 | Lavalink's old source | Same name, no own field either: **same format, both ways**. Any track kept in a database by a bot, old or recent, remains readable. | LP:source/youtube/YoutubeAudioSourceManager.java:152-184 | rest-diff: `decodetrack` of a track from each source |
| YT-482 | Content | `title`, `author`, `length`, `identifier`, `isStream`, `uri`, `artworkUrl` according to theme 5; `isrc` always null. Also null: `artworkUrl` of a version 1 or 2 track, or from the default clients (YT-007). No search is redone at decoding. | YT-200 to YT-205; LP:player/DefaultAudioPlayerManager.java:242-270 | replay: `encoded` identical byte for byte |
| YT-483 | Version written | Always 3. | LP:player/DefaultAudioPlayerManager.java:221-239 | unit: encoded example below |
| YT-484 | `isStream` frozen | Playback follows the encoded value, not the current state: a track taken during a live stream fails after it ends (YT-297), and a video that went live is played from its beginning (YT-265). | track/YoutubeAudioTrack.java:143-162 | replay: live stream track, ordinary video returned |
| YT-485 | Unchecked identifier | An API client can send any identifier in an encoded track; it goes as is into the `/player` JSON and into the address `https://www.youtube.com/embed/<id>`. **Intentional difference**: require the `VIDEO` form (theme 2) before any request, failing with "The video returned is not what was requested. " otherwise. | clients/skeleton/NonMusicClient.java:124,204-208 | unit: identifier `../x?y`, 10 characters |
| YT-486 | Missing title | `videoDetails.title` null: encoding fails (TRK-006), the load returns `error`. | clients/skeleton/NonMusicClient.java:436; LP:player/DefaultAudioPlayerManager.java:226 | replay: `/player` without `title` |

Example, version 3: title `T`, author `A`, 213000 ms, `dQw4w9WgXcQ`, artwork `mqdefault`, position 0, 148 bytes. Computed from the format, with a tool that reproduces example C of `30-sources.md`; to be confirmed by the reference.

```text
QAAAkAMAAVQAAUEAAAAAAANACAALZFF3NHc5V2dYY1EAAQAraHR0cHM6Ly93d3cueW91dHViZS5jb20vd2F0Y2g/dj1kUXc0dzlXZ1hjUQEAMGh0dHBzOi8vaS55dGltZy5jb20vdmkvZFF3NHc5V2dYY1EvbXFkZWZhdWx0LmpwZwAAB3lvdXR1YmUAAAAAAAAAAA==
```

---

## 11. What changes often, so should not be compiled

YouTube changes without warning. The code bears the traces: `WEB` version re-read online, `ANDROID` client declared broken, old regular expression kept next to the new one, deciphering tests disabled with the note "New YT Scripts are crazy". Actual frequency of upstream fixes: NOT CHECKED, the clone read contains only one commit.

**Proposal.** A `youtube/` data folder, embedded by default in the binary, replaceable by a folder from the configuration, re-read on demand without restarting. A file rejected by the check leaves the old one in service and says so in the log. It is never downloaded on its own: the operator puts it there. The security rules (allowed hosts, sandbox limits, timeouts) stay in the main configuration, **outside** this data.

| ID | Function | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| YT-501 | Client identity | Data, per client: `clientName`, `clientVersion`, `User-Agent`, fields of `context.client`, `context.user`, `thirdParty`, root fields, `params`. Allows adding a client without recompiling. | table 3.1; clients/Android.java:15-23; clients/Ios.java:9-15 | replay: modified version, `/player` body |
| YT-502 | Client capabilities | Data: acceptance rule, embedded, script required, OAuth, `EMBED`, `pot` in the JSON, `pot` in the URL, video, search, playlist, mix, playback. | table 3.1 | unit: table re-read, compared to 3.1 |
| YT-503 | Reading responses | Data: the JSON paths of theme 5, per client, with fallbacks. A response whose main path is missing must count as a **failure** of the client in the metrics, even if the behavior remains that of YT-151. | theme 5 | replay: response with moved paths |
| YT-504 | Statuses and texts | Data: compared English texts (YT-157, YT-162, YT-164, YT-254) and the message produced for each. The message produced is an interface (YT-172): change it only on purpose. | clients/skeleton/Client.java:48-110 | replay: modified YouTube text |
| YT-505 | Addresses and constants | Data: entry points of YT-100, `embedUrl`, page that gives `jsUrl` and searched marker, search `params`, script cache duration, visitor duration, block size 11862014, format order (YT-257), home page pattern (YT-117). | clients/skeleton/Client.java:32-45; track/YoutubePersistentHttpStream.java:21-22; clients/Web.java:34 | unit: default values equal to those here |
| YT-506 | OAuth | Data: identifiers, secrets and scopes of the two applications, addresses. | http/OauthClient.java:5-14 | replay: `client_id` replaced, received request |
| YT-507 | Client order and options | Already in the Lavalink configuration (YT-005, YT-008): keep the same keys. | P:YoutubeConfig.java:12-24 | rest-diff: prod configuration unchanged |
| YT-510 | Check before going into service | A command checks a data folder: syntax, synthetic script, recorded responses, then, on request, a real load and a real playback per client. | proposal | unit: valid folder, damaged folder |
| YT-511 | See the failure right away | Counters per client and per outcome (success, empty, rejection, login required, script, HTTP), and an alert when the first client of the list no longer answers. Without them, YT-151 and YT-154 hide the breakage. | proposal | unit: counters after a replay |
| YT-512 | Fallbacks, in order | 1. corrected data; 2. the plugin JAR in the JVM host (`design.md`). | README.md:313-322 | live: switch to each fallback |

Rest of the code: the client loop, HTTP, ranges, live streams, OAuth, encoding, final error texts, containers.

---

## 12. Unchecked points

The source alone does not settle them. Each one is resolved on the reference, without YouTube unless stated.

| Point | Lines | How to resolve it |
|---|---|---|
| Key binding by Spring: hyphens, environment variables, `clients: []` | theme 1 | start the reference with each form |
| Type of `/youtube/oauth/…` with `Accept`, unknown field in a POST, non-integer `itag`, duration limit of `/youtube/stream` | YT-444, YT-448, YT-450, YT-451 | rest-diff |
| `X-Goog-Visitor-Id` header when the value is missing; Apache's exact headers, its retries and its maximum number of redirects | YT-381, YT-389, YT-430 | fake YouTube that records the requests |
| Exact text when a live segment is rejected | YT-298 | replay |
| Restart at 0 after a failure, no fallback beyond 3 s, token leak between tracks | YT-277, YT-278, YT-411 | replay; inferred from the code, to confirm before fixing them |
| What YouTube answers today (state of the profiles: table below): rejection texts, playlist pages, mix sizes, artwork, URL lifetime, frequency of changes | YT-160, YT-204, YT-222, YT-230, YT-279 | live, by hand |

**Actual state of the profiles, December 26, 2026.** Two royalty-free videos, from a home connection, without an account, with the plugin at commit `7e11ffa8`. Ours also reads through `IOS` alone.

| Profile | Playback |
|---|---|
| `IOS` | complete, at any position. AAC only (`itag` 140) |
| `ANDROID_VR` | about the first megabyte, then 403. The plugin's first chunk asks for eleven: 0 packets |
| `TVHTML5_SIMPLY` | 0 packets |
| `MWEB` | "Must find sig function from script": the plugin's deciphering no longer understands the script |
| `WEB` | no address (SABR) |
| `WEBEMBEDDED` | "This video is unavailable" |
| `ANDROID_MUSIC` | loading rejected |

With the list of attempts, the plugin therefore reads through `IOS` alone.

**December 30, 2026, three profiles the plugin does not have.** Same videos, home connection, no account. The plugin and ours still read through `IOS` alone.

| Profile | Result |
|---|---|
| `IOS_PRODUCER` 0.147.945 | 8 starts out of 8 in our server, first packet in 44 to 167 ms. AAC (`itag` 140). Added as a backup, tried after the configured profiles (`backupClients`) |
| `TV_SAMSUNG` 5.20260707 | 8 starts out of 8 in our server, in Opus (`itag` 251). The address is not signed that day, but its `n` parameter has to be transformed. First packet in 7.2 to 7.3 s: YouTube announces a 6 s ad and refuses the address before its end. Last backup |
| `VISIONOS` 1.02 | Opus, but 0 starts out of 8 in our server. With the requests of yt-dlp 2026.12.12, 3 URLs out of 6 rejected on the first byte. Still discarded |

**VISIONOS 1.02, December 27, 2026, discarded.** Throwaway copy of `real --long`, LibriVox books, anonymous visitor, without account or attestation. On the test machine, both initial openings gave HTTP 302 then 200 on the `0-11862014` request. First packets at 246.7 and 275.3 ms. Command interrupted at 50 s, compilation included, before the seek. In the long check requested afterwards on the first book, visitor and player HTTP 200, same audio range HTTP 302 then 403, same rejection after the single automatic retry. `LoadFailed` at 0 ms, no audio byte read, zero packets, zero missed frames. No format played, no seek possible. Stopped without retesting the second book. No profile added.

---

## Compatibility pitfalls

From the most surprising to the most expected.

1. **An empty search from the first client counts as an answer.** The others are not tried. If YouTube changes the `TVHTML5_SIMPLY` JSON, all prod searches return `empty`, without any error (YT-151).
2. **A track started with `position` ≥ 3 s loses the fallback between clients** on a 403 at opening. A session resume is therefore more fragile than a new playback (YT-277).
3. **A failure in the middle of playback makes the track start again at 0** with the next client. The URL renewal provided for by the code is almost never used (YT-278, YT-279).
4. **YouTube's text does not reach `message` at loading.** It is always "Something went wrong while looking up the track. ", `fault`; the real reason is only in `causeStackTrace` (YT-173). At playback, it is in `message`, with all the clients one after another (YT-170, YT-174).
5. **A blocked video loads just fine**: the failure only comes at playback (YT-156).
6. **All clients need the script to play**, even those that execute nothing (YT-250). An unreadable script, and no script client plays anymore.
7. **The first `/player` changes all the client's following requests**: `EMBED` and `thirdParty` stay stuck to the configuration (YT-106).
8. **A live stream lies about its position.** `isSeekable: true`, duration and position in segment numbers, seek that takes seconds for numbers (YT-200, YT-295, YT-296). In the reference, a network outage of half a second ends it with `finished`. Rust tries to resume the same segment (YT-294).
9. **The client is chosen from the raw text**, not from the parsed URL: `list=` in a search rules out clients (YT-070, YT-071).
10. **Posting an OAuth token erases the `poToken`** (YT-446), and `skipInitialization` does not have the same default through REST and through configuration (YT-445).
11. **The sound is requested with `range=` in the URL**, never with the header, in blocks of 11862014 bytes (YT-268). A larger block would be throttled, according to the code comment.
12. **YouTube sees a Java client**: HTTP/1.1, `Apache-HttpClient` agent, JSON body as `text/plain`, no API key, timestamp sent as text (YT-101, YT-107, YT-381). Changing this may change the responses.
13. **The plugin runs YouTube's script with the server's permissions**, and the script address can designate any host (YT-331). In our server, no script runs.
14. *(removed, specific to the script computation)*
15. **Tokens leak**: in the logs (YT-403, YT-409), in the URL (YT-444), from one track to another (YT-411). An expired token is sent again for 15 s (YT-407), and the device flow loops without pause on an error (YT-404).
16. **A rejected OAuth token prevents the server from starting** (YT-017).
17. **`/embed/<id>` escapes everything**: no timeout, no address rotation. It is called before each `/player` of the first prod client (YT-109).
18. **Two address planners**: `/v4/routeplanner/status` shows the one that is of no use, and `searchTriggersFail` has no effect (YT-027, YT-031). `RotateOnBan` does not work at all with 128 addresses or fewer, nor `NanoSwitch` beyond a /64 (YT-426).
19. **Omitting `clients` does not give the equivalent of prod**: only four clients, and no more artwork (YT-007). The names are case-sensitive and a typo is ignored (YT-006).
20. **A search never shows a live stream**, keeps only the first piece of a split title, and fails entirely on a single non-numeric duration (YT-212, YT-213, YT-215).
21. **Common links lose a part**: `youtu.be/<id>?list=…` ignores the list, `t=` is always ignored, `/embed/videoseries` becomes a video (YT-060, YT-067, YT-069).
22. **The README is wrong**: 400 and not 500 without the source (YT-441); `TVHTML5_SIMPLY` does not load mixes (table 3.1).
23. **Dead code not to port**: global second attempt (YT-072), `mn` host fallback (YT-281), `TV` OAuth warning (YT-121), consent cookie (YT-383), API key.

**Intentional differences**, not to copy: YT-034, YT-109, YT-263, YT-331, YT-403, YT-404, YT-409, YT-411, YT-485.

**Probable defects of the reference, fixed**: YT-106, YT-250, YT-277, YT-278, YT-279, YT-426. YT-277 to YT-279 have the same remedy: after a failure, the next client resumes at the same position.

### Decisions

- **Protected addresses**: not read (section 7).
- **Version followed**: `7e11ffa8` remains the basis of this inventory. Added to it, from the plugin at commit `cf4e0c0`: original audio track before an automatic dub (`da1f471`, changes YT-258), `lockupViewModel` and `pageHeaderRenderer` playlist pages (`b86c840`), live streams requested with `rn=0` (`4f8f4c7`, `3db6a04`), title and author also looked up in `microformat` (`85c8491`), an empty response no longer stops the search from another client (`62046cd`). Its OAuth rewrite changes the configuration and is not published: to take up when it is released in 2.0.0.
- **To examine (noted on December 29, 2026)**: `2.0.0-rc.1` was released on December 28. From commit `cf4e0c0` to `8fb197e`, seven commits, including playback through SABR (`edb5699`), which we ignore (YT-252), and a duration fix (`ed2678e`). Nothing has been taken up or compared. SABR matters mostly if the `IOS` profile closes.
- **Empty search (pitfall 1)**: if the main path of the JSON is missing, it is a failure and the next client is tried. If it is there and empty, the response is `empty`.
- **Data replaceable without recompiling**: YT-500 (deciphering program), YT-501 (client identity), YT-505 (addresses and constants), YT-506 (OAuth). YT-507 is already in the configuration.
- **In the code**: YT-502, YT-503, YT-504. Changing how a response is read requires a test anyway.
- **Counters per client (YT-511)**: kept, they reveal a failure that the responses hide. **Check command (YT-510)**: after the first version.
