# Native plugins

A source plugin is a WebAssembly module distributed as a `.wasm` file. The server reads its metadata, opens the address it gives and handles all the audio playback.

Run [`tools/build-sources`](../tools/build-sources), with Rust and its `wasm32-unknown-unknown` target or with Docker only. It writes `audiomack.wasm`, `audius.wasm` and `SHA256SUMS` in `target/sources/`. The modules stay out of the server image. Install only the module you choose.

## Audiomack

[Installation and check](operations.md#install-audiomack).

The module recognizes the addresses `audiomack.com/<artist>/song/<title>`, `/album/` and `/playlist/`, with or without `www.`. It reads a single public document, within the limit of 1 MiB decompressed and 500 tracks. It extracts the title, artist, duration, artwork and ISRC when available. Share links are stripped of their parameters before the request.

On December 28, 2026, the tested search page contained no track and the [search API](https://audiomack.com/data-api/docs) answered 401 without a key. The module therefore declares no prefix and asks for no key. The tested artist pages exceeded 1 MiB.

## Audius

Read the [installation conditions](operations.md#install-audius) before enabling this module. With the [public API](https://docs.audius.co/developers/api/), `ausearch:text` asks for ten titles. The links `https://audius.co/artist/title`, `/artist/album/name` and `/artist/playlist/name` go through `/v1/resolve`. A list stays limited to 500 tracks and each response to 1 MiB.

The module asks for no account or key. It discards titles that are removed, unlisted, reserved or unplayable. At each opening, it rechecks the rights on the title's record, then requests the MP3 directly from `api.audius.co/v1/tracks/{id}/stream`. No mirror. Besides `audius.co` and `api.audius.co`, only `creatornode.audius.co` and `validator.eeba4a6ca56a0d87af802270217c2a51.r2.cloudflarestorage.com` are in the manifest. A redirect to another host fails.

## Writing a source in Rust

With a coding agent, the skill [clinkstone-plugin](../.agents/skills/clinkstone-plugin/SKILL.md) gives the order of work, the traps and the trials.

Copy [Audius](../plugins/audius/src/lib.rs) with its Cargo manifest: its logic receives the HTTP client as an argument, so its tests run without a site. [The example](../plugins/example-source/src/lib.rs) is shorter but belongs to the bench. Give the crate a name and add it to `members` in [plugins/Cargo.toml](../plugins/Cargo.toml), to the list of [`tools/build-sources`](../tools/build-sources) and to the `audit-plugins` step of the [Dockerfile](../Dockerfile), otherwise the dependency check of the image fails. To work in another repository, copy the `plugins/` workspace with the SDK and remove the unused members. The SDK declares the three exports with `plugin_sdk::plugin!()`. The source code stays in safe Rust.

1. In `describe`, replace the names, version, prefixes and domains. Include the catalog domains and the audio ones.
2. In `load`, request the catalog with `plugin_sdk::http`, check the status and the useful fields, then fill in the tracks. A search response contains an array of tracks.
3. In `open`, check the opaque key of the track and return an audio address or a delegated search.

In this repository, Docker is enough: `tools/dev up`, then `tools/dev plugin <crate> [identifier]` builds the module, checks it and loads it in a server you can listen to ([development stack](../dev/README.md)).

By hand, from the repository root, with Rust and the server binary in the search path, build and check the example.

```sh
rustup target add wasm32-unknown-unknown
cargo build --locked --release --manifest-path plugins/Cargo.toml --target wasm32-unknown-unknown -p example-source
module="$PWD/plugins/target/wasm32-unknown-unknown/release/example_source.wasm"
clinkstone plugin check "$module"
LVRS_PLUGIN="$module" tools/bench shoukaku
# After tools/build-sources, add Audiomack and its synthetic HLS mirror.
LVRS_PLUGIN="$module" LVRS_AUDIOMACK="$PWD/target/sources/audiomack.wasm" tools/bench shoukaku
```

The last trial uses the [fake site](../plugins/example-source/site.py), two synthetic signals, the fake Discord and Shoukaku 4.3.0. It checks search, playback of an encoded track, seek, `nextTrack` and the end of both tracks. The name `radio.test` is reserved for the bench's isolated network. The distributed server rejects internal addresses.

For an accessible source, add an identifier to the command, for example `clinkstone plugin check my-source.wasm 'masearch:concert'`. It reads the settings of the module like the server does, from the `application.yml` of the current folder. Without an identifier, it checks the contract, the manifest and the limits at instantiation. With an identifier, it loads, encodes, decodes and opens the first track. The codes are those of `check`: 0 for success, 1 for a source failure or a rejected opening, 2 for an invalid configuration or contract, a missing track or a network problem.

## Installing and distributing

Drop a regular file in `lavalink.pluginsDir` (by default `./plugins`) and restart. Symbolic links are rejected. To distribute the file remotely, compute `sha256sum my-source.wasm` and give the address and the digest in the same entry. Replace both values below before startup.

```yaml
lavalink:
  plugins:
    - url: https://distribution.example/my-source.wasm
      sha256: "<64 hexadecimal digits>"
plugins:
  my-source:
    language: fr
```

Downloading the module is limited to 15 s and 2 MiB. For an internal repository, give its exact name in `lavalink.server.allowedHosts`. This exception for the download does not give the module the right to query the internal network at run time. The server checks the digest before any execution and keeps no download on disk: if the site does not respond at startup, the server stops with an error. Dropping the file in `pluginsDir` avoids this dependency. A duplicate name or source blocks startup. Check in the log the name, version and domains, then in `/v4/info` the `plugins` and `sourceManagers` fields. Give the plugin only the settings it may send to the declared domains. Name a private setting `clientId`, `apiKey`, `token` or `secret`: the server then masks it in its log. To take it from a variable, write `clientId: ${MY_CLIENT_ID}` in the file: a `PLUGINS_…` variable reaches the module with its name in lowercase.

## Source contract 1.x

A wasm32 module, memory exported as `memory`, three exported functions with no parameter or return value. On each call, read the input message, then put down a UTF-8 JSON response. Unknown fields are ignored. Any 1.x change keeps the existing fields. The engine is not part of the contract.

| Export     | Input                                                                     | Response                                                                                                                                                                                    |
| ---------- | ------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `describe` | `{}`                                                                      | `{"name":"example","version":"1.0.0","source":"example","prefixes":["exsearch:"],"domains":["radio.test"]}`                                                                                 |
| `load`     | `{"identifier":"exsearch:Signal"}` or the requested URL                   | An object with `type` among `pass` (next source), `empty` (done), `track` (field `track`), `search` (field `tracks`) or `playlist` (`name`, `tracks`, optional `selectedTrack`, default −1) |
| `open`     | The track itself, including when a track encoded by the client comes back | `{"type":"url","url":"https://radio.test/la.wav","headers":{"X-Demo":"example"},"format":"wav"}` or `{"type":"mirror","identifier":"ytsearch:Signal La"}`                                   |

A track contains `identifier`, `title`, `author` (texts) and `length` (milliseconds, positive or zero). The fields `isStream` (false by default), `uri`, `artworkUrl`, `isrc` and `data` are optional. `data` is a free string **visible and modifiable by the client**. Keep a catalog key and recheck its value at opening. Never put a secret in it. The headers and the format are optional. For the mirror, use `ytsearch:`, `ytmsearch:` or `scsearch:`.

For a direct audio URL, `format` accepts `wav`, `mp3`, `mp4`, `flac`, `ogg`, `matroska/webm`, `adts`, `mpegts-adts` or `hls`. For example, `{"type":"url","url":"https://radio.test/master","format":"hls"}` uses the server's HLS player (MPEG-TS with AAC/ADTS in the clear) and its retries on dropped connections. Also declare the domains of the variants, segments and redirect targets. Private headers do not follow a change of origin.

The HLS player for modules resolves variants relative to the final address of the list. A variant `/hls/a.m3u8` starts from the site root. Playback is sequential, with no seeking in the track. Fragmented MP4 (fMP4) is not supported. A list that declares encryption is rejected before the segments are read, with the error `Encrypted HLS playlists are not supported.` (`denied`).

With `{"type":"mirror"}`, the server shares LavaSrc's searches and cache. It follows `plugins.lavasrc.providers` even if LavaSrc is not loaded. Without an explicit list, a module tries in order `ytsearch:"%ISRC%"`, `ytsearch:%QUERY%` then `scsearch:%QUERY%`. A search without ISRC skips the first attempt. Missing sources are ignored.

For the ISRC as for the text (title and author), the server keeps the first result whose duration differs by at most 15 s or 5%, whichever tolerance is larger. An unknown duration waives the check. If no result fits for the ISRC, the search moves to the next provider, by default the text search. If nothing fits or if the mirror itself asks for a mirror, the opening fails with `No mirror found for track` and `missing`. A similar title can designate another version. The explicit form with `identifier` keeps its single search and its first result.

`load` and `open` can return `{"type":"error","reason":"missing"}`. The reasons are `missing`, `denied`, `limited`, `unavailable`, `changed` and `network`. With `"reportSize":true` in an HTTP request, a response that is too large gives 413 and an empty body to the module (−1 by default). The module can then return `too_large`, shown as `Plugin HTTP response exceeds 1 MiB.` and counted in `changed`.

The imports below belong to **`lavalink:plugin/1`**. 32-bit integers unless stated otherwise. A pointer is a byte offset in the module's memory.

| Import                            | Effect                                                                                                                                                                 |
| --------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `take(ptr, capacity) → length`    | Zero capacity to learn the size. Otherwise copies the whole message to that address and consumes it.                                                                   |
| `give(ptr, length) → 0`           | Copies the message to the host. Only one deposit at a time. A deposit still present on return is the final response.                                                   |
| `http() → status`                 | Consumes a deposit `{"url":"…","method":"GET","headers":{}}`. POST accepts a text `body`. Read the raw body with `take`. Returns −1 on transport failure or after 5 s. |
| `config() → 0`                    | Provides through `take` only the JSON section `plugins.<name>`.                                                                                                        |
| `cache() → 0`                     | Consumes `{"key":"key","value":"text"}` to write, `{"key":"key"}` to read. `take` receives the JSON text or `null`.                                                    |
| `log()`                           | Consumes a deposit of raw UTF-8 text (1 to 256 bytes). The log prefixes the line with the plugin name and escapes control characters. Never put a secret in it.        |
| `clock() → i64`, `random() → i64` | Unix time in milliseconds and 64 random bits.                                                                                                                          |

An invalid pointer, insufficient capacity or a forbidden operation interrupts the call. `describe` comes before access to the network, log, cache and configuration. Names start with a lowercase ASCII letter, followed by lowercase letters, digits, hyphens or underscores. The names of built-in sources and plugins stay reserved even after they are disabled.

Declare at least one prefix ending in `:` or a lowercase DNS domain without port. Only matching requests trigger `load`. An exact name covers only that host. The leading wildcard `*.radio.test` covers `a.radio.test` and `a.b.radio.test`, without including `radio.test`. At least two labels are required after the wildcard. The server rejects `*` and `*.com`.

## Granted access

- **Outbound HTTP**, through our protected client, to only the domains its manifest declares. The log lists them at startup. The internal network stays rejected. Each redirect goes through these checks again, including for audio. On a change of origin, only `Accept`, `Accept-Language`, `User-Agent` and the player's `Range` follow the redirect.
- **Configuration** limited to `plugins.<name>` in `application.yml`.
- **Log, time, randomness and cache**. The only supported WASI functions are `clock_time_get` (real or monotonic clock) and `random_get` (4 KiB per call). Any other WASI function interrupts execution if the module calls it.

It has no file, environment variable, socket, process or server password. Memory, call duration, response size and number of simultaneous calls are bounded. A plugin that overruns or crashes loses the current call. After several failures, it is set aside and the log says so. The server carries on.

## Engine

After comparing several engines, the choice fell on [wasmi 2.0.6](https://github.com/wasmi-labs/wasmi/releases/tag/v2.0.6), under the MIT or Apache-2.0 license. Its maintenance relies mostly on one maintainer. The [two published audits](https://github.com/wasmi-labs/wasmi/tree/v2.0.6#security-audits) concern old versions, 0.31.0 then 0.36.0 to 0.38.0. They do not cover the 2.0 branch.

- **A fresh instance per call**, then thrown away. Nothing in memory between two calls, and an error does not taint the next call.
- **No dedicated thread.** Full validation before the lazy translation of functions. Fuel yields to Tokio. During an HTTP request, the call stays suspended.
- **Called only for what concerns it**: one of its search prefixes or one of its domains.
- **No persistence of translated code.** A single instance attempts recovery after five consecutive faults and one minute of rest. Only compute overruns, crashes and invalid messages count. If the total timeout expires in the queue or during an HTTP request, the server returns `network` without penalizing the plugin.

| Limits                          | Values                                                                                                                                                                                                                                                                  |
| ------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Modules, imports, manifest      | 32 modules of 2 MiB at most, 64 imports per module, 16 KiB per manifest                                                                                                                                                                                                 |
| Name, prefixes, domains         | 64 bytes per name, 16 prefixes, 32 domains                                                                                                                                                                                                                              |
| Memory, table, stack, recursion | 16 MiB, 4,096 elements, 512 KiB, 256 calls                                                                                                                                                                                                                              |
| Calls                           | 15 s, waiting included. 4 calls per plugin, 8 active in total and 64 waiting at most                                                                                                                                                                                    |
| Compute                         | 200 million units, of which at most 1 million for instantiation. Then slices of 100,000, up to 1 million for an indivisible instruction                                                                                                                                 |
| Exchanges, configuration        | 1 MiB per message, 8 MiB copied per call, 128 transfer or service operations, configuration of 64 KiB                                                                                                                                                                   |
| HTTP                            | 12 requests per call, 5 s and 5 redirects per request, 64 KiB for the request, 1 MiB of decompressed response, 16 headers with value ≤ 4 KiB, among `Accept`, `Accept-Language`, `Authorization`, `Content-Type`, `Cookie`, `Origin`, `Referer`, `User-Agent` and `X-…` |
| Tracks                          | 500 per list, 1 KiB per title or author, 16 KiB per identifier or URL, 64 bytes per ISRC, 4 KiB for `data`                                                                                                                                                              |
| Log, cache                      | 8 lines of 256 bytes per call, 32 entries per plugin with 128-byte keys and 4 KiB values, the oldest replaced                                                                                                                                                           |

## Which path for which plugin

| The plugin                                                            | Path                                                                                                  | Java                     |
| --------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------- | ------------------------ |
| YouTube, LavaSrc, then LavaSearch, LavaLyrics, SponsorBlock, LavaDSPX | rewritten in the server, same configuration                                                           | no                       |
| New, or rewritten by the community                                    | native `.wasm` plugin                                                                                 | no                       |
| Existing JAR that nobody has rewritten                                | optional Java, launched by the server in the `-java` image or separately ([bridge](plugin-bridge.md)) | yes, for its tracks only |
