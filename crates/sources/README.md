# Plug in a source

## At startup

- Share the `tls_roots()?` roots with voice. `SSL_CERT_FILE` adds PEM authorities to those of `webpki-roots`. A read error or a file without a certificate stops initialization.
- Create **a single** plan with `RoutePlanner::new(rate_limit).await?` and clone the same `Option<Arc<RoutePlanner>>` into each `http::Config`. The API uses `status()`, `free(ip)` and `free_all()`. Without a block, no plan. `RotateOnBan` without a first address returns an error for the HTTP 500 status of RP-085.
- Create one `http::Client` per source. Its clones share cookies and connections. The 1024 positive DNS entries are shared by the process for 30 s. On each use, all IPs go through `address_allowed` again with the client's exceptions. `allowed_hosts` is empty by default. An exception designates an exact ASCII name or a canonical IP and allows all its ports. The proxy must accept numeric targets, including for `CONNECT`.
- `Sources::new(client_http, config)?` enables HTTP by default. With `local_root: Some(path)`, the requested path and the link target must stay under this root. Relative paths start from the working directory. `frame_buffer_duration_ms` is 5000 by default.
- In `builtins`, use `bandcamp::new(client, ms)`, `twitch::new(client, ms)`, `vimeo::new(client, ms)` and `niconico::new(client, ms)` according to the enabled sources. `ms` reuses `frame_buffer_duration_ms`. Twitch waits for the first channel to load or play before requesting its keys.
- `coalesce`, on by default, shares simultaneous requests for the same reference and keeps 128 successes for 5 s. 64 loads run at the same time, 5,000 at most wait. Details in `reference/soundcloud/README.md`.

## LavaSrc 4.8.3

The server finishes building the sources with `lavasrc::install_at` at the position of the plugin
in the list of declarations and manifests. It shares the roots, the routing plan and the player's
buffer duration. `lavasrc::install` adds the handlers at the end of the list.
The first value is already an `Arc<Sources>`. The handlers added in `plugins` keep
a weak reference to this set. Tokens are requested on first use. If YouTube and
yt-dlp both declare themselves as `youtube`, the first registered handler opens the tracks.

The server keeps the second value for `plugin.patch(&body)` on the JSON body of
`PATCH /v4/lavasrc/config`. The library also exposes `plugin.search(query, &["track", "album"])`
and `plugin.lyrics("lrclib", &track)`. Their routes belong to the LavaSearch and LavaLyrics plugins.
An empty list of types requests all types and a search that returns `None` passes to the
next handler. For the REST response, use `lavasrc::plugin_info(&track)?` and the
`plugin_info` field of `LoadResult::Playlist`, including when it is `{}`.

The player keeps the original track. Only at open time, its `Playback` waits for the provider
search in a queue independent of the 64 REST slots. A result likely to point back
to another mirror is ignored. A given track shares its choice between opens, within the limit
of 128 choices for 300 s, with 128 KiB at most per result. A PATCH changes subsequent calls
without cancelling loads already under way or emptying the result caches.

The [bench and report of the work package](reference/lavasrc/README.md) detail the tested contract,
the account limits and the playback differences.

## Loading and opening

Implement `Source` and add the source with `sources.builtins.push(source)` or `sources.plugins.push(source)`, before sharing `Sources`. The order is `builtins`, `local`, `plugins`, `http`. References already carrying a probe go only to the local and HTTP sources.

- `name()` gives the name written in the track. `load(&Reference)` returns a future. `Ok(None)` passes to the next one. `Item::Result(LoadResult::Empty)` stops the search. `Item::Reference` restarts the search for five rounds in total. `Sources::load` wraps the errors. For `Item::EncodingError` (SRC-015), the encoding message is kept. The API builds the cause `com.sedmelluq.discord.lavaplayer.tools.FriendlyException: {message}` from the returned message (`LOAD_CAUSE` in the general case), then repeats the nested causes in order.
- `Track` is the re-exported type `track::EncodedTrack`. Fill in `info`, `source_name`, `source_data` and `position` (0 at load). The source bytes stay opaque. HTTP and local use `Track::probe_data` and `probe_info()`.
- Use `track.encode()?` and **`sources.decode(encoded)?`**. The latter checks the active sources and the probes (TRK-019/020). A track can come directly from the API without prior loading. Validate its fields before any use.

For each track, including the next one, create `let (on, guard) = Playback::new(tokio::runtime::Handle::current());` on Tokio. The server passes `move || sources.open(&track, &on)` to `player::Track::new` and calls `.with_guard(guard)` on the track. Removing it interrupts the network and pending reads, even after a seek.

`Source::open(&self, track: &Track, on: &Playback)` is synchronous, on the track thread. Use `on.wait(future)?` for each network step (30 s per call), then `media::open(&probe, input)` directly. On failure, the source can try another client with the same `on`. Reserve `blocking` for detection during loading (32 slots, waiting included in the 30 s).

## Read the bytes

Every URL, even one extracted from a response or a track, goes through `http::Client`. Use `Response::bytes(limit)` or `json(limit)` to collect at most 16 MiB. For audio, read in blocks with `Response::read`. Keep a limit per segment and per playlist.

- Ordinary HTTP file or radio, use `HttpInput::open(on, client, url, buffer_duration_ms, track_duration_ms)`. A retry restarts from this URL. A live stream without a length retries immediately. A backward seek outside the buffer restarts from the beginning if the length is unknown.
- Successive segments, implement `ByteSource` with `async fn read(&mut self, buf: &mut [u8]) -> Result<usize, TrackError>`. Zero bytes indicates the end of the whole stream. Pass the producer to `HttpInput::from_source(on, producer, buffer_duration_ms)`. See `src/hls.rs`, which `http` and SoundCloud share.
- Repositionable blocks, use `HttpInput::with_seek(on, producer, reopen, size, buffer_duration_ms, track_duration_ms)`. The synchronous callback receives a byte offset and rebuilds the producer. Make the requests in `read`. Keep reusable initialization data in the callback. A seek within the buffer of 64 KiB to 2 MiB does not call this callback.

## Verification

A `tracing` message carries in `target` the full name of the corresponding Java class, otherwise the log discards it.

`crates/sources/check` runs the Rust tests during the image build and the Java capture. The fake site, Lavalink 4.3.0 and the comparison test use the Docker loopback. The results, the request log and the PCM stay in `target/sources/`. Add scenarios in `reference/site_scenarios.py` and `reference/load.py`. Each expected difference has an assertion in `reference/compare.py`. It then runs the `check` of each folder of `reference/`, which also works on its own.
