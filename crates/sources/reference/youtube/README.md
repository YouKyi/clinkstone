# YouTube

The `youtube` source loads videos, `ytsearch:` and `ytmsearch:` results, playlists and mixes. It reads the direct audio URLs that YouTube accepts, including segmented MP4 live streams. Protected addresses are a [last resort](#protected-addresses). It calls no deciphering service. A successful metadata response therefore does not guarantee that the audio server will accept the URL.

The reference combines Lavalink 4.3.0, lavaplayer 2.2.7 and `youtube-plugin` at commit `7e11ffa8`. Six fixes from the plugin, tracked up to `cf4e0c0`, are carried over below. The bench checks the version and the digest of the JAR it runs.

## Plugging in the source

The server provides its protected HTTP client, with the desired timeouts and rotation plan. It keeps a clone of the source for administration operations. The [registry documentation](../../README.md) describes `Source`, `Playback` and the reading thread.

```rust
let youtube = sources::youtube::new(client, options).await?;
if youtube.enabled() {
    sources.plugins.push(Box::new(youtube.clone()));
}
```

For the built-in source, the registry sets `options.builtin = true` and uses `sources.builtins`. This variant also accepts the `LL` and `FL` playlist identifiers. The search prefixes and the source name stay the same. The server still has to wire up the routes and their authentication.

## Configuring the profiles

Example with the full list. The server deserializes the `plugins.youtube` section into `sources::youtube::Options`.

```yaml
plugins:
  youtube:
    enabled: true
    clients: [TVHTML5_SIMPLY, MWEB, WEB, ANDROID_VR, WEBEMBEDDED, IOS, ANDROID_MUSIC, ANDROID]
    allowSearch: true
    allowDirectVideoIds: true
    allowDirectPlaylistIds: true
    playlistLoadLimit: 6
```

| Profiles                       | Loading                                               | Playback and REST stream                  |
| ------------------------------ | ----------------------------------------------------- | ----------------------------------------- |
| `ANDROID_VR`, `IOS`, `ANDROID` | Videos, searches, lists and mixes                     | Direct URL                                |
| `ANDROID_MUSIC`                | Videos, searches and mixes                            | Direct URL                                |
| `IOS_PRODUCER`                 | Videos without `list=`                                | Direct URL, AAC only                      |
| `TV_SAMSUNG`                   | Videos without `list=`                                | [Protected address](#protected-addresses) |
| `MWEB`, `WEB`                  | Videos, searches, lists and mixes                     | No                                        |
| `TVHTML5_SIMPLY`               | Videos and searches without `list=`                   | No                                        |
| `WEBEMBEDDED`                  | Videos without `list=`                                | No                                        |
| `MUSIC`                        | Music search only                                     | No                                        |
| `TV`                           | The plugin discards this profile at load time, YT-121 | No                                        |

For a single video, the source first tries the available players, then the recently rejected players, then the metadata profiles. Each group keeps its relative order. The list above starts with `TVHTML5_SIMPLY` for a search and with `ANDROID_VR` for a video at startup. The source keeps the configured order in the diagnostics even if the attempts change order. It stops the attempts on a private video. An empty search moves on to the next profile and stays empty if none finds a track, even after an incident on another profile.

The server adds `IOS_PRODUCER` then `TV_SAMSUNG`, which the plugin does not have, after the configured profiles, so that a video keeps a way in if YouTube closes `IOS`. They are only tried once the others have failed. `plugins.youtube.backupClients` replaces this list, and `[]` empties it. They are not added when playback is disabled on every profile. ARMv7 only has `IOS_PRODUCER`.

Without `clients`, the profiles are `MUSIC, ANDROID_VR, WEB, WEBEMBEDDED`, with no artwork. For music search with an explicit list, add `MUSIC`. For each explicit profile, `clientOptions.<profile>` accepts `playback`, `videoLoading`, `playlistLoading` and `searching`, all true by default. These options can disable a capability. They do not make playable a profile of the plugin that requires a transformation. If the list allows no playback, a warning names the four direct profiles to add.

The `frameBufferDurationMs` field sets the playback reserve of `HttpInput` (5,000 ms by default). The `scriptHosts` field limits the HTTPS hosts allowed for the timestamp lookup, redirects included. Its default value is `[www.youtube.com]`. The HTTP client's internal network check stays active.

### Protected addresses

YouTube scrambles the signature (`s`) and the `n` parameter of some addresses. Only its player script knows how to restore them. For `TV_SAMSUNG`:

1. The server downloads the script named by the `/embed/` page, from the hosts of `scriptHosts` (8 MiB at most), and sends its timestamp with the request.
2. An [isolated process](../../../../docs/design.md#security) runs [`yt-dlp/ejs`](../../src/youtube/data/ejs/) on it. The first video pays for the complete analysis. The result stays in memory, about 4 MiB, for the life of the script (`scriptSeconds`, one day). The following videos only need a short computation.
3. The restored address is checked again, then opened once the ads announced by YouTube would be over, 10 s at most. The audio server refuses it before. The analysis runs during this wait.

If the first track is stopped, the analysis goes on for the next one. A script that cannot be solved is not analyzed again for ten minutes. Without this profile being used, there is no process, no script and no memory.

To update `ejs`, replace the two files, then `SHA256SUMS` and `crates/bench/upstream.txt`. A test compares them. Another test checks the answers on real players, which are not in the repository: give their directory in `LVRS_PLAYERS`, with the answers of another engine in `expected.json`.

### Data and accounts

The three [built-in files](../../src/youtube/data/) are enough in anonymous mode. To replace them, copy `clients.json`, `api.json` and `oauth.json` into a protected directory and set `plugins.youtube.directory`. Each regular file is limited to 64 KiB. `youtube.reload().await` validates the whole set before replacing the data. A failure keeps the active version. Ongoing playbacks keep their generation, the accounts and the counters survive. The API hosts, the limits and the redirect checks stay in the code.

- A configured `remoteCipher.url` is ignored with a warning. The URL is neither contacted nor logged.
- For `WEB` and `WEBEMBEDDED`, set `pot.token` and `pot.visitorData` together. A visitor identifier repeated in the tracking data does not make the load fail. Errors that reflect an access token or a `poToken` are masked.
- For OAuth, enable `oauth.enabled` and configure `oauth.vr` or `oauth.tv`. Without a subsection, the plugin chooses TV. Set the `vr.clientId` and `vr.clientSecret` or `tv.clientId` and `tv.clientSecret` fields in `oauth.json`. If they are missing, the account is ignored with a warning and startup continues. A configured application with a rejected `refreshToken` fails during its initial check.
- Without a `refreshToken`, the log gives the site and the short code to enter, unless `skipInitialization` is true. Access to the log must be limited to operators. The prompt and its outcome carry the Java name `dev.lavalink.youtube.http.YoutubeOauth2Handler`. The log contains neither the private device code nor the tokens. Linking TV gives no additional playback capability.
- For a track token, use `on.with_user_data(Arc::new(data))` at opening. `vr-oauth-token` applies to `ANDROID_VR`, `oauth-token` is reserved for TV. These fields stay out of the encoded track and disable the reuse of an anonymous response.

The `get_config`, `post_config`, `device_prompt` and `exchange_token` functions distinguish `Account::Tv` from `Account::Vr`. The exchange paths, the bodies of these operations and their responses are private. `stream` provides `content_type`, `content_length` and `read`. `metrics()` gives, per profile, the successes, empty responses, rejections, logins required, script errors and HTTP errors, with the alert on the first profile.

### Playback and resumes

The source keeps up to 64 reusable anonymous formats, up to 30 s before `expire`. Live streams and URLs without expiry are excluded. On the first rejection, it removes the entry and requests the format again. Only the profiles that need it at load time query the remote player for its public timestamp. A text search over 8 MiB at most extracts `signatureTimestamp` or `sts`. Simultaneous requests share the result, kept for 24 h by default.

The API query POSTs can be replayed after a close without a response, like the HTTP client's GETs. The total is limited to five sends, four with rotation. OAuth exchanges are excluded. Resuming a compatible stream keeps the position in bytes. When the profile also changes format, the new container is repositioned at the time of the audio already handed to the player. The `Player` keeps the output time after filtering and the remainder of an ongoing seek.

A 403 from the audio server triggers a new format request. If a still-valid URL and its renewal are both rejected, the player goes behind the others for ten minutes. Loading the next video and opening it consult the same state. It survives a data reload. Searches, lists and mixes keep their order. `/player` errors, expired URLs and attempts with a track token demote no profile.

If all players are rejected, they return to their starting order. When another request is already trying a demoted profile, loading, opening and resuming give priority to the other available profiles. If those fail or there are none, the request tries the busy profile without waiting. A successful playback restores it. A cancelled attempt frees the slot. The resume keeps the deferred profiles among those left to try.

The `busy` scenario of the fake site keeps a first load in progress on the only profile, `ANDROID_VR`. A second request loads the track, opens it and hits a 403 on the second block. The bench checks that both loads return the same track, that the resume restarts at the same byte and that the Opus packets match Java's. In `gate-busy`, both profiles have already suffered a rejection. The bench checks that `IOS` goes ahead of the busy `ANDROID_VR`, then that the latter takes over after two rejections during playback on `IOS`.

A track identified as original by `audioTrack.displayName` comes before an automatic dub, even if the latter has a higher bitrate. The `descriptive` mention excludes this priority choice. Failing an original, the source compares the default tracks. An explicit choice of `itag` keeps priority.

## Verifying and tracking a version

From the repository root, run the following checks. The last one requires the local image `lvrs-ref-bot:4.3.0`, a modified Lavalink that is not published: only the maintainer can run it for now.

```sh
tools/cargo test
tools/cargo clippy --all-targets -- -D warnings
tools/cargo fmt --check
tools/cargo clippy --offline --locked -p sources --features youtube-tests --all-targets -- -D warnings
crates/sources/reference/youtube/check
```

`crates/sources/check` discovers the bench. Without an argument, [check](check) uses the JAR from the `lvrs-ref-bot:4.3.0` image. To check another version, pass the 40 hexadecimal digits of the commit and the SHA-256 of the JAR offered on [Maven](https://maven.lavalink.dev/snapshots/dev/lavalink/youtube/youtube-plugin/). The two abbreviations below are also recognized.

```sh
crates/sources/reference/youtube/check 7e11ffa8 47529702b4ea77fefc272ccfb2dfc698d42d0339fd0766505cd781adc0d3098a
crates/sources/reference/youtube/check cf4e0c0 9bf9a7537f33d92c4bb43256fc9927954476a0029d60d996d6378badcfee701e
```

The full revisions are `7e11ffa8e378047f92cf6f61306be769d3bddb80` and `cf4e0c0d55f63549405160682380c68430d499d8`. The explicit download is limited to 16 MiB and 45 s. The bench also checks the cache, the digest in the container and then the version reported by `/v4/info`. A difference stops the comparison.

The [replay](replay) isolates the fake HTTPS YouTube and the players from the outside network. The plugin sees the same responses as Rust. The [scenarios](reference.py) and the [comparator](compare.py) check encoded tracks, result order, metadata, errors, request order, method, host, path, user agent, content type and JSON. Private headers are kept only as booleans. The traces stay in `target/youtube/replay-<commit>/`. The keys and the temporary Docker resources are deleted. The Rust Docker tests use `#[ignore]` and the `youtube-tests` feature.

### Replay results of December 26, 2026

Both versions pass the 14 tests, including 1,944 JSON mutations, and each answers 75 loads. The bench strictly compares the common requests after checking the known differences. It counts 279 of them for `7e11ffa8` and 294 for `cf4e0c0`.

| Case      | Plugin `7e11ffa8`                                                      | Tracked plugin `cf4e0c0` and Rust                                                                           |
| --------- | ---------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------- |
| `da1f471` | Dub at 128 kbit/s                                                      | Original at 80 kbit/s. An audio description leaves the default track.                                       |
| `b86c840` | No track with the new WEB blocks                                       | Two `lockupViewModel` pages, track at index 1 selected. The `pageHeaderRenderer` header is also recognized. |
| `4f8f4c7` | First live stream request with `range=0-11862014` when `rn` is missing | First request with `rn=0`, without a range.                                                                 |
| `3db6a04` | Keeps `rn=27`                                                          | Same value kept. Both live streams reach `sq=13` then `14`.                                                 |
| `62046cd` | First empty result is final                                            | Next attempt, then return of the first useful response or of the empty result.                              |
| `85c8491` | Fails on the missing title                                             | Falls back to `microformat`, then `Unknown title` and `Unknown artist` if needed.                           |

**Three other differences between the JARs** appear on the bench. It names them explicitly.

- On 17 searches and mixes, `92004cf` loses the duration of `lengthText.simpleText`. The new JAR returns `9223372036854775807` ms. Rust keeps the 8,000 ms of `7e11ffa8`. The comparator checks the eight duration bytes and that all other bytes are identical.
- The anonymous GETs `/youtube` and `/youtube/vr` change from `{"refreshToken":null}` to `[]`. The OAuth rework and `withMetadata` stay out of this update.
- The GitHub version check at startup disappears from the new JAR. Rust omits it too (YT-034).

The playback profiles are disabled so that loads are compared in equal order. Another scenario checks their real priority and the order of errors. Java keeps a video's EMBED fields on its subsequent requests (YT-106). The bench checks their value before excluding them from the comparison. The raw REST stream is identical byte for byte. A rejected TV alone gives 500 with the plugin and 400 in Rust, which discards it before any call.

A dropped connection at 8,192 bytes followed by a rejection makes both JARs start over from zero, that is 421 packets of which 20 are repeated. Rust resumes at the same byte and delivers the 401 packets of the reference. A seek to 4,000 ms followed by a rejection delivers zero packets in the plugin. Rust returns the same bytes as a seek without failure. Switching from Opus to AAC stereo 44.1 kHz with the real `Player` keeps the position on a synthetic signal from 300 to 1,100 Hz. Over the two replays, 402 packets were read up to 8,020 ms, with no missed slot or break, with a maximum difference of 25 Hz per 100 ms window. The MP4 live stream with `emsg` and a `sidx` index gives 96 AAC blocks at the Rust player input and 101 Opus packets at the Java output. These units differ.

### Startup times on the fake site

The measurement starts at the playback request after loading. The fake site timestamps the sending of the first byte. The consumer measures the first Opus packet. Each container uses one processor. After a warm-up, the table gives the median of five playbacks for the explicit replay of `7e11ffa8`.

| Scenario                                  | First byte sent (ms) | First packet (ms) |
| ----------------------------------------- | -------------------: | ----------------: |
| Java, VR, new manager                     |              154.357 |           155.463 |
| Java, VR, reused manager                  |               49.163 |            49.770 |
| Rust, VR, no cache                        |               46.336 |            46.879 |
| Rust, VR, with cache                      |                2.101 |             2.506 |
| Rust, full list, TV load then VR playback |               46.201 |            47.130 |
| Rust, full list, VR load and playback     |                3.545 |             3.835 |

To isolate the cost of rejections, each pair of tracks uses a new source with the full list. The fake site rejects VR twice and gives the same Opus signal to IOS. On the first opening the player renews VR then moves to IOS. The next one loads and opens directly on IOS. The medians of five pairs go from **95.728 to 3.136 ms** with this bench and from **95.749 to 3.258 ms** with the other JAR. The test checks the profiles actually requested, the return to the initial order when all fail and the 600 s delay on a simulated clock. These local figures do not predict the Internet delay.

## Daily public comparison

```sh
crates/sources/reference/youtube/real
```

[real](real) runs the reference plugin and the Rust `Player` at each shared start signal, first profile by profile, then with the full list. It plays two audiobooks by H. G. Wells read by Cliff Stone for LibriVox, [The Time Machine, version 7](https://www.youtube.com/watch?v=LlRS-4Ad10Q) and [The War of the Worlds, version 5](https://www.youtube.com/watch?v=Cyu6on6oLQU), from the [public domain](https://librivox.org/pages/public-domain/). No search chooses the content. No account, Discord access or audio storage is needed.

Each profile's manager stays in memory between the two books. The native Java decoders are loaded before the first start. Each line gives the format requested from the audio server, its last HTTP code, the 403s, the number of packets obtained and the delay of the first packet after loading. Both players consume up to 500 packets as soon as they are available, that is ten seconds of audio. Rust skips the network when a profile has no playback capability. A dash means that no audio response was observed or that no first packet was delivered.

The budget is two minutes, preparation included. The exit code is 0 if Rust returns at least as many packets as the plugin in every case, 1 if a case loses packets and 2 if the comparison stays incomplete. A line marked `silent` reports a shared failure that does not trigger the regression alert. The separate `real --long` run keeps the real-time check with a seek near the end. It is excluded from the daily check.

### Measurement of December 26, 2026

**22 cases in 24.7 s, no relative loss.** The four lines that deliver audio use AAC `itag=140`, HTTP 200 and 500 packets per player. The cells give the first-packet delays in milliseconds, in the order of the two books.

| Profile                                                       | Plugin `7e11ffa8`                              | Rust                                                          |
| ------------------------------------------------------------- | ---------------------------------------------- | ------------------------------------------------------------- |
| `IOS`                                                         | 728.3 / 431.8                                  | 101.4 / 514.9                                                 |
| Full list                                                     | 1,216.2 / 1,548.3. One 403 before each success | 380.9 / 523.5. Two 403s on the first book, none on the second |
| `ANDROID_VR`                                                  | Opus 251, one 403 per book, zero packets       | Opus 251, two 403s per book, zero packets                     |
| `ANDROID`, `ANDROID_MUSIC`                                    | Zero packets, no code from the audio server    | Same                                                          |
| `MUSIC`, `MWEB`, `TV`, `TVHTML5_SIMPLY`, `WEB`, `WEBEMBEDDED` | Zero packets, no code from the audio server    | Profiles without playback, zero packets                       |

For VR, [the range test](../../../../docs/inventory/50-youtube.md#12-unchecked-points) established that the server delivers only about the first megabyte and rejects more distant chunks. Both players request the range `0-11862014` from the start. They therefore receive a 403 before the first packet. The daily check reproduces this rejection from the start. It does not redo the search for the limit.

On the second book, Rust avoids the VR rejection with the full list, but the public delay increases despite this. This single run, on two different books, demonstrates the saving in requests. The local measurement quantifies the gain under repeated conditions. In this test, no profile provided playable Opus. IOS is the only standalone player that provided audio.

A first public run was discarded because Java received the AAC with HTTP 200 without being able to load `libconnector.so` from the temporary directory. The image now places this library read-only and checks AAC and Opus at startup. A long run had made it possible to play three minutes on IOS, seek to ten seconds before the end and then reach the natural end. This long check was not repeated here.
