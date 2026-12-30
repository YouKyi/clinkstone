# Bridge to JARs with no Rust version

**Last resort, built last (work package 15).** Known plugins are rewritten in Rust and do not need this bridge (`design.md`, Plugins section). It only serves a JAR we have not rewritten, and only for what that JAR brings: its tracks, routes, filters. The other tracks are still played by the Rust engine, without touching the JVM.

Work package 15a covers the separate host and protocol v1. Work package 15b adds [the Java image and the fallback](operations.md#java-image).

## The problem

A Lavalink plugin is a Java JAR. It handles real lavaplayer objects (`AudioPlayer`, `AudioTrack`, `TrackMarker`), Spring beans and its own HTTP routes. A Rust program cannot load it.

## The solution

A real, unmodified Lavalink 4.3.0 runs next to the Rust server. We call it **the host**. It loads plugins as usual. It has its sessions and players, but it never connects to Discord.

A small plugin of ours, **the bridge**, is loaded in the host. It gives the Rust server the Opus frames that the players produce.

```text
 bot (Shoukaku)          Rust server                         host (JVM, optional)
 ─────────────   REST/WS ┌───────────────────────┐  REST/WS  ┌─────────────────────────────┐
              ──────────▶│ API v4, sessions      │──────────▶│ Unmodified Lavalink 4.3.0   │
                         │ players, resume       │           │  + unmodified JAR plugins   │
 Discord ◀───────────────│ voice: gateway,       │◀──────────│  + bridge (our JAR)         │
          encrypted UDP  │ DAVE, 20 ms pacing    │  Opus     │  players, sources, filters  │
                         └───────────────────────┘  frames   └─────────────────────────────┘
```

A host plugin sees no difference: these are real sessions and real players. But only the tracks that need it go through there.

| Extension point                                   | Goes through                                                           |
| ------------------------------------------------- | ---------------------------------------------------------------------- |
| Audio source (`AudioPlayerManagerConfiguration`)  | loading and playback relayed to the host                               |
| HTTP routes (`@RestController`)                   | HTTP relay, after authentication by Rust                               |
| WebSocket messages (`ISocketContext.sendMessage`) | relayed to the client as is                                            |
| `pluginInfo` (`AudioPluginInfoModifier`)          | already in the host's responses                                        |
| Filters (`AudioFilterExtension`)                  | the track goes through the host if its source is active there          |
| Player listening (`PluginEventHandler`)           | tracks played by the host, or all compatible sources with `allPlayers` |

The full list, row by row, is in `inventory/80-plugins.md`.

**Cost**: one extra JVM, only when a host is configured. Without a JAR plugin, there is neither JVM nor bridge.

### The lightest possible host

The host stays a real Lavalink: the plugins need Spring and lavaplayer, a reduced host written by us would break some. We slim it through its settings, to be measured one by one against the 221 MiB of an ordinary Lavalink at idle:

- serial garbage collector, small heap, bounded stacks and metaspace, a single compilation level;
- class data sharing archive (CDS) prepared when the image is built, mostly for startup;
- built-in sources, voice, metrics and request logs turned off.

### Two ways to launch it

Decided on December 27, 2026: Java stays an option, only for the plugins we do not know how to run.

|                   | `-java` image                                                      | Separate host                                 |
| ----------------- | ------------------------------------------------------------------ | --------------------------------------------- |
| Action            | take the `-java` image, put the JAR in `plugins/`                  | one more service in Compose, `pluginHost.url` |
| Who launches Java | our server, for an unknown JAR or a known JAR with active fallback | Compose                                       |
| For whom          | the common case: nothing else to configure                         | maximum isolation, or host on another machine |

The ordinary image contains no Java and does not change: small, `scratch`, Landlock. The `-java` image adds the Java runtime, the host and the bridge. The same protocol serves in both cases: launching the host amounts to starting a process, then setting `pluginHost.url` on the loopback.

When the server launches the host itself:

- At startup, it reads the manifest of each JAR. Known: Rust version, the JAR is not loaded. Unknown: it goes to the host, and the log names it with the memory Java may take. With the fallback active, known JARs also go to Java and stay available in Rust.
- `lavalink.server.pluginHost.enabled: false` forbids any launch. An unknown JAR then blocks startup, as in the ordinary image, whose message points to the `-java` image.
- The host listens on the loopback, with a password drawn at random at each launch. It receives an emptied environment and only its own configuration, never our password.
- It stops with the server. If it goes down, it is relaunched with increasing wait, and native tracks carry on. Its memory is capped by `-Xmx`, adjustable.
- A JAR runs under the same user as the server. The server therefore makes itself unreadable to other processes (`PR_SET_DUMPABLE`) and the host gets its own Landlock rules. It is less airtight than a separate container, and the documentation says so.

## Rust server configuration

```yaml
lavalink:
  server:
    pluginHost:
      url: "http://lavalink-plugins:2333" # missing = local detection in the Java variant
      password: "…" # host password, different from the clients' one
      startupTimeoutMs: 120000
      allPlayers: false # true = all sources available on the host
      enabled: true
      logs: false # raw JAR output, potentially sensitive
      heapMiB: 192 # Java variant host only
      fallback: false # if Rust fails on a shared source
```

The equivalent variables are `LAVALINK_SERVER_PLUGINHOST_URL`, `LAVALINK_SERVER_PLUGINHOST_PASSWORD`, `LAVALINK_SERVER_PLUGINHOST_STARTUPTIMEOUTMS` and `LAVALINK_SERVER_PLUGINHOST_ALLPLAYERS`. The address must be an HTTP origin without credentials, path, query or fragment. Reserve this network for the server and its host. The accepted startup timeout ranges from 1 to 600,000 ms.

For the Java variant, see [local launch and Maven dependencies](operations.md#java-image). In the other mode, the host is a separate container on a private network, with its own `application.yml`: the JARs to load, built-in sources turned off unless needed, and its password. It reads the addresses given to it on its own, without our internal network check: this network must lead only to the Internet and to our server.

If `lavalink.plugins` declares a plugin that the Rust server does not provide itself and no host is configured, the server refuses to start and names the plugin. With a host, Rust logs the name of the unknown plugin declared or found in a local JAR. The operator places the JAR and its configuration in the host.

## Host side: the bridge

- A Java 17 JAR, manifest `lavalink-plugins/clinkstone-bridge.properties` (`name=clinkstone-bridge`).
- It uses only the public API: `ISocketServer`, `ISocketContext`, `IPlayer`, `AudioPlayer.provide(MutableAudioFrame)`, Spring WebSocket. No Lavalink internal class, no reflection.
- It must work on the official image (Spring Boot 3.3, Undertow, Java 17) and on the modified image (Spring Boot 4.0, Tomcat, Java 25).

### `GET /bridge/v1/frames` (binary WebSocket)

It is its only address. The protocol version is in the path.

The host password is checked during the handshake, in constant time: missing or wrong → 401. A single connection serves all players. Integers are big-endian.

| Direction   | Byte   | Message | Fields                                                 | Meaning of the message                                |
| ----------- | ------ | ------- | ------------------------------------------------------ | ----------------------------------------------------- |
| Rust → host | `0x01` | OPEN    | channel `u32`, server `u64`, session (ASCII, the rest) | opens a channel to a player. No response, except GONE |
| Rust → host | `0x02` | PULL    | channel `u32`, count `u8` (1 to 255)                   | requests frames                                       |
| Rust → host | `0x03` | CLOSE   | channel `u32`                                          | closes the channel                                    |
| host → Rust | `0x81` | FRAME   | channel `u32`, Opus frame (the rest)                   | one 20 ms frame                                       |
| host → Rust | `0x82` | EMPTY   | channel `u32`                                          | nothing to provide for now                            |
| host → Rust | `0x83` | GONE    | channel `u32`                                          | unknown or destroyed session or player                |

Rules:

1. Each requested frame corresponds to **one** `audioPlayer.provide(frame)` call, without waiting. That is exactly what Lavalink's voice stack does. Position, end of track, `TrackStuckEvent` and the cleanup of inactive players therefore keep their original behavior.
2. When `provide` returns nothing or fails, the bridge sends EMPTY and drops the rest of the current request.
3. When the player does not exist, or is no longer the one that was opened, the bridge sends GONE and forgets the channel. OPEN never creates a player.
4. Only one PULL at a time per channel: Rust waits for the last requested frame, EMPTY or GONE before the next one. There is therefore no queue to bound. A plugin listener that blocks freezes only its channel.
5. Rust chooses the channel numbers and never reuses one on the same connection. PULL on an unknown channel: GONE. CLOSE on an unknown channel: ignored. After CLOSE, Rust ignores the frames still on the way.
6. Unknown or truncated message, extra PULL, channel already open: 1002 close. More than 256 bytes: 1009. More than 4096 open channels: 1008. Rust side too slow to read (10 s or 1 MiB pending): 1008.
7. Closing the connection: all its channels are forgotten, the host's players do not change.

## Rust server side

### Who plays a track

| Case                                                            | Played by                                                             |
| --------------------------------------------------------------- | --------------------------------------------------------------------- |
| Source written in Rust                                          | Rust                                                                  |
| Source only the host knows (`sourceManagers` of its `/v4/info`) | the host                                                              |
| Source on both sides, such as `youtube`                         | Rust, then the host after an error if `pluginHost.fallback` is active |
| Player with a filter only the host knows                        | the host, if the track's source is active there                       |
| `allPlayers: true`                                              | the host, for the sources it supports                                 |

`allPlayers` serves an unknown plugin that listens to all players. It is off by default and the server announces it at startup. If Java ignores a native source, Rust continues its playback. It logs the source and any Java filter it had to ignore. The filter stays configured for the next compatible track.

The encoded form of tracks is the same on both sides. Switching from one engine to the other therefore amounts to reopening the same track at the position of the frames already returned.

### Loading

Rust tries the native sources before sending an identifier with no result to the host. An HTTP track already recognized therefore stays native. For a JAR source, Rust returns the `loadtracks` response, `encoded` and `pluginInfo` included, after checking the tracks and their source. An encoded track from a source unknown to Rust is decoded by the host if the host announces it.

### Playback

Opening a host track means setting the track, the position and only the JAR filters on a host player (`PATCH`), opening a bridge channel, then pulling the frames. They arrive as 20 ms 48 kHz stereo Opus: without a filter on our side, they go back to Discord without being decoded. Volume and ordinary filters stay in Rust.

- End, exception and stuck come from the host's events. Rust translates them for its own player and does not forward them to the client.
- A seek is a `PATCH` of the position. A filter change on a track that stays in Java is a `PATCH` on the same player. The channel stays open, including on a live stream.
- At the end, on stop or on track replacement, Rust closes the channel and sends `PATCH {"track":{"encoded":null}}`. The Java player keeps the plugins' settings. Its deletion by `DELETE` follows that of the Rust player if a host track or a relayed route targeted this guild. The session remembers at most 4,096 affected guilds. Its destruction closes the host session and its players.
- A host player holds only one track. With `nextTrack`, the next one waits for the end of the first: the transition keeps a short gap.
- The bridge provides up to sixteen frames per request. The Rust player keeps at most twenty frames ahead in its output queue. The host's `playerUpdate` messages realign the position of a seek decided by a JAR, with a targeted maximum lag of one send interval. The re-encoded track keeps this position for resume.
- A JAR that pauses the player can produce EMPTY indefinitely. Rust keeps the track and leaves it to the host to decide whether to report a stuck track. The client can send `paused: false` again, even if the local state already indicates playback.

### Sessions

Each client session has its own on the host, with the same `User-Id` and `Client-Name`. The identifiers differ: Rust replaces its own with the host's in the path of relayed requests. If the host restarts, Rust reopens the sessions and the client sees nothing.

Rust keeps for itself `ready`, `stats`, `playerUpdate` and the five ordinary events. Any other message is forwarded to the client as is, in order. While the client is away, it waits in the same queue as ours.

### Requests

A route Rust does not know is relayed after authentication, with the host password. Method, parameters, body and content type pass through, the response comes back as is, 404 included. Sizes and durations are bounded in both directions. `/bridge/…` gives 404.

The relay rebuilds the headers. Each segment decoded once must be valid UTF-8 and must be neither `.` nor `..`, nor contain `/`, `\`, `;`, `%`, a control character or the client's password. `bridge` and `sessions` are recognized after decoding. Apart from the session identifier, the forwarded path stays the one received. It keeps the representation headers and the `X-*` headers in the response, without forwarding cookies or following redirects. Bodies received from the client are limited to 16 MiB in 10 s and command responses to 2 MiB in 5 s. For `loadtracks` and relayed routes, the response limit is 16 MiB in 60 s. A loss of the bridge interrupts the pending requests. The session WebSocket receives at most 1 MiB per message. The bridge has a five-second window to answer a frame request.

`/v4/info` adds the host's plugins, sources and filters to ours, without the bridge.

### Startup and failures

The server waits for `GET /version`, reads `/v4/info`, then opens the bridge. It opens its port only afterward. Timed out, password rejected or bridge missing: it stops with a clear message.

After that, a host failure affects only the host: its tracks fail like an ordinary track, its routes answer 503, and Rust tries to find it again every five seconds. The rest carries on.

## Known limits

- Without `allPlayers`, a plugin that listens to players only sees the tracks played by the host.
- Pause and volume changes decided by a JAR are audible. REST keeps the values requested by the client. Protocol v1 carries no additional command state. On the real Lavalink, `playerUpdate` contains the position, the connection, the time and the ping. It contains neither pause nor volume.
- If a JAR stops or replaces the track, the end reason comes from the host. In case of replacement, Rust logs the case and stops the track launched by the JAR. It does not take over the bot's voice. SponsorBlock categories stay active until the player is destroyed.
- The host session is never interrupted: `onSocketContextPaused` and `onWebSocketOpen(resumed = true)` are not called, and `onWebSocketMessageOut` does not see the messages produced by Rust.
- A `RestInterceptor` only intercepts relayed requests.
- A WebSocket added by a plugin is not relayed. None of the studied plugins has one.
- With a host, an unknown route requested without a password gives 401 instead of 404: Rust does not know whether it exists.
- A plugin that acts on voice through Lavalink or Koe internal classes will not work: voice is not in the host.

## Expected evidence

The original YouTube plugin as fallback, and LavaSrc, SponsorBlock and LavaDSPX treated as unknowns: a source, a listener and filters. For each, the same request sequence is played against an ordinary Lavalink and against ours, and the responses, events and sounds are compared. Meanwhile, a native track plays without touching the host, including when it is stopped.
