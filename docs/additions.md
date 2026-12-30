# What Clinkstone adds to Lavalink

These features add to the Lavalink v4 API. A client that ignores them sees no difference.

Three rules apply to all of them:

1. **Turned off, a feature costs nothing**: no thread, no memory, no request.
2. **Turned on, its cost is measured** before adopting it.
3. **Design and code are ours.** Code taken from other projects is named in [NOTICE](../NOTICE).

## Transitions

Three optional fields complete `nextTrack` in a player `PATCH`. The settings come back in the player object and stay active until they are changed or the player is destroyed.

| Field                                                   | Effect                                                                                                                                                                                                                 |
| ------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `transition: {"duration": 6000, "curve": "equalPower"}` | Crossfade of 1 to 15,000 ms of heard audio. Zero turns it off for this player. `null` restores the server setting.                                                                                                     |
| `skipToNext: true`                                      | Moves on as soon as the next track is ready. Accepts `nextTrack` in the same PATCH. Without a next track, error 400. The command disappears at the switch. From pause, hard cut and resume unless with `paused: true`. |
| `pauseEffect: {"type": "fade", "duration": 300}`        | Ramp down and up in 1 to 2,000 ms. `tape` also varies the speed. A reversal starts again from the heard level. `null` disables the effect.                                                                             |

The server leaves the crossfade off by default. To enable it, set `lavalink.server.transition.duration` and optionally `lavalink.server.transition.curve`. The accepted curves are `linear`, `equalPower` (default) and `smooth`.

- The player prepares the next track ten seconds before the crossfade, taking `endTime` into account. For a live stream, an unknown duration, one of the tracks shorter than twice the crossfade, a seek too close to the end or a late next track, it keeps the ordinary join. A next track unavailable at the end can still cause a network gap.
- The mix follows each track's filters and comes before the volume. With `equalPower`, two identical in-phase sounds can exceed full scale. The player then clips the sum to the i16 range. Direct Opus resumes after the mix.
- In the middle of the sent audio, `TrackEndEvent` (`finished`, or `replaced` on an immediate skip) precedes `TrackStartEvent`. The position and the markers follow the visible track. A seek before the middle puts the next track back to its start. After, it drops the outgoing one. Cancelling the next track before the middle brings the outgoing one back up.
- The response to the pause immediately gives `paused: true`. The position advances until the audio stops. The player keeps the unconsumed samples for the resume.

A crossfade decodes two tracks at once. On the bench, 25 simultaneous six-second crossfades take the processor from 6 to 98% of one core in Opus and from 57 to 82% in AAC, then it goes back down. Under a one-core cap, these 25 crossfades pass without silence.

[Detailed behavior and tests](inventory/70-additions.md#5-player-sequencing).

## Lyrics and chapters

Same routes and same events as LavaLyrics and SponsorBlock, so that existing clients work. Line-by-line lyrics live, and word by word when the provider gives them, in an optional field.

LRCLIB works without an account as soon as LavaLyrics is declared. The other providers come from LavaSrc. Without an LRCLIB entry in `plugins.lavasrc.lyrics-sources`, it steps in last. With `lrclib: false`, it stays disabled. Nothing is requested until a client has opened the lyrics. The details of the routes, the timestamped words and the four SponsorBlock 3.0.1 events are in [the inventory](inventory/81-known-plugins.md).

## Holding up against dropped connections

On a bot in service, tracks stopped after a 3 s delay, for example on return from a long pause. The reference requests nothing again, and we had copied this behavior. Five deliberate differences:

- **Network.** A connection kept too long is not reused. An interrupted chunk or stream is requested again on a new connection, 5 attempts and 20 s at most, with no audio repeated or skipped. The final error keeps Lavalink's text.
- **Long pause.** A paused player is no longer cleaned up after 60 s without a frame request.
- **Paused radio.** Lavalink resumes a live stream with the audio kept from before the pause, then jumps to the present. Here, after more than 5 s of pause, the kept audio is thrown away and the radio is reopened live, with no event and with a position that carries on. A track, or a YouTube live stream where you can go back, resumes where it was.
- **Empty channel.** When the last listener leaves, Discord removes the encryption key and Lavalink stops the track after 60 s. Here it advances without sending anything: on return, a radio is live and a track is where it should be. The bot is still free to pause or to leave the channel. The audio keeps being downloaded with no listener.
- **Link with the bot.** With session resume requested, events not yet sent survive the dropped connection. Without it, the session is destroyed, like the reference: keeping players that nobody claims would make two voice connections for the same channel.

After a dropped connection, the decoded audio is identical to that of a playback without incident on six formats.

## Extra sources

[Audiomack](native-plugins.md) is an optional WebAssembly source. A track, album or list URL provides the metadata. The server looks for the audio through LavaSrc's `providers`. The contract also accepts HLS for a source that gives a clear stream.

A survey of December 28, 2026 ruled out four sites.

- **Mixcloud** provides the search, show, profile and list metadata. Only 2 shows out of 10 matched the first mirror of eligible duration, below the threshold of 5.
- **Pandora** redirected the track, the album and the search to a country or region restriction.
- **Amazon Music** gave no usable track metadata in the public responses tested (track, album, list and search). [The API is reserved](https://developer.amazon.com/docs/music/API_web_overview_v2.html) for approved developers.
- **Gaana** answered 403 to the track, album and search URLs. The cause remains unknown.

## Radios and large lists

- **One radio, several channels.** `lavalink.server.sharedStreams`, disabled by default, shares HTTP and Twitch live streams started at zero. A single player feeds the channels on demand. Filters and transitions stay local. The YouTube live stream keeps its individual player.
- **Large lists.** On sources that can continue, `loadtracks` accepts `pageSize` (1 to 500), then `page`. The signed cursor expires after 15 minutes or on restart. Without `pageSize`, ordinary loading keeps its limits.

See the [user guide](operations.md#radios-and-large-playlists).

## Full playback, radios by name and Audius

- `check --full` follows each file at real speed to its end, within the limit of 15 minutes per track and eight simultaneous playbacks. It reports the announced duration, the decoded duration and the resumes.
- `lavalink.server.sources.radio` is off by default. With the source active, `radiosearch:fip` asks Radio Browser for the stations and `radio:<stationuuid>` selects one. Only playback contacts the station. [Sharing between channels](operations.md#radios-and-large-playlists) reuses `sharedStreams`.
- The [Audius module](operations.md#install-audius) accepts `ausearch:` and track, album or list URLs. It checks access before playback, with no mirror and no background polling.

## Operations

[Checking the installation and the sites](operations.md#detect-a-source-failure), counters per step, Prometheus rule, scheduling examples and tracking of upstream projects by Renovate. The optional `reason` field in load errors and `TrackExceptionEvent` distinguishes missing, rejection, rate limiting, unavailability, response not understood and network.

No additional thread or periodic wake-up in the server.

The [operations guide](operations.md#diagnose-a-silent-voice-channel) details on-demand diagnosis, the Opus bitrate, the JSON logs and the per-source proxies. Resume probes the old link left open with the same `User-Id` when the bot has enabled resume. After two seconds without a response, it keeps the players and the queue. On a grouped reconnection, four DAVE computations can run at once, without blocking the network waits. See [SES-007](inventory/10-server.md#4-sessions-and-resume).

For YouTube, two profiles are tried after the configured ones, with no change to `application.yml`: `IOS_PRODUCER`, then `TV_SAMSUNG`, whose protected addresses go through an [isolated process](design.md#security). See the [profile table](../crates/sources/reference/youtube/README.md#configuring-the-profiles).

[`tools/bench listen`](../README.md#hear-it-without-discord) plays
a signal or a local file through the fake voice for listening. The `archive` target delivers
the [Linux server and its systemd unit](operations.md#install-on-linux).
[`bench`](operations.md#how-many-voice-channels) estimates local capacity in
Opus, in AAC and with filters. The [Shoukaku examples](../examples/shoukaku/README.md)
cover the empty channel, the restart, the move between two servers and
the bot dropping.

## What does not go in

Deciphering of protected catalogs, tokens forged to pass an anti-bot check, pools of shared accounts. Server-side queue and recommendations: that is the bot's job.
