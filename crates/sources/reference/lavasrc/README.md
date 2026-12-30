# LavaSrc 4.8.3 in Rust

The [per-behavior contract](../../../../docs/inventory/82-lavasrc.md) distinguishes the cases compared with the JAR, Rust playback and the mere reading of the sources. The [server integration](../../README.md#lavasrc-483) is checked separately by [`tools/bench lavasrc`](../../../bench/README.md#lavasrc).

## Reproduce

From the root, with Docker and the JAR under `$LVRS_REFS/plugins/lavasrc-plugin-4.8.3.jar` or in the project reference folder, run `crates/sources/reference/lavasrc/check`. This script builds the common reference image and runs the local tests in parallel. The Java server and the Rust player see the same TLS sites of `site.py`, each in a network with no egress. Account data is fictitious. Sounds are synthetic signals. The `fixture-dlp` program replaces the external binary.

Responses, normalized request logs and temporary certificates are in `target/lavasrc/`. Real keys and identifiers are excluded from the bench. The script removes the containers and the `lvrs-lavasrc-*` image on exit. It publishes no port.

## Status per site

All lines below labelled "JAR" use the local fake sites. The only public requests were run manually, without an account, via
`tools/cargo test --locked --offline -p sources --features lavasrc-tests --lib lavasrc::replay::live -- --ignored --exact --nocapture`.
The `--offline` mode concerns Cargo. This test makes the three application calls listed below.

| Site | Local evidence | Public test and limits |
|---|---|---|
| Spotify | JAR v1, short link, paginated playlists, Partner search, recommendations, PATCH, lyrics, playback through provider and MP3 preview | No account. Provide clientId and clientSecret for v1 or customTokenEndpoint. No retrieval of the web player secret. The spDc cookie alone is not enough natively. The lyrics test uses a token provided by the configured endpoint, without sending it a cookie. The other Partner operations and the mixes remain to be qualified. |
| Apple Music | JAR, song, search, paginated artist, album and playlist, playback through provider. HLS preview tested in Rust | No public test. The mediaAPIToken token comes from the operator and can be renewed by PATCH. No automatic extraction from the site scripts. |
| Tidal | JAR, search with spaces, track, album, playlist, mix, error and playback through provider | No test with a real token. |
| Deezer | JAR, short URL, ISRC, search, playlists, artist radio, HTTP and JSON errors, lyrics and preview. Full track through provider in Rust | **25 results** public for `dzsearch:rain`. No decryption. arl and formats drive no encrypted stream. |
| JioSaavn | JAR, search, artist, album, playlist and station. Playback through provider and preview in Rust | **10 results** public for `jssearch:rain`. No decryption. The station fallback has not been compared. |
| Yandex Music | JAR for loads and playlists. Rust for clear MP3 and fallback through provider after XML without a usable URL | No account. No reconstruction of signed addresses. Lyrics only handle the case where the account API returns a link without a private signature. LRC parsing is tested locally. |
| VK Music | JAR, metadata, PATCH, direct playback with new resolution, lyrics missing as in the JAR | No account. Playlist access keys are not kept in the returned URLs. |
| Qobuz | JAR, search, ISRC, recommendations, playlists and direct playback. The signature is not validated by the fake site | No account. userOauthToken, appId and appSecret are provided by the operator. No search for secrets in the scripts. |
| Flowery TTS | JAR, URI and MP3 playback with the track parameters | **First block obtained** for `ftts://Hello` with en-US-AriaNeural. Other formats not tried online. |
| yt-dlp | JAR, canary program, search, mix, PATCH limits, MP4 playback and first range. Retry tests in Rust | No real binary or video site contacted. Segmented MPEG live streams with YouTube-specific sequence numbers remain to be integrated. The player accepts plain and HLS URLs compatible with the common engine. |
| YouTube and YouTube Music | JAR, text suggestions and lyrics search by ISRC, next then browse | No public test. Content cards and synchronized lyrics are not qualified on the site. |
| LRCLIB | JAR, first result, text and timestamps | No public test. |

## Operating limits

An opening uses `Playback` and the same network checks as the other sources. Providers have 64 slots separate from REST loads. Choices are kept for at most 300 seconds, with at most 128 results of 128 KiB. Sources likely to go on to another provider are ignored, to also prevent indirect loops. Pages are limited to 4 MiB, an audio playlist to 10000 tracks and an estimated 16 MiB. Three pages are fetched ahead if the total is known.

yt-dlp uses at most four simultaneous processes, 20 seconds per execution, 4 MiB of standard output and no error output kept. The path and arguments are fixed at startup. The operator must isolate the external program and its own network access. When the YouTube handler is already registered, its identical source name gives it priority at open time. The default providers need a handler able to answer `ytsearch:`.

Decryption keys are ignored with a warning at startup. To keep the original Deezer or JioSaavn playback, disable the native source and keep the JAR in the JVM host. No test in production, with a real account, against a Discord server or of a deployment has been carried out.

Dependencies specific to this source: [regex](https://docs.rs/crate/regex/1.13.2) for patterns and [md-5](https://docs.rs/crate/md-5/0.11.0) for the Qobuz request format, under MIT or Apache-2.0.
