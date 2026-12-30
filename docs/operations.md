# Operating the server

## Build

From the root, on AMD64 or ARM64, run Docker Buildx (tested with 0.37.2) for the desired platform. The targets are `linux/amd64`, `linux/arm64` and `linux/arm/v7`. The Rust and C compilers run on the build host. The static musl binary keeps stack unwinding on panic. On ARMv7, libopus works without requiring NEON.

```sh
docker buildx build --resource memory=4g --resource cpu-quota=200000 \
  --platform linux/arm64 --no-cache-filter audit \
  --build-arg SOURCE_DATE_EPOCH="$(git log -1 --format=%ct)" \
  --load -t clinkstone:dev .
```

`SOURCE_DATE_EPOCH` sets `buildTime` in seconds converted to milliseconds, with 0 by default in the image. To compare two binaries, keep the same sources, date, architecture and tools. `--no-cache-filter audit` refreshes the RustSec check even if the code does not change. `tools/deny` reruns this check alone, with licenses, origins and duplicates. Duplicates are reported. The image ships the notices in `/opt/Lavalink/NOTICE` and `licenses/`, and the Rust dependency graph in the `.dep-v0` section of the binary.

### Published image and HE-AAC

A `v1.2.3` tag pushed to GitHub, equal to the version in `Cargo.toml`, runs all the checks, scans the image of each architecture for vulnerabilities and secrets, then publishes AMD64 and ARM64 on `ghcr.io` as `1.2.3`, `1` and `latest`, and creates the release page with the Linux archives and the list of commits (`.github/workflows/publish.yml`). The commit must be on `main`. A `v1.2.3-rc.1` tag on `dev` does the same for a release candidate, published only as `1.2.3-rc.1` and marked as a pre-release: `1` and `latest` do not move. A vulnerability or secret found stops the upload. The repository's `release` environment holds it for the maintainer's approval. `tools/publish prepare NAME VERSION` does the same thing without sending anything. This image is built without the HE-AAC decoder, still covered by patents in the United States until the end of 2027. AAC+ radios still play on it, with a duller sound and sometimes in mono. The rest is identical, ordinary AAC included.

The image you build yourself is the same. To decode HE-AAC in full, add `--build-arg LVRS_FEATURES=he-aac`. The `-java` image is not published.

Each published image has an attestation: the signed proof that it comes from this repository, this commit and this workflow. To verify it:

```sh
gh attestation verify oci://ghcr.io/youkyi/clinkstone:VERSION --repo YouKyi/clinkstone
```

## Install on Linux

Without Docker on the playback machine, take the archive for AMD64 or ARM64 from the
[release page](https://github.com/YouKyi/clinkstone/releases), starting with the version after 1.0.0.
`gh attestation verify FILE --repo YouKyi/clinkstone` proves its origin.

You can also build it yourself. From the
root of the repository, on the build machine, choose `linux/amd64`,
`linux/arm64` or `linux/arm/v7`. For several platforms, use separate
output directories.

```sh
docker buildx build --resource memory=4g --resource cpu-quota=200000 \
  --platform linux/amd64 --target archive --no-cache-filter audit \
  --output type=local,dest=dist .
```

Transfer the `.tar.gz` file and its `.sha256` checksum through a trusted channel.
Verify the checksum before extraction. For a first installation on a host
with systemd, run these commands as root from the directory
containing both files. Replace `amd64` with `arm64` or `armv7` as needed.

```sh
set -eu
file=clinkstone-linux-amd64.tar.gz
sha256sum --check "$file.sha256"
install -d -m 755 /opt/Lavalink
tar -xzf "$file" -C /opt/Lavalink
install -m 644 /opt/Lavalink/clinkstone.service /etc/systemd/system/
install -d -m 700 /etc/lavalink
umask 077
test ! -e /etc/lavalink/server.env
secret=$(openssl rand -hex 32)
printf 'LAVALINK_SERVER_PASSWORD=%s\n' "$secret" > /etc/lavalink/server.env
unset secret
systemctl daemon-reload
systemctl enable --now clinkstone.service
systemctl status --no-pager clinkstone.service
```

Give the same secret to the bot through its secrets manager. The [unit](../tools/clinkstone.service)
listens on `127.0.0.1:2333`, under a dynamic user, with a read-only
root, one CPU and 768 MiB. The configuration files and
the modules must be readable by this user. Keep the secrets in
`server.env`, the logs on the console. Read them with
`journalctl -u clinkstone.service -n 50 --no-pager`.
Since the unit hides `/home`, place local files in another directory,
for example `/srv/music`, and set `lavalink.server.localRoot` to this directory.

For an update, extract into another directory, keep the YAML, the
modules and the secrets file. Keep the previous binary for
rollback. Replace the executable and the license notices when the last
voice channel has finished, then restart the service. For continuity, use
[two instances](../examples/shoukaku/README.md#upgrade) with
distinct ports during the switchover. The Windows and macOS binaries are
not built or tested yet.

## How many voice channels

On an idle machine, run the test under the same limits as the
service. It requires no password, no configuration file, and no
external access.

```sh
docker run --rm --network none --cpus 1 --memory 768m ghcr.io/youkyi/clinkstone:1 bench
/opt/Lavalink/clinkstone bench --json
```

Choose the command matching your installation. The binary run
directly measures the resources of its own control group. It
does not inherit the caps of the systemd unit run separately.

In less than a minute, the test opens real players, encrypts the sound
(DAVE and transport) and sends it every 20 ms over UDP on the loopback.
It increases the number of voice channels in steps, lets the initial
filling pass, then confirms the last step with no missed frame. RSS memory is
that of the process and 100% CPU corresponds to one core. Interrupt with
Ctrl-C if necessary.

In JSON, `opus`, `aac` and `aacFilters` give `rooms`, `cpuPercent`,
`rssBytes` and `lowerBound`. With `lowerBound: true`, the ramp stopped
before observing any loss. "Undetermined" (`null`) signals an excessive
external load, a lack of resources or a step not confirmed
within the allotted time. Try again when the machine is quiet. The filtered case combines equalizer,
rotation and low-pass.

This result estimates the audio cost. It excludes voice connections,
downloading, track changes, the bot and Discord's network
(`discordNetworkTested: false`). Keep some headroom and check with the
[full bench](../crates/bench/README.md#measurement).

## Start or replace Lavalink

The [quick start](../README.md) only requires `LAVALINK_SERVER_PASSWORD`. An empty or missing value with no password in the YAML blocks startup. The password from the official example is accepted with a warning. Change it before any exposure.

In Compose, keep the service name, the private network, the secret, the bot's port and the YAML. Keep a copy of the old service and of its image by digest. Replace its `build` or `image` and the bash probe. Example for a local file mounted read-only, with no port published on the host.

```yaml
services:
  lavalink:
    image: ghcr.io/youkyi/clinkstone:1
    environment:
      LAVALINK_SERVER_PASSWORD: ${LAVALINK_PASSWORD:?}
    volumes:
      - ./application.yml:/opt/Lavalink/application.yml:ro
    healthcheck:
      test: ["CMD", "clinkstone", "healthcheck"]
      timeout: 5s
    read_only: true
    cap_drop: [ALL]
    security_opt: [no-new-privileges:true]
    cpus: 1
    mem_limit: 768m
```

The process uses UID and GID 322 in `/opt/Lavalink`. The YAML provided in the image sets the port to 2333. If you replace it, set `server.port` or `SERVER_PORT`, otherwise Lavalink's value with no setting is 8080. Put the address and port in the YAML or in the environment shared by the probe and the server. `healthcheck` reloads the configuration, including Spring Cloud Config if enabled, and returns 0 if the TCP connection succeeds, 1 otherwise. It tests neither authentication nor playback. `_JAVA_OPTIONS` is ignored.

With Compose 5.5.0, `read_only: true` requires a file-based configuration. If the YAML is written in `configs.content` in your Compose, copy its content as is into the file mounted above.

Run `docker compose up -d --no-deps lavalink`, then `docker compose exec -T lavalink clinkstone healthcheck`. Then validate the bot and playback. If you replace the provided YAML, keep `lavalink.server.soundcloudFilterOutPreviewTracks: true` to filter out the 30-second previews that SoundCloud may return.

The server recognizes the declarations and manifests of YouTube, LavaSrc,
[LavaSearch, LavaLyrics, SponsorBlock and LavaDSPX](inventory/81-known-plugins.md).
In the ordinary image, it rejects an unknown Java plugin when no host is configured. [WebAssembly
sources](native-plugins.md) are loaded separately. To update
the YouTube data without rebuilding, mount a read-only directory and
set `plugins.youtube.directory`.

To roll back, restore the previous service, including its probe and Java options, then repeat the `up` command. Recreating the container cuts the in-memory sessions. The bot must recreate its players.

## Java image

For a trusted JAR without a Rust version, build the `java` target on AMD64. The ARM64 Java variant has not been tried. Keep the server password in `LAVALINK_SERVER_PASSWORD`. Place the JARs in `plugins/`, readable by UID 322. After each addition or removal, recreate the container.

```sh
docker buildx build --target java --resource memory=4g --resource cpu-quota=200000 \
  --build-arg SOURCE_DATE_EPOCH="$(git log -1 --format=%ct)" --load -t clinkstone:dev-java .
docker run -d --name clinkstone --read-only --cap-drop ALL --security-opt no-new-privileges \
  --tmpfs /tmp:rw,exec,nosuid,nodev,size=128m,mode=1777 --memory 768m --cpus 1 \
  -v "$PWD/plugins:/opt/Lavalink/plugins:ro" -e LAVALINK_SERVER_PASSWORD \
  -p 127.0.0.1:2333:2333 clinkstone:dev-java
```

The temporary mount receives the host configuration, its downloaded JARs and the libraries extracted by lavaplayer. Mount it in memory, with execution allowed. The root stays read-only. The server removes `/tmp/lvrs-plugin-host` at startup and recreates it in mode 0700 if necessary. It empties the `tmp` subdirectory before each Java launch. Do not share this mount between instances.

By default, a JAR whose manifests are all known stays native. A single unknown manifest is enough to start Java. **All classes of the corresponding JAR may then run.** The log names each JAR and the heap cap, adjustable with `lavalink.server.pluginHost.heapMiB` (192 MiB by default, from 96 to 4,096). Actual memory also includes the metaspace (256 MiB cap), stacks, libraries, cache and the Rust server. Size the container for the whole.

### Maven dependencies and configuration

A `lavalink.plugins[].dependency` declaration takes the form `group:name:version`. At equal version, the JAR installed in `plugins/` takes precedence. For the dependencies needed by Java, the server uses the declaration's `repository` field, otherwise `lavalink.defaultPluginSnapshotRepository` if `snapshot: true`, otherwise `lavalink.defaultPluginRepository`. It replaces the dots in the group with slashes and requests `group/name/version/name-version.jar`.

- The protected client limits each download to 120 s and 64 MiB decompressed. For an internal repository, add its exact name to `lavalink.server.allowedHosts`, empty by default. This exception also applies to the other uses of this list. Use HTTPS and a trusted repository. Credentials in the URL, query parameters and fragments are rejected.
- The server logs the SHA-256 received. It does not have a trusted digest to compare against for Maven. A failure stops startup, whereas Lavalink 4.3.0 continues without the plugin. Provide enough room for all JARs in the temporary mount and expect a new download when the server restarts. A JAR placed locally avoids this dependency.
- The host receives the `plugins.*` sections except those of the loaded WebAssembly modules and of the known plugins reserved for Rust. A JAR can therefore choose a prefix different from its name. A text value equal to the client password blocks startup. No password of the Rust server is provided by the launcher. All the JARs entrusted to Java see the same settings.

### Startup and recovery

The host password is random and changes at each launch. It listens on a free port of `127.0.0.1`. No second address to publish. Check `/v4/info` at startup. If Java does not respond before `pluginHost.startupTimeoutMs`, startup fails. A later loss of the bridge stops the JVM and triggers restarts spaced by 1, 2, 4, 8, 16 then 30 seconds at most. One minute of stable operation resets this delay to one second. Native tracks continue. A track already in Java ends in error if the host disappears.

- `lavalink.server.pluginHost.enabled: false` forbids launching and connecting to a separate host. An unknown JAR then blocks startup.
- `lavalink.server.pluginHost.url` gives priority to the separate host. Its JARs must be mounted in that service.
- `lavalink.server.pluginHost.logs: true` forwards the JVM output directly and restores its ordinary log level. **These raw lines from the JARs escape Rust's masking and may contain their secrets.** Reserve this mode for diagnosis and disable it afterwards. By default, launcher errors stay visible and Java output is cut off.
- `lavalink.server.pluginHost.fallback: true` also entrusts Java with the known JARs, dropped in or declared, while keeping them in Rust. As soon as there is such a JAR, Java runs permanently, even without playback. Also enable this mode if an unknown JAR depends on the classes of a known plugin. The host's built-in sources stay disabled.
- The fallback is off by default. On a common source, a native load, open or playback error triggers an attempt on the Java side. When the native retry reaches `trackStuckThresholdMs`, the player cancels its wait. If the thread does not free itself, the second threshold produces the normal stuck signal. Java resumes at the last position rendered without a second start. A live stream depends on its source's ability to resume. A fallback failure remains an error.
- The corresponding variables are `LAVALINK_SERVER_PLUGINHOST_ENABLED`, `LAVALINK_SERVER_PLUGINHOST_HEAPMIB`, `LAVALINK_SERVER_PLUGINHOST_LOGS` and `LAVALINK_SERVER_PLUGINHOST_FALLBACK`.

**Limited isolation.** Java and Rust share UID, network and memory limit. Landlock must be available. The launcher accepts partial confinement with a warning, notably on 6.1 and 6.8 kernels. [Landlock has existed since Linux 5.13 and its ABI 5 since Linux 6.10](https://man7.org/linux/man-pages/man7/landlock.7.html). If the kernel or its settings provide no protection, use `pluginHost.url`. The server protects its memory, clears the environment inherited by the child and limits its files. A JAR can still read the settings of the other JARs, send signals to the server, exhaust the container's memory and reach the services accessible from its network. Its requests escape Rust's protected HTTP client. To separate privileges and resources, use the separate host and filter its outbound network traffic.

Java 17 (Eclipse Temurin, GPLv2 with Classpath exception) is run as a separate program, with no linking to the Rust binary. This image also contains Lavalink 4.3.0 unchanged and the bridge. See `/opt/jre/legal`, `/opt/Lavalink/NOTICE` and `/opt/Lavalink/licenses`. Distribute this variant only after first validating the license and source-provision obligations.

## Separate Java plugin host

Reserve this service for the JARs that Rust lacks. In the ordinary image without `pluginHost.url`, the server creates no bridge client, no connection to Java and no thread for plugins. The ordinary image stays self-contained.

Build the bridge from the root of the repository then place the published JARs next to `clinkstone-bridge.jar` in `host/plugins`. The files must be readable by the container user. The bridge is compiled with JDK 17 and only the libraries of the pinned Lavalink image. When Rust finds an unknown declaration or JAR, it logs its name. No file moves automatically into the Java container.

```sh
mkdir -p host/plugins
docker buildx build --output type=local,dest=host/plugins plugin-bridge
```

Add these settings to Compose. Keep the Rust server's usual network for the bot and voice. The host's private network publishes no port. Choose two different secrets, provided through the Compose environment.

```yaml
services:
  lavalink:
    environment:
      LAVALINK_SERVER_PASSWORD: ${LAVALINK_PASSWORD:?}
      LAVALINK_SERVER_PLUGINHOST_URL: http://lavalink-plugins:2333
      LAVALINK_SERVER_PLUGINHOST_PASSWORD: ${PLUGIN_HOST_PASSWORD:?}
    networks: [default, plugins]
    depends_on: [lavalink-plugins]
  lavalink-plugins:
    image: ghcr.io/lavalink-devs/lavalink:4.3.0@sha256:8fa81eeb4d7599536a4dfc2a4f1faab1b963280f63ae8c96805bc48672a85a8d
    cpus: 1
    mem_limit: 768m
    restart: unless-stopped
    environment:
      LAVALINK_SERVER_PASSWORD: ${PLUGIN_HOST_PASSWORD:?}
      JAVA_TOOL_OPTIONS: -Xmx384m
    volumes:
      - ./host/application.yml:/opt/Lavalink/application.yml:ro
      - ./host/plugins:/opt/Lavalink/plugins:ro
    networks: [plugins]
networks:
  plugins:
    internal: true
```

Create `host/application.yml` and add the `plugins` section specific to each JAR. Enable only the sources that the host must read. A Java filter on an HTTP track, for example, requires `http` to be enabled on both sides.

```yaml
server:
  address: 0.0.0.0
  port: 2333
lavalink:
  server:
    playerUpdateInterval: 1
    sources:
      youtube: false
      bandcamp: false
      soundcloud: false
      twitch: false
      vimeo: false
      nico: false
      local: false
      http: false
logging:
  request:
    enabled: false
```

This isolated network suits a plugin without Internet access. For an online source, give the JVM outbound access filtered to the required services only. Forbid internal networks and metadata addresses. The JARs read URLs themselves and do not go through Rust's HTTP protections. The bridge uses plaintext HTTP and WebSocket over a trusted private network. Also isolate files and environment variables.

Run `docker compose up -d lavalink-plugins lavalink`. The server waits for the bridge for `lavalink.server.pluginHost.startupTimeoutMs` (120,000 ms by default). Check the names in `/v4/info` then try the JAR's search prefix. Once started, Rust retries the connection after five seconds. During a failure, the host's routes respond 503 and native tracks continue. An interrupted track must be restarted by the bot.

Leave `lavalink.server.pluginHost.allPlayers` at `false` unless a listener must see every track. With `true`, all compatible tracks go through Java. Rust keeps the sources that Java ignores and indicates in the log the filters it has to drop. Adjusting a filter in Java does not reopen the track. The end of a track closes the audio channel. The Java player and settings such as SponsorBlock categories stay in place until the player or session is deleted. A seek decided by the JAR becomes visible at the host's next `playerUpdate`. The displayed volume and pause remain those requested by the client. Playback commands have a 5 s timeout and a response limit of 2 MiB. Loads and JAR routes accept 16 MiB in 60 s. A loss of the bridge interrupts the requests in progress.

With the test JAR, the JVM used about 199 MiB of RSS at idle after warm-up and 209 MiB at 25 Opus tracks, for 45% of one core at that load. The sites, filters and JARs actually used influence this cost.

## LavaSrc 4.8.3

Declare the plugin as below or mount its JAR in `lavalink.pluginsDir` (by default `/opt/Lavalink/plugins`). The server reads only the JAR's manifest. The declared version takes precedence over that of the file and appears in `/v4/info`. The `plugins.lavasrc` section alone enables nothing.

Example for Spotify and Deezer in `application.yml`.

```yaml
server.port: 2333
lavalink:
  server:
    soundcloudFilterOutPreviewTracks: true
  plugins:
    - dependency: "com.github.topi314.lavasrc:lavasrc-plugin:4.8.3"
plugins:
  lavasrc:
    sources: { spotify: true, deezer: true }
    spotify:
      clientId: "${SPOTIFY_CLIENT_ID}"
      clientSecret: "${SPOTIFY_CLIENT_SECRET}"
    providers: ['ytsearch:"%ISRC%"', "ytsearch:%QUERY%", "scsearch:%QUERY%"]
```

Pass the variables to the container, password included. Direct variables such as `PLUGINS_LAVASRC_SPOTIFY_CLIENTSECRET` and `PLUGINS_LAVASRC_SOURCES_DEEZER` are also accepted. Check `plugins` and `sourceManagers` in `GET /v4/info`, then try `spsearch:` and `dzsearch:` via `/v4/loadtracks`.

- **Spotify** uses an application with `clientId` and `clientSecret` for v1, or a `customTokenEndpoint` provided by the operator. The `spDc` cookie alone is not enough. **Apple Music** expects a `mediaAPIToken` provided and renewed by the operator. **Tidal** requires a `token`.
- **Deezer and JioSaavn** allow public searches without an account. Decryption keys are ignored with a warning. Full tracks go through `providers`. The available previews can be played directly with `dzprev:` or `spprev:`.
- **Yandex Music** requires `accessToken`, **VK Music** requires `userToken`. **Qobuz** uses `userOauthToken`, `appId` and `appSecret`. A subscription may be necessary to play a full track. **Flowery TTS** requires a default voice (`flowerytts.voice`).

Playback through a provider sends the ISRC or the title and artist to the chosen service. It depends on the allowed searches, on the availability of the sound and on the quality of the first result. The version or duration may differ. Without an explicit list, LavaSrc tries YouTube by ISRC then by title and artist. Keep at least one source able to answer the chosen prefixes. The client keeps the original track, its metadata and `userData`. A failure of all providers gives `No mirror found for track`.

The `PATCH /v4/lavasrc/config` requires Lavalink's `Authorization` header. Send a partial JSON object over a trusted network, for example to renew the Spotify pair. Success returns 200 with no body. The server omits the body from the logs. The changes stay in memory, without interrupting playback or clearing caches. Also modify the startup secrets to keep the change after a restart.

Leave `plugins.lavasrc.sources.ytdlp` disabled. The `scratch` image contains neither a shell nor a `yt-dlp` program. Landlock forbids launching it even if the file is mounted. The server warns at startup if the source is enabled. The PATCH changes neither the program's path nor its arguments. The LavaSearch and LavaLyrics routes belong to separate plugins.

## Install Audiomack

Build the [module](native-plugins.md#audiomack) with `tools/build-sources`. Verify the digest on the destination machine. For a module received separately, use the checksum provided by the trusted distributor. From the server root, with the default plugin directory, run the following commands.

```sh
(cd target/sources && sha256sum --check SHA256SUMS)
clinkstone plugin check target/sources/audiomack.wasm
install -Dm644 target/sources/audiomack.wasm plugins/audiomack.wasm
```

Restart the server. Check that `audiomack` appears in `/v4/info`. Give `loadtracks` a public URL of a track, album or playlist. Search and artist pages are not supported. For playback, enable at least one search provider. By default, the module tries the ISRC then the title and artist on YouTube, and finally the text on SoundCloud. If you have already defined `plugins.lavasrc.providers`, the module uses that list.

To check an installed module, choose an authorized public track longer than ten seconds. Replace the example URL and keep the source name before the equals sign. The command loads the track, opens the mirror and decodes ten seconds. For a playlist or a search declared by another module, it takes the first track.

```sh
clinkstone check 'audiomack=https://audiomack.com/artist/song/title'
```

The command does not log the URL. Do not use any private link in the arguments. For monitoring, define for example `LVRS_CHECK_SITES` with this same `audiomack=…` value. No automatic run is enabled by the installation.

## Install Audius

By installing this optional module, you accept in your own name the [API terms of July 2, 2025](https://audius.co/legal/api-terms). Share this link and the [privacy policy](https://audius.co/legal/privacy-policy) with your users. These terms provide for individual arbitration in California. Do not record the sound. Keep only the data needed during the session, including on the bot side. Any automated monitoring of the service is prohibited. Never put Audius in `LVRS_CHECK_SITES`. Monitoring ignores this source.

After [building](native-plugins.md#audius), verify and install only the chosen file, then restart the server.

```sh
(cd target/sources && sha256sum --check SHA256SUMS)
clinkstone plugin check target/sources/audius.wasm
install -Dm644 target/sources/audius.wasm plugins/audius.wasm
```

Check that `audius` is present in `/v4/info`. Use `ausearch:text` or the public URL of a track, album or playlist. For a one-off manual check, `clinkstone check 'audius=https://audius.co/artist/title'` decodes ten seconds. The module keeps no result in the shared cache. When it is loaded, the request log omits URL parameters and request bodies of all clients, which may contain an encoded track.

## Access and diagnostics

- `lavalink.server.allowedHosts` is empty by default. Add only internal hosts you control. Private, local and reserved addresses are otherwise rejected, including after DNS resolution and redirect.
- The `local` source is disabled by default. To enable it, mount the media read-only and set `lavalink.server.localRoot` to this directory. The compatibility value `/` would give access to any readable file. Mount the plugins in `/opt/Lavalink/plugins` or set `lavalink.pluginsDir`.
- The legacy `youtubeConfig` credentials are rejected to avoid sending them to a third party. An unsupported Spring security option blocks startup to avoid a false sense of protection. Terminate TLS on a trusted front end.
- Landlock applies after the configuration is read, before the server threads. It limits files to the needs of media, plugins, DNS, `SSL_CERT_FILE`, metrics and logs. In the ordinary image, only the server executable can relaunch itself. On a kernel without Landlock or with partial support, a warning appears at startup. Keep the file system read-only, with no capabilities and no privilege escalation.
- Use `docker compose logs --tail=100 lavalink`. Times and rotations are in UTC, even with `TZ=Europe/Paris`. To keep the files, set `logging.file.path` and mount only that directory writable for 322. Place the archives in the same directory. If the file is unavailable, the console stays active.
- Enable `metrics.prometheus.enabled`. By default, `/metrics` and `/v4/stats` require the `Authorization` header. If you explicitly set `metrics.prometheus.endpoint`, this path becomes accessible without a password, as with Lavalink. Reserve it for monitoring on the private network and never reuse the path of an API route.
- As long as a connection has not given the password, each response waits 100 ms, open metrics included. Beyond 1024 connections, the oldest connection without a password gives up its place. Only one body larger than 64 KiB is processed at a time. The others wait ten seconds at most, then receive 408.

## Diagnose a silent voice channel

Request `GET /v4/sessions/{s}/players/{g}?diagnostic=true` with the usual authorization. Only this GET adds the object below. The rest of the response contains the usual voice credentials. Extract only `.diagnostic` before any sharing.

```json
{ "voice": { "stage": "ready", "ageMs": 1540 }, "audio": "ready", "sent": { "packets": 62, "lastMs": 14 } }
```

- `voice.stage` indicates the last step reached. `none` precedes the connection, `gateway` indicates that the voice WebSocket link succeeded, `udp` that UDP discovery succeeded, `dave` that the transport is waiting for a key, which is normal when the bot is alone in the voice channel, and `ready` that the transport can send. `ageMs` measures the time since this step, or is `null` before the first step. Also check `state.connected` to know whether the gateway is still connected.
- `audio` is `idle` without a track, `opening` during opening, `buffering` if the reserve is empty after opening, `ready` with sound in reserve and `paused` when paused.
- `sent.packets` counts the RTP datagrams handed to the system since the voice connection, silences included. `lastMs` is the age of the last send, or `null` before the first one. An accepted send proves neither reception by Discord nor audibility.

After the bot's connection drops, send `Session-Id` and the same `User-Id` if resuming was enabled. If the WebSocket still appears active, the server sends it a ping. A matching pong keeps the old link. Otherwise, after two seconds at most, the new one resumes the still-valid session. The sound continues during the wait. Only the first simultaneous return can resume. After `ready`, the held events are sent in order, then the current positions. An event already accepted by the network stack before the drop remains without acknowledgment.

## Bitrate, logs and proxies

`lavalink.server.opusBitrate` sets the Opus target in bit/s, from 16,000 to 256,000 inclusive. Without this key, the encoder keeps its automatic choice. The bitrate varies with the signal and the setting only affects re-encoded audio. Direct Opus packets stay intact.

Keep the automatic choice. On 25 AAC players, 64 kbit/s reduces packet size with no established CPU saving. Try this value if bandwidth limits you, after listening on your own content.

To get one JSON object per line, set `logging.structured.format.console` and `logging.structured.format.file` separately to `ecs` or `logstash`. An unknown value prevents startup. A destination without a format keeps plain text. The file format always requires a configured file. Masking happens before formatting and rotation still counts the bytes written. The fields follow [Spring Boot 4](https://docs.spring.io/spring-boot/4.0/reference/features/logging.html#features.logging.structured).

If you reuse the log collection filters of the Java bot, make `service.version` (JAR version in ECS) and `tags` (Java logging markers) optional. The Rust server omits them.

To use your own HTTP proxy, add one block per source under `lavalink.server.httpConfig.sources`. Example for SoundCloud with optional authentication.

```yaml
lavalink:
  server:
    httpConfig:
      sources:
        soundcloud:
          proxyHost: ${SC_PROXY_HOST}
          proxyPort: 3128
          proxyUser: ${SC_PROXY_USER:}
          proxyPassword: ${SC_PROXY_PASSWORD:}
```

The accepted names are `http`, `youtube`, `soundcloud`, `bandcamp`, `twitch`, `vimeo`, `nico` (or `niconico`) and `radio`. The `http` block takes precedence over the legacy proxy `httpConfig.proxyHost`, which stays limited to this source. LavaSrc keeps its own settings. The global route planner applies to built-in sources, which rules out combining these blocks with a non-empty `ratelimit.ipBlocks`.

The proxy must accept numeric destinations. The server resolves and checks addresses, including after a redirect. For HTTPS, it opens a `CONNECT` tunnel to the checked address and verifies the site certificate against its original name. The proxy's Basic authentication travels over the HTTP link to the proxy. Protect this link. A proxy failure fails with no direct fallback connection.

## Radios and large playlists

To search for a radio by name, enable `lavalink.server.sources.radio: true`. The source is off by default. Send `radiosearch:fip` to `/v4/loadtracks` to get up to 20 stations ranked by listen count. The search only queries [Radio Browser](https://docs.radio-browser.info/). To find the same station again, keep the encoded track or load `radio:<stationuuid>`. The `clinkstone check radio=fip` command checks ten seconds of the first station.

On open, the player reports a listen and gets the current address of the station [as the directory asks](https://api.radio-browser.info/howto). If the directory is unavailable after at most two 3 s requests to distinct addresses, the player tries the track's address. The probe, the redirects and the stream go through the protected HTTP client.

To broadcast the same public radio in several voice channels, add `sharedStreams: true` under `lavalink.server`. By default, the server creates neither a registry nor a station thread. Sharing covers HTTP `isStream` tracks (MP3, AAC, Ogg, HLS), Radio Browser and Twitch started at zero. The source, the identifier and the probe data must be identical. A YouTube live stream may depend on the player's authorization and accept a move in time. It stays individual.

Count one playback thread per station in addition to the voice channel players. The station keeps at most one second of blocks, including 200 ms of lead over the fastest player. The cost grows with the number of distinct volumes. Opus at 100 passes straight through. Filters, fades and smooth pauses use the raw audio in the voice channel concerned. If all voice channels stop on pause, the reserve fills up and then reads stop. A player that has fallen past the history rejoins the live edge after its own reserve. The last one to leave frees the station.

To read a playlist progressively, call `GET /v4/loadtracks?identifier=…&pageSize=100`. While `data.info.next` exists, send its value back in `page`, with the same identifier and `pageSize` between 1 and 500. A natural page may be shorter. The `selectedTrack` index is relative to the page, or is −1. A playlist changed at the provider between two calls can shift the results.

The signed cursor is limited to 4 KiB and valid for 15 minutes on the process that issued it. Keep affinity with this instance behind a load balancer. After a restart or a 400 response for an invalid cursor, start again at the first page. On `loadType: error`, you can request the same page again. The cursor is not a snapshot of the playlist.

YouTube playlists, SoundCloud playlists and likes, and LavaSrc collections with pagination use the provider's pages. For a SoundCloud playlist, each call reads the identifiers again, then fetches the entries of the needed batch. The full-load caps stay in force without `pageSize`. Sources with no continuation, including WebAssembly modules, return the ordinary playlist without `next`.

## When a source drops

If the audio comes back, let the player continue. A `Retry` line gives the source, the cause, the number of attempts and the outcome (`success` or `failed`). With Prometheus, watch for increases in `lavalink_source_recoveries_total` by `source` and `result`. A success can leave a gap if the outage exceeds the audio reserve.

For a YouTube file, the player aims for at least 30 s of lead at the average bitrate, within 1 MiB at most, history included. The `lavalink.server.frameBufferDurationMs: 5000` value of the example keeps this target. A value above `30000` raises it within the byte cap. Audio starts as soon as the player is ready. Live streams keep their usual settings.

On these files, the player tolerates 10 s of silence between two body reads, more if `socketTimeoutMs` is higher. The connection and the headers keep their usual 3 s default timeouts. After a network drop, an HTTP 5xx or a 403 rejection of the media, the player requests the same byte again. The retry lasts at most 45 s and counts at most 12 attempts, with growing random waits capped at 5 s. Only the return of bytes confirms the resume. One minute of audio without a drop, estimated at the average bitrate, rearms both limits.

A fallback profile that fails to load the track details is set aside for this drop. Its error does not replace the current profile's error. A private video or a rejection of the details by the current profile stops the attempts. The player plays the audio already received before reporting a failure.

1. On `idle`, the server reopened a connection that had gone silent. If failures repeat across several sites, check network egress, DNS and the proxy timeouts.
2. On `limited`, reduce requests. On `unavailable`, check the upstream with the command below. On SoundCloud, a segment rejection can come from an expired address. The player renews the playlist once, even after a long pause.
3. If it gives up, note the site, the time, the cause and the order of events. Keep signed addresses, tokens and encoded tracks out of the logs. Wait for the track end before chaining the next one to avoid two starts. Apart from YouTube files, the HTTP retry budget stays at five attempts in 20 s. The `loadtracks` timeouts are unchanged.

After a bot outage, reconnect the session with its identifier before expiry if `resuming` was enabled. After `ready`, the pending messages are sent in order, then positions are refreshed. A message accepted by the socket but lost on the way stays undetectable. Read the players again over REST after reconnecting to resync the bot. Without resume, the session and its voice connections are destroyed. Delete players abandoned on pause, because they are no longer cleaned up after one minute.

### YouTube's last resort

`TV_SAMSUNG` is only used when every other YouTube profile has failed. The first track then runs the player script in an isolated process: 6 to 9 s of processor time and 190 to 240 MiB of memory, measured on December 30, 2026 with two real scripts. The memory is given back at the end. The following tracks take less than half a second of computation. In any case, the sound only starts after the ad announced by YouTube, about 7 s that day.

The process has the lowest priority. With a single processor, it also pauses regularly to let the audio through. Under `--cpus 1 --memory 768m`, 50 Opus channels and 20 AAC channels played during a complete analysis with no missed or late frame. Close to the capacity of the machine, frames can be late.

With a container limited to 256 MiB, the analysis succeeded. At 128 MiB, the system stopped it and the server went on: only this profile was unavailable. `plugins.youtube.backupClients: [IOS_PRODUCER]` removes it. If the system refuses the isolation (`seccomp`), the first analysis logs one warning and the profile is skipped. The script is never run without isolation.

## Detect a source failure

From the bot's machine, with its `application.yml`, its variables and the same binary or the same image, pick the matching command.

```sh
clinkstone check
clinkstone check youtube soundcloud
docker compose run --rm --no-deps lavalink check youtube soundcloud
```

Without a site, the check reads the configuration, lists the active sources and checks the port with a local connection. `free` (connection refused) and `server` (Lavalink v4 header) are fine. An undetermined port, the default password, no source or an invalid configuration give 2.

With sites, the check disables OAuth and the YouTube attestation token. It loads a track, opens it, then decodes ten seconds. For an [installed module](#install-audiomack), it passes the identifier only to the named module and takes its first track. No listening port, no audio recorded. Total duration under one minute. One JSON line per site on stdout.

```json
{ "site": "youtube", "stage": "open", "profile": "ANDROID_VR,IOS", "reason": "denied", "code": 1 }
```

| Code | Meaning                                                                              | `reason`                                                        |
| ---- | ------------------------------------------------------------------------------------ | --------------------------------------------------------------- |
| 0    | Ten seconds decoded                                                                  | `null`                                                          |
| 1    | Response not understood, failing service, truncated audio or rejection after loading | `changed`, `unavailable`, `denied` at `open` or `play`          |
| 2    | Missing track, rejection at search or load, rate limiting or network                 | `missing`, `denied` at `search` or `load`, `limited`, `network` |
| 2    | Inactive configuration or source                                                     | `null`, stage `config`                                          |

Code 1 takes precedence over 2. `profile` gives the winning profile, the failing profiles or `null` when none answered. An address rejected elsewhere predicts nothing for the bot's address.

For YouTube and SoundCloud, search is tested separately. The check uses [two LibriVox books](../crates/sources/reference/youtube/README.md) and the NASA sounds [Delta IV](https://soundcloud.com/nasa/delta-iv-launch) and [Apollo 11](https://soundcloud.com/nasa/apollo-11-we-have-a-lift-off). If the first track is missing or rejected, even at playback, it tries the second and returns its result. To replace them, give two distinct identifiers per site.

```sh
clinkstone check youtube=LlRS-4Ad10Q,Cyu6on6oLQU soundcloud=nasa/delta-iv-launch,nasa/apollo-11-we-have-a-lift-off
```

### Check whole tracks

```sh
clinkstone check --full soundcloud=nasa/delta-iv-launch,nasa/apollo-11-we-have-a-lift-off
```

With `--full`, give one or more identifiers per site, separated by commas. The check runs up to eight tracks in parallel and writes one line per track in the requested order, without printing addresses. Each track is independent, with no prior search and no fallback track. The two default YouTube books exceed the 15 minute limit. Choose identifiers of shorter videos.

The player decodes in real time with its usual reserve, then discards the audio. `seconds` gives the decoded duration, `expected` the announced duration in seconds or `null` if it is missing. `recoveries` counts the successful resumes. Code 0 requires a natural end with a difference of at most 2 s or 1% of the announced duration, whichever is larger. A live stream, an unknown duration or one over 15 minutes gives code 2 at load. The 15 minute limit also applies to the audio actually received.

`interruptions` details the first 256 interruptions. For each one, `seconds` gives the audible position when the player detects the drop, `cause` is `reset`, `eof`, `timeout` or `http`, and `status` gives the HTTP status in case of rejection, otherwise `null`. `outcome` is `success` or `failed`. `durationMs` measures the duration of the attempt. The reserve can hide this duration entirely.

If SoundCloud reports a restricted preview, the full check returns `missing` with the duration actually read. The LavaSrc and WebAssembly mirrors move on to the next result, even if `soundcloudFilterOutPreviewTracks` is disabled.

If opening fails and at least one YouTube profile received HTTP 403 from the audio server, the player waits one second then retries the profiles concerned once with fresh addresses. A line at `debug` level and the `lavalink_source_recoveries_total` counter give the outcome. A rejection of the video itself does not trigger this retry.

### Alert after three runs

[watch.py](../tools/watch/watch.py) requires Python 3 on Linux. It runs the check once and keeps a lock and a small JSON file in `STATE_DIRECTORY` (existing, writable directory, by default the current directory). By default it checks YouTube and SoundCloud. To choose the sources, set `LVRS_CHECK_SITES` with one `check` argument per line. The monitoring container must have read-only access to the same modules. The variable replaces the default list. Example with a command that reads the message on its standard input.

```sh
STATE_DIRECTORY=/var/lib/lavalink-check python3 -B /opt/Lavalink/watch.py /usr/local/bin/notifier
```

Without a command, notifications go to stdout. Per site, three consecutive runs without success, spaced at least five hours apart, give a single alert. It reports a failure if the series contains a code 1, otherwise three inconclusive checks. The first 0 after an alert announces the recovery. On a YouTube failure, run `crates/sources/reference/youtube/real` from the same address with the original plugin. If only it plays, compare the profiles and the Rust code. If both stay silent, check access from this address and consult upstream.

Two inactive examples in [tools/watch](../tools/watch), to choose according to the installation.

- **systemd**. Binary in `/usr/local/bin`, script and YAML in `/opt/Lavalink`, variables in `/etc/lavalink/check.env`. The service uses a dynamic user and a private state directory. The timer targets 0, 6, 12 and 18 h, with a random offset of 0 to 15 minutes.
- **Compose**. Put the YAML next to `compose.yml`. Set `LAVALINK_IMAGE` and the same variables as for the server, including `LAVALINK_SERVER_PASSWORD`. The separate container sleeps between runs and keeps its state in the `state` volume. Check the file with `docker compose -f tools/watch/compose.yml config -q`.

### Real listening and upstream

With `metrics.prometheus.enabled: true`, collect `lavalink_source_requests_total{source,stage,result}`. Each real search or load call counts once, even when shared. Opening and end of playback are counted separately. A voluntary stop does not count as a failure. The stages are `search`, `load`, `open`, `play`. The result is `success` or one of the six reasons above.

[alerts.yml](../tools/watch/alerts.yml) provides two rules for Prometheus or vmalert. Each requires at least 20 operations over 30 minutes per source and stage, with a threshold exceeded for five minutes.

- Warning above 25% of `changed` or `unavailable`.
- Critical alert above 80% counting `denied`, `limited` and `network` as well. Missing tracks only enter the total.

Test from `tools/watch` with `promtool test rules alerts.test.yml` and `python3 -B test_watch.py`.

[Renovate](../.github/renovate.json) tracks the bench versions and the latest commits of the [eleven projects](../crates/bench/upstream.txt). One pull request per project, a single one for LavaSearch, LavaLyrics, SponsorBlock and LavaDSPX, with the comparison command, automatic merge disabled. Check the artifact digests before any new reference. No remote repository, periodic check or recipient is configured by these files.

## Accepted known vulnerabilities

- [RUSTSEC-2026-0387](https://rustsec.org/advisories/RUSTSEC-2026-0387.html) concerns `crypto-bigint` 0.5.5 via `p256` 0.13. A timing leak remains possible despite `p256`'s own arithmetic. The signing key is renewed at each voice session. This risk is provisionally accepted.

Remove this exemption as soon as `davey` accepts `p256` 0.14 or later. An exemption that has become useless makes `tools/deny` fail. Before distributing an image, read [what concerns HE-AAC](#published-image-and-he-aac).
