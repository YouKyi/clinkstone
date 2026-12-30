# 70 — Our additions

What the server does beyond Lavalink 4.3.0, and what a bot expects from it.

**Source**: a modified, unpublished Lavalink image that was already serving a bot. The Java file names in the Source column are those of this image or of lavaplayer. The two benches that depend on it require `BOT_REPO` and cannot be run without it.

## 1. SoundCloud

Starting point: `30-sources.md`, SoundCloud section. Here, only the differences.

| ID | Function | Exact behavior | Source | Evidence |
|---|---|---|---|---|
| AJO-001 | Format choice | In order: `hls` + `audio/ogg` (`O:`), `hls` + `audio/mpeg` (`U:`), `progressive` + `audio/mpeg` (`M:`), **`hls` + `audio/mp4` (`A:`)**. The order of the SoundCloud list does not matter. | `DefaultSoundCloudFormatHandler.java` | `replay` |
| AJO-002 | MIME type | Equal, or followed by `;`: `audio/mp4; codecs="mp4a.40.2"` is accepted. Upstream, only equality. | same file | `replay` |
| AJO-003 | DRM track | All formats have a protocol that contains `encrypted`: `common` error, "This track is DRM-protected by SoundCloud and cannot be played." Otherwise, no known format: "Did not detect any supported formats". | same file | `replay` |
| AJO-004 | Searches and likes | A track rejected with `common` severity is removed from the list. Any other severity makes the request fail. | `SoundCloudAudioSourceManager.java`, `addIfPlayable` | `replay` (that of `PlaybackSmoke.java`) |
| AJO-005 | Playlists | As upstream: every unplayable track is removed, whatever the severity. | upstream, `DefaultSoundCloudPlaylistLoader.java` | `replay` |
| AJO-006 | AAC in HLS | Fragmented MP4 segments. The initialization segment address comes from `#EXT-X-MAP:URI="…"`. It is read before the others at start **and after each seek**. | `SoundCloudM3uAudioTrack.java` | `replay`, `pcm-diff` |
| AJO-007 | AAC playback | First `soun` track with codec `mp4a`. `suspicious` errors: "No AAC audio track found in SoundCloud stream.", "Unknown MP4 format in SoundCloud stream." | `SoundCloudAacSegmentDecoder.java` | `replay` |
| AJO-008 | Expiring addresses | Segment list requested again after 10 minutes, initialization segment included. Different number of segments, or failure: the old list is kept. | `SoundCloudM3uAudioTrack.java` | `replay`, simulated clock |
| AJO-009 | `client_id` | Added to every request, except to a host that contains `sndcdn.com` or ends with `media-streaming.soundcloud.cloud`: the address is signed. | `SoundCloudHttpContextFilter.java` | `replay` |
| AJO-010 | CDN host | Ours compares the whole domain (`sndcdn.com` or a subdomain), not part of the name. | decision | `unit` |

## 2. Server

| ID | Function | Exact behavior | Source | Evidence |
|---|---|---|---|---|
| AJO-020 | Slow WebSocket client | Send limited to 10 s and 1,048,576 pending bytes. According to the Spring code, the modified image then drops all messages **without closing**: the client believes it is connected. Ours closes with 1011, and session resume takes over. | `lavalink-dependencies.patch` | `ws-diff`, client that stops reading |
| AJO-021 | Up-to-date dependencies | Spring Boot 4.0.10, Tomcat 11.0.30, Java 25, because of known flaws. For us: `cargo deny` on every build. | same file | `unit` |
| AJO-022 | YouTube plugin | Version `7e11ffa8`, with the iOS and Android VR fixes, shipped in the image. | `Dockerfile` | `50-youtube.md` |
| AJO-024 | Health check | A `bash` probe with `/dev/tcp` does not work: our image has no shell. It provides `clinkstone healthcheck`. | decision | image trial |
| AJO-025 | Slow YouTube searches | YouTube takes about 3.5 s to answer a broad search such as `music`. Upstream gives up after 3 s with each client in turn, then fails after about 20 s. Ours waits 6 s for each client, or `socketTimeoutMs` if it is higher, and starts no new client after 12 s. The error log ends with the reason, such as `(network)`. | measured on 2026-12-30 | `slow_searches_are_awaited_within_a_limit` |

## 3. What the bot expects

| ID | Function | Exact behavior | Source | Evidence |
|---|---|---|---|---|
| AJO-032 | Error words | The bot searches `message` and `cause` for: `country`, `region`; `login`, `sign in`, `not a bot`, `age-restricted`, `confirm your age`; `unavailable`, `not available`, `private`, `removed`, `deleted`, `terminated`, `404`, `410`; `401`, `403`, `429`, `forbidden`, `too many requests`, `all clients failed`; `timed out`, `connection`, `broken pipe`, `end of stream`, `socket closed`. The same failure must fall into the same class. | a bot's usage | `replay`: the bot's class applied to both servers |
| AJO-033 | Premature end | The bot waits one second after an early `TrackEndEvent` `finished` to see whether an error arrives. The order `TrackExceptionEvent` then `TrackEndEvent` `loadFailed` must remain that of Lavalink. | a bot's usage | `ws-diff` |
| AJO-035 | Web radios | Endless stream, unknown duration, `isStream` true. Pause cuts the output without closing the connection to the stream. | a bot's usage | `voice-diff` |
| AJO-036 | Voice reconnection | After a dropped connection, the bot sends the same `token`, `endpoint`, `sessionId`, `channelId` again. Lavalink recreates nothing if the connection is still open. | a bot's usage | `voice-diff` |
| AJO-037 | Multiple identities | A bot can open several sessions on the same server, with different `User-Id` values. | a bot's usage | `ws-diff` |

## 4. Site monitoring, specific to Rust

| ID | Behavior | Evidence |
|---|---|---|
| AJO-040 | A failed `loadtracks` adds `data.reason` if the cause is known. `TrackExceptionEvent` then carries `reason` at the top level, without modifying `exception`. | `tools/bench youtube` compares the private error, `tools/bench shoukaku` injects the event with the field into Shoukaku 4.3.0. |
| AJO-041 | `lavalink_source_requests_total` counts by active source, step and result. An expired shared load counts once as `network`, a voluntary abandonment zero. Over 30 minutes and at least 20 operations, alert after 5 minutes above 25% of `changed` or `unavailable`, or 80% with `denied`, `limited` and `network` as well. `missing` enters only the denominator. | `tools/bench api h2 metrics`, `source_counters_only`, `unknown_source_rejected_before_playback`, `count_total_timeout_once`, `tools/watch/alerts.test.yml`. |
| AJO-042 | Local `check` distinguishes free port, server present and unusable configuration. The per-site check decodes 10 s and returns the [documented codes](../operations.md#detect-a-source-failure). | `tools/check-image`, `crates/bench/youtube.py`, `tools/watch/test_watch.py`. |
| AJO-043 | After a missing or rejected track, `check` tries the second one. A rejection at open or during playback gives 1, at search or load 2. Three consecutive runs without success give a single alert, even if the codes alternate. A single recovery on the first 0. | `closed_inputs_and_statuses`, `tools/watch/test_watch.py`. |

Fake sites, 14 cases checked down to the JSON line and the exit code. YouTube uses the IOS profile and SoundCloud its built-in handler. The full YouTube bench passes with the modified image, including the OAuth REST error.

| Simulation | Step | Reason | Code |
|---|---|---|---:|
| YouTube without status | load | changed | 1 |
| YouTube audio 403 on both tracks | open | denied | 1 |
| YouTube 429 | load | limited | 2 |
| Timeout or dropped connection | search | network | 2 |
| Private video | load | denied | 2 |
| Removed video | load | missing | 2 |
| Audio stopped after eight seconds | play | unavailable | 1 |
| First video missing, second playable | play | null | 0 |
| First video rejected at open, second playable | play | null | 0 |
| SoundCloud 404, 403 or 429 | load | missing, denied or limited | 2 |
| SoundCloud 500 | load | unavailable | 1 |

On December 27, 2026, on the test machine, the anonymous read-only check decoded ten seconds on SoundCloud. YouTube rejected the open with ANDROID_VR, IOS, ANDROID_MUSIC and ANDROID. The code observed then was 2. This rejection after load is now 1, as the fake site verifies. `real` gave 22 silent cases on both sides with the original plugin.

## 5. Player sequencing

These fields extend the v4 PATCH. Lavalink 4.3.0 provides no
audio reference for these effects.

| ID | Behavior | Evidence |
|---|---|---|
| AJO-044 | `transition` persists. Duration from 1 to 15,000 ms, zero to disable, `null` to go back to `lavalink.server.transition`. Curves `linear`, `equalPower` by default, `smooth`. | `optional_effects`, `formulas` |
| AJO-045 | The crossfade targets the end of the audio or `endTime`. Each track is filtered separately. The sum is clamped before the volume. At the midpoint, `finished` end then start at the position reached. | `midpoint_is_heard_before_promotion`, `tools/bench transitions` |
| AJO-046 | A live stream, an unknown duration, a track shorter than twice the fade, a seek too close to the edge or a late next track leave the ordinary join. An early end does not cut the fade-in. | `fallback_keeps_all_direct_packets`, `late_open_never_shortens_the_outgoing_track`, `early_eof_or_a_blocked_tail_does_not_stop_the_ascent` |
| AJO-047 | `skipToNext: true` after any installation of `nextTrack`. Without a next track, 400. The track continues until the next one is available. `replaced` end then start. When paused, cut and resume unless pause is explicitly requested. | `skip_waits_for_a_ready_successor_and_reports_failure`, `skip_paused_or_live_is_a_cut`, `tools/bench shoukaku` |
| AJO-048 | `pauseEffect` is `null` or an object with `type` among `fade`, `tape` and `duration` from 1 to 2,000 ms. The response immediately gives the requested pause state. The ramp down and ramp up are reversible. | `pause_reverses_and_resumes_direct`, `tape_consumes_a_whole_number_of_packets`, `tools/bench transitions` |
| AJO-049 | Seek and markers apply to the displayed track. Before the midpoint, seek puts the next track back to the start and `nextTrack: null` raises the outgoing track's volume again. After the midpoint, seek removes the outgoing track. Stop, destroy and replace remove both. | `controls_on_both_sides_of_the_midpoint`, `markers_follow_the_visible_source_and_skip_at_end`, `stalled_incoming_uses_the_visible_track_for_stuck` |
| AJO-050 | A cancellation during pause leaves no audio from the next track on resume. An incoming track that fails or ends before the switch lets the outgoing one run to its end. | `cancelling_while_tape_is_stopped_restores_only_the_old_track`, `short_incoming_before_midpoint_preserves_the_outgoing_end`, `command_sequences` |

## 6. WebAssembly sources

[Contract 1.x](../native-plugins.md) extends the Rust server.

| ID | Behavior | Evidence |
|---|---|---|
| AJO-051 | Audiomack by track, album or list URL, 1 MiB and 500 tracks at most. A missing item gives `empty`, an unrecognizable response gives `changed`. | `catalogue`, `missing_and_changed`, `native::tests::fixtures` |
| AJO-052 | Cleartext HLS by module. Variants can start from the root. List, variant, segment and redirect stay within the declared domains. An encrypted list is rejected. After a dropped connection, the decoded samples are identical. | `playlist_rules`, `native::tests::example_hls`, `tools/bench shoukaku` with both modules |
| AJO-053 | Mirror without credentials through the LavaSrc providers. ISRC first by default, duration checked on the ISRC and on the text, a single level. The explicit mirror keeps its identifier. | `native_choices`, `contract_additions`, `example_hls`, `tools/bench lavasrc` |
| AJO-054 | `check source=identifier` opens the first track of the installed module and decodes ten seconds. The monitoring keeps codes 0, 1 and 2. | `closed_inputs_and_statuses`, `tools/watch/test_watch.py`, real trial |

## 7. Radios and large lists

| ID | Behavior | Evidence |
|---|---|---|
| AJO-055 | Optional sharing when starting at zero, one reader per public address, one render per volume, direct Opus at 100. | `shared_packet_keeps_its_level`, `direct_and_churn`, `tools/bench radios` |
| AJO-056 | Independent filters, volume change, pause and crossfade. Lag does not block the station. The last one leaving releases it. | `independent_mix_volume_and_pause`, `subscribers_release_the_source`, `error_is_delivered_after_the_same_prefix`, `tools/bench radios` |
| AJO-057 | `pageSize` from 1 to 500, `data.info.next` signed and bound to the identifier and the process, 4 KiB and 15 min at most. | `signed_pages`, `tools/bench lavasrc` |
| AJO-058 | Order and duplicates preserved on a stable list, relative selection, next page can be requested again, ordinary loading unchanged. | `tools/bench lavasrc` and control `LVRS_BEFORE` |

## 8. Full playback

| ID | Behavior | Evidence |
|---|---|---|
| AJO-059 | `check --full` reads at most eight tracks in parallel in real time, with no fallback or live stream. 15-minute limit and natural end within 2 s or 1%. | `full_tracks_and_duration`, `full_refuses_radio_before_open`, `full_sample_waits_for_the_last_frame`, `full_probes` |
| AJO-060 | After the open fails, the YouTube profiles rejected with HTTP 403 on the media make another pass after 1 s, without a format cache. Rejection of the video does not trigger this pass. | `crates/bench/youtube.py` with `gate`, `gate-all`, `profiles-open` and `private` |
| AJO-061 | YouTube file, target of at least 30 s and reserve of 1 MiB at most. Silence tolerated for at least 10 s. After a network outage, 5xx or 403 from the media, 12 passes at most in 45 s at the same byte, even if the other profiles fail on the video info. Rearmed after a minute without an outage. `--full` keeps the cause from the current profile without the address. | `youtube::outage::files` with `quiet8`, `quiet20`, their `x25` variants, `quiet12`, `flaky` and `offline`, `minute_without_failure_rearms_both_limits`, `read_wait_leaves_room_for_recovery`, `full_probes` with `profiles-cut` |
| AJO-062 | Intentional difference from the reference mirrors. The LavaSrc and WebAssembly mirrors ignore SoundCloud previews even if ordinary search allows them. The full check classifies an identified preview as `missing`. | `mirrors_skip_previews_even_when_search_includes_them` |
| AJO-063 | `sources.radio` off by default. `radiosearch:` returns at most 20 stations without opening a stream. `radio:` loads a station by UUID. On open, the directory counts the listen and provides the address to the HTTP reader. Fallback to the saved address if unavailable, sharing through `sharedStreams`. | `radio_is_opt_in_and_shareable_without_http`, `radio_search_and_uuid`, `radio_filters_formats_before_opening`, `radio_directory_limits_and_user_agent`, `radio_tries_one_other_address`, `radio_queries_the_directory_before_opening_the_stream`, `radio_click_follows_a_move_and_rejects_internal_addresses` |
| AJO-064 | Optional Audius module, `ausearch:`, track, album, list. Direct MP3 playback after rights are checked again. No mirror, shared cache or monitoring. | `plugins/audius` with `catalogue` and `restrictions_apply_again_when_opening`, `audius_metadata_is_not_cached`, `tools/watch/test_watch.py` |
