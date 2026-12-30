# Clinkstone

[![Plumber Score](https://score.getplumber.io/github.com/YouKyi/clinkstone.svg)](https://score.getplumber.io/github.com/YouKyi/clinkstone)

A Lavalink-compatible audio server for Discord bots, written in Rust. It speaks the same REST v4 and WebSocket API as Lavalink 4.3.0. Your bot keeps its Lavalink client. No JVM in the audio path.

Clinkstone is a volcanic rock that rings when you strike it. Independent project, not affiliated with the Lavalink team.

## Why

Same machine, same load, one CPU core and 768 MiB per server, against the official Lavalink 4.3.0 image.

|                          |            Lavalink 4.3.0 |              Clinkstone |
| ------------------------ | ------------------------: | ----------------------: |
| Startup                  |                17 to 18 s |          0.35 to 0.39 s |
| Idle memory              |                   237 MiB |                   2 MiB |
| 25 Opus voices           |        16.9% CPU, 274 MiB |        4.6% CPU, 33 MiB |
| 25 AAC voices            |        73.6% CPU, 303 MiB |       32.1% CPU, 39 MiB |
| 25 voices, three filters | 86.1% CPU, frames missing | 47.9% CPU, none missing |
| 300 Opus voices          | 94.1% CPU, frames missing | 47.0% CPU, none missing |
| Seek                     |                    440 ms |                   40 ms |

Medians on a shared server, simulated Discord, three runs for Lavalink and two for Clinkstone. [Method, raw data and limits](docs/measurements/final.md).

## Status

Version 1.0 is the first release. Behavior is compared with the real Lavalink by an automated bench, but the server has only been tried briefly on the real Discord, with one voice channel. Try it next to your current Lavalink before you switch.

## Quick start

You need Docker, on AMD64 or ARM64.

```sh
export LAVALINK_SERVER_PASSWORD="$(openssl rand -hex 32)"
docker run -d --name clinkstone --read-only --cap-drop ALL --security-opt no-new-privileges \
  --memory 768m --cpus 1 -p 127.0.0.1:2333:2333 -e LAVALINK_SERVER_PASSWORD ghcr.io/youkyi/clinkstone:1
docker exec clinkstone clinkstone check
```

Point your bot at `127.0.0.1:2333`, without TLS, with the same password. An existing Lavalink `application.yml` can be mounted at `/opt/Lavalink/application.yml`. The server refuses to start if it declares a Java plugin it does not know.

The image leaves out the HE-AAC decoder, still covered by patents in the United States until late 2027. Only AAC+ web radios are affected: they play with a duller sound. To include it, build the image yourself, with BuildKit: `docker build --build-arg LVRS_FEATURES=he-aac -t clinkstone .`

`docker exec clinkstone clinkstone check youtube soundcloud` tells you whether these sites answer from your address.

## What is inside

- **Sources**: YouTube, SoundCloud, Bandcamp, Twitch, Vimeo, NicoNico, HTTP, local files and web radios. Each provider's terms, availability and restrictions still apply, and respecting them is up to you.
- **Plugins rewritten in Rust**: YouTube, LavaSrc, LavaSearch, LavaLyrics, SponsorBlock and LavaDSPX. Declare them as usual, no JAR is executed.
- **Your own sources**: sandboxed WebAssembly modules. [How to write one](docs/native-plugins.md). Audiomack and Audius are included as examples.
- **Other Java plugins**: an optional [`java` image](docs/operations.md#java-image) starts a JVM for them only.
- **Safety**: no `unsafe` in the server's own code, private network addresses refused, bounded inputs, unprivileged image without a shell.

## Hear it without Discord

With Docker, Buildx, Git, OpenSSL, `shasum` and `ffplay` (FFmpeg), turn your volume down a little and run this from the root of the repository.

```sh
export LVRS_IMAGE=ghcr.io/youkyi/clinkstone:1
tools/bench listen | ffplay -v error -nodisp -autoexit -f s16le -ar 48000 -ch_layout stereo -i -
```

You should hear a note. `tools/bench listen "/path/to/my song.mp3"` plays the start of your own file, which the container's user must be able to read. The bench starts your image on an isolated Docker network, mounts the file read-only, simulates Discord and decrypts the packets it receives. No account and no published port. It removes its containers at the end. The first run also builds the test client.

## Operate

- [Install without Docker](docs/operations.md#install-on-linux) on Linux, with systemd.
- [Size your server](docs/operations.md#how-many-voice-channels): `docker run --rm --network none --cpus 1 --memory 768m ghcr.io/youkyi/clinkstone:1 bench` measures local playback, without Discord.
- [Monitor](docs/operations.md#detect-a-source-failure) with `healthcheck` for the port, `check` for the installation, Prometheus and JSON logs. [Diagnose a silent voice channel](docs/operations.md#diagnose-a-silent-voice-channel).
- [Resume playback and change servers](examples/shoukaku/README.md) with Shoukaku. The server can [recover after a dropped connection](docs/operations.md#when-a-source-drops) and [crossfade between tracks](docs/additions.md#transitions).
- Keep `soundcloudFilterOutPreviewTracks: true` from the [sample `application.yml`](tools/application.yml) to skip the 30-second previews SoundCloud may return.

## Documentation

[Install and operate](docs/operations.md) · [Shoukaku examples](examples/shoukaku/README.md) · [Design](docs/design.md) · [Behavior inventory](docs/inventory/README.md) · [Bench](crates/bench/README.md) · [Contributing](.github/CONTRIBUTING.md) · [Security](.github/SECURITY.md)

## License

[Apache 2.0](LICENSE). Parts are adapted from Lavalink, its plugins, lavaplayer, lavadsp and OpenMLS: see [NOTICE](NOTICE).
