# 80 — Plugins

The Lavalink 4.3.0 plugin API and how our solution provides it.

**Known plugins are native**: youtube-plugin, LavaSrc, LavaSearch, LavaLyrics, SponsorBlock and LavaDSPX are rewritten in Rust, without a JVM. For them, only rows PLG-001 to 007 (recognizing the declaration, the JAR and the configuration) and the comparison with the real JAR (section 3) matter.

The rest of this file applies to a JAR without a Rust version, loaded by the host (`../plugin-bridge.md`).

**Source**: `A/` = `.refs/lavalink/plugin-api/src/main/java/dev/arbjerg/lavalink/api/`, `L/` = `.refs/lavalink/LavalinkServer/src/main/java/lavalink/server/`. Plugins read: `.refs/plugins/src/`.

"Provided by": **host** = the real Lavalink that loads the JARs, **Rust** = our server, **both** = the host executes, Rust relays.

## 1. Loading

| ID | Function | Exact behavior | Provided by | Source | Evidence |
|---|---|---|---|---|---|
| PLG-001 | Declaration | `lavalink.plugins[]`: `dependency` (`group:name:version`, otherwise stop), `repository`, `snapshot`. | host | `L/bootstrap/PluginManager.kt` | `config::plugins::known_plugins` and `validate_all_downloads_before_network` on the Rust side |
| PLG-002 | Download | From `defaultPluginRepository` or the given repository, to `pluginsDir`. Another version already present: deleted. Failure: warning, the server starts without it. In the `-java` image, Rust itself downloads only the JARs meant for Java, deletes nothing and **stops on failure**. | host, Rust in the `-java` image | same file | `java::maven_repository`, `tools/bench host fallback` with the image (fake repository) |
| PLG-003 | Local JARs | Every `.jar` in `pluginsDir` is loaded, declared or not. Without a manifest: stop at startup. Empty: deleted. | host | same file | `tools/bench host jars` and `config::plugins::required_manifest_fields` |
| PLG-004 | Manifest | `lavalink-plugins/*.properties`: `name`, `path`, `version`, all required. | host | same file | `host::protocol`, `host::unknown`, `required_manifest_fields` |
| PLG-005 | Configuration | Keys under `plugins.<name>` in `application.yml`, read by the plugin. The separate host has its own file and its own password. | host | Spring Boot | `host::jars`, `crates/bench/config/host.yml` |
| PLG-006 | `/v4/info` | `plugins`: name and version from each manifest. The bridge does not appear there. | both | `L/info/InfoRestHandler.kt` | `host::unknown` checks the name, the source and the absence of the bridge |
| PLG-007 | Unknown plugin | Without a host, Rust refuses to start and names the plugin. With a separate host, it logs its name and leaves loading to Java. The `-java` image launches Java itself, except with `pluginHost.enabled: false`. | Rust | decision | `config::plugins::required_manifest_fields`, `automatic_host_selection`, `tools/bench host image` |
| PLG-008 | Known plugin | Recognized by its coordinates (`lavalink.plugins`, ignoring the version) or by the `name` in the manifest of a JAR in `pluginsDir`. Nothing is downloaded or executed, unless the fallback is enabled (PLG-009). `/v4/info` shows the declared name and version. | Rust | decision | `tools/bench youtube` and `tools/bench lavasrc` |
| PLG-009 | Fallback to the original plugin | Off by default (`pluginHost.fallback`). After a native load, open or playback error on a shared source, Java resumes at the last rendered position, without a second start. | both | decision | `tools/bench host fallback`, `fallback_restarts_once_at_the_delivered_position`, `stalled_fallback_reports_a_second_deadline` |

## 2. Extension points

The `host::…` evidence is run with `tools/bench host`.

| ID | Extension point | What a plugin can do | Provided by | Source | Evidence |
|---|---|---|---|---|---|
| PLG-010 | `AudioPlayerManagerConfiguration.configure` | Add sources, change the manager, even replace it. Called before the `http` source is added. | host | `A/AudioPlayerManagerConfiguration.kt` | LavaSrc in `host::jars` |
| PLG-011 | `AudioSourceManager` beans | Added after the built-in sources, before PLG-010. | host | `L/config/AudioPlayerConfiguration.kt` | `host::unknown`, `fixture` source |
| PLG-012 | `MediaContainerProbe` beans | New formats for `http` and `local`. | host | same file | `host::unknown`, playback with the `fixture-ogg` probe |
| PLG-013 | `AudioPluginInfoModifier` | Fill in the `pluginInfo` of a track or a playlist. | host | `A/AudioPluginInfoModifier.kt` | LavaSrc in `host::jars`, load, decode, player and track start |
| PLG-014 | `AudioFilterExtension` | Filter under `filters.pluginFilters.<name>`, name added to `/v4/info`. | host | `A/AudioFilterExtension.kt` | `host::jars`, LavaDSPX high-pass, change without a new track, native-only source and audio received on the fake Discord |
| PLG-015 | `PluginEventHandler.onWebSocketOpen(context, resumed)` | Session open. `resumed = true` never happens: for the host, the session was not interrupted. | host | `A/PluginEventHandler.kt` | `host::jars`, SponsorBlock category configuration |
| PLG-016 | `onSocketContextPaused` | **Not called.** Same reason. | — | same file | limitation |
| PLG-017 | `onSocketContextDestroyed`, `onNewPlayer`, `onDestroyPlayer` | The channel disappears with the track. The host player and the JAR settings persist until the player or the session is deleted. | host | same file | `host::routes`, `host::jars`, `host::unknown`, counters after creation by route, two SponsorBlock seeks, stop, replace, player deletion and session close |
| PLG-018 | `onWebSocketMessageOut` | Sees the host's messages, not those of Rust: `ready` after a resume, `WebSocketClosedEvent`, voice `playerUpdate`. | host, partial | same file | `host::unknown`, JVM message counter |
| PLG-019 | `ISocketContext.sendMessage` | Free-form JSON message to the client, passed on unchanged and in order. | both | `A/ISocketContext.kt` | `host::jars`, `SegmentsLoaded` then `SegmentSkipped` |
| PLG-020 | `ISocketContext.closeWebSocket` | Rust closes the client with the same code and the same reason. | both | same file | `host::close`, code 4003 and reason `fixture` |
| PLG-021 | `ISocketContext.players`, `getPlayer`, `destroyPlayer` | Real players. `getPlayer` creates one if missing. | host | same file | `host::protocol` checks 404 then GONE after recreation |
| PLG-022 | `IPlayer.play`, `stop`, `setPause`, `seekTo`, `setVolume` | The audio follows the JAR. REST keeps the client's pause and volume. `paused: false` lifts the JAR's pause. The `playerUpdate` messages resync a seek within one interval. If the JAR stops or replaces the track, its end reason is preserved. Rust logs a replacement and stops the new track without forwarding it. | both | `A/IPlayer.kt` | `host::commands`, `host::unknown`, `host::jars` |
| PLG-023 | `IPlayer.audioPlayer` | Listeners, markers, lavaplayer's `setFilterFactory`. | host | same file | `host::jars` and `host::blocked_listener` |
| PLG-024 | `ISocketServer.sessions`, `resumableSessions` | `sessions` complete, `resumableSessions` always empty. | host, partial | `A/ISocketServer.kt` | `host::unknown`, counting route of the test JAR |
| PLG-025 | `@RestController` | Unknown routes after authentication. Method, parameters, body, status and useful response headers. The client's password and cookies stay on the Rust side. | both | Spring | `host::routes`, `host::jars`, `host::unknown`, encoded paths, parameters, binary, 3 MiB response, 201, 302 and 404 |
| PLG-026 | `RestInterceptor` | Intercepts only relayed requests. | host, partial | `A/RestInterceptor.kt` | `host::routes`, `X-Fixture` header |
| PLG-027 | Other Spring beans, scheduled tasks, `@EventListener` | As today. | host | Spring | `host::unknown`, `ContextRefreshedEvent` counter |
| PLG-028 | Internal classes of Lavalink or Koe | Not guaranteed. Voice is not in the host. | — | — | limitation |

## 3. Test plugins

Latest versions published as of December 26, 2026, never modified.

| Plugin | Version | Uses | Scenario |
|---|---|---|---|
| youtube-plugin | `7e11ffa8` (the bot's one), 1.18.2 | PLG-010, 025 | `/v4/info`, `/youtube`, encoded track decoded |
| [LavaSrc](82-lavasrc.md) | 4.8.3 | PLG-008, 010, 013, 025 | [JAR replay](../../crates/sources/reference/lavasrc/README.md) and [server](../../crates/bench/README.md#lavasrc) with PATCH and playback through providers |
| LavaSearch | 1.0.0 | PLG-025 | `GET /v4/loadsearch` |
| LavaLyrics | 1.1.0 | PLG-015, 019, 024, 025 | subscription, routes under `/v4/sessions/…` |
| SponsorBlock | 3.0.1 | PLG-015, 019, 023, 025 | `PUT`, `GET`, `DELETE …/sponsorblock/categories` |
| LavaDSPX | 0.0.5 | PLG-014 | four filters, audio changed |
| Our own test plugin | — | the other rows | every extension point that no real plugin covers |
