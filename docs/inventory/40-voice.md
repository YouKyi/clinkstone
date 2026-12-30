# 40 — Voice stack

Everything Lavalink 4.3.0 does between the `voice` received from the client and the audio packets sent to Discord: voice gateway, UDP, RTP, encryption, pacing, DAVE, settings.

**Read in the source**: Koe 3.2.0 (`77a9c9f`), libdave-jvm 0.2.0 (`913380d`, which bundles libdave at commit `8de72b1`), official libdave v1.3.0 (`b5463c4`) to cross-check, udpqueue (`5c44035`, version 0.2.12), lavaplayer 2.2.7, Lavalink 4.3.0 (`cb2b3b4`), Shoukaku 4.3.0. Nothing was run: everything comes from reading the code. What could not be verified is marked NOT VERIFIED and repeated in section 8.

**Source column**: abbreviations below, paths under `.refs/`. `K/` = `koe/core/src/main/java/moe/kyokobot/koe/`, `L/` = `lavalink/LavalinkServer/src/main/java/lavalink/server/`, `D/` = `libdave-jvm/natives/libdave/cpp/src/`.

| Abbr. | File | Abbr. | File |
|---|---|---|---|
| `Gw` | `K/internal/gateway/AbstractMediaGatewayConnection.java` | `Ctx` | `L/io/SocketContext.kt` |
| `GwV5`, `GwV8` | `K/internal/gateway/MediaGatewayV5Connection.java`, `…V8Connection.java` | `Srv` | `L/io/SocketServer.kt` |
| `Valve` | `K/internal/gateway/MediaValveImpl.java` | `Rest` | `L/player/PlayerRestHandler.kt` |
| `Conn` | `K/internal/MediaConnectionImpl.java` | `Util` | `L/util/util.kt` |
| `Client` | `K/internal/KoeClientImpl.java` | `LPlayer` | `L/player/LavalinkPlayer.kt` |
| `Dave` | `K/internal/DAVEManager.java` | `Loss` | `L/player/AudioLossCounter.kt` |
| `Udp` | `K/internal/handler/DiscordUDPConnection.java` | `KoeCfg` | `L/config/KoeConfiguration.kt` |
| `Hole` | `K/internal/handler/HolepunchHandler.java` | `Opts` | `K/KoeOptionsBuilder.java` |
| `Poll` | `K/poller/AbstractFramePoller.java` | `NasPoll` | `koe/ext-udpqueue/…/UdpQueueOpusFramePoller.java` |
| `OpusPoll` | `K/poller/AbstractOpusFramePoller.java` | `NasPool` | `koe/ext-udpqueue/…/QueueManagerPool.java` |
| `Crypto/` | `K/internal/crypto/` | `sender.rs` | `udpqueue/native/src/sender.rs` |

**Evidence column**: the method, then the scenario to play.

---

## 1. Voice gateway

A voice connection = a gateway object (WebSocket), a UDP object and a DAVE manager. The gateway object survives resumes and new identifications; it is only recreated when Lavalink changes `voice`.

### 1.1 Opening

| ID | Function | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| VOX-001 | URL | `wss://<host><path>?v=8`. Everything up to and including `://` is removed, then it is cut at the first `/`: before = host and port, after = path (`/` if missing). `h.discord.media:443` gives `wss://h.discord.media:443/?v=8`; `wss://h:2053/a/b` gives `wss://h:2053/a/b?v=8`. No other parameter (neither `encoding` nor `compress`). | `Gw` L659-683, `GwV8` L26 | `voice-diff`: endpoints with scheme, port, path |
| VOX-002 | Port | The one from the endpoint, otherwise 443. `:80` **is not corrected**: the connection goes out in TLS on port 80. The option that removes it exists (`enableWSSPortOverride`) but is `false` and Lavalink does not enable it. | `Gw` L130, L666-668, `Opts` L69 | `voice-diff`: endpoint with `:80`, then without a port |
| VOX-003 | Unreadable endpoint | Invalid URI (space, forbidden character): exception raised right away, before any connection and before Lavalink's `exceptionally`. So not the message of VOX-065. Observed for a space: 500, `java.net.URISyntaxException: Illegal character in authority at index 6`. | `Gw` L86-106 | `rest-diff`: endpoint containing a space |
| VOX-004 | TLS | Always TLS, even if the client wrote `ws://` or `http://`. Certificate validated by the Java runtime's store, hostname verified. With `verifyWSSHostname: false`, only the name check goes away: the chain is still validated. The TLS engine is then created without a hostname, so probably without SNI (NOT VERIFIED); in Rust, always send the SNI. | `Gw` L96-100, L642-649 | `voice-diff`: unknown CA, wrong name, option set to `false` |
| VOX-005 | Headers | `User-Agent: DiscordBot (https://github.com/KyokoBot/koe, 3.2.0)`. WebSocket version 13, no subprotocol, no extension (no `permessage-deflate`). Observed order: `user-agent`, `host`, `upgrade`, `connection`, `sec-websocket-key`, `origin`, `sec-websocket-version`. | `Gw` L542-556 | `voice-diff`: raw log of the handshake |
| VOX-006 | Limits | Handshake HTTP response: 65,536 bytes at most. Received WebSocket frame: 1,280,000 bytes at most. Beyond: exception, so VOX-033. Observed: Java resumes without the server seeing a Close 4000. | `Gw` L554-555, L651 | `voice-diff`: binary frame of 1,280,001 bytes |
| VOX-007 | Connection timeout | One timer per attempt, 10,000 ms by default (`gatewayConnectTimeoutMs`, 0 = no timer). It covers TCP, TLS and the 101 response. Text: `Voice gateway connection timed out after 10000 ms`. In practice, for the first connection, Lavalink gives up earlier (3,000 ms, VOX-064). | `Gw` L139-146 | `voice-diff`: TCP accepted, silent server |
| VOX-008 | Failure before the 101 | TCP refused, TLS refused, timed out or HTTP response other than 101: log, connection promise failed, channel closed, **no new attempt, no client event**. Lavalink answers the error VOX-065. | `Gw` L149-163, L461-469, L591-593 | `voice-diff`: 403 and 503 responses, closed port |
| VOX-009 | First message | As soon as the 101 arrives: IDENTIFY (op 0), or RESUME (op 7) if a READY has already been received. **HELLO is not awaited.** The connection is deemed established at that moment: the client's PATCH unblocks here, before READY. | `Gw` L578-590, `Conn` L65-70 | `voice-diff`: HELLO delayed by 2 s |

### 1.2 Messages sent

JSON without spaces, in text frames. The key order shown is the one produced by Java's hash table; it has no meaning for the protocol, the comparison must be done on the structure.

| ID | Function | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| VOX-010 | Envelope | `{"op":N,"d":…}`. Never a `seq` in the sent envelope. Discord identifiers are strings, SSRCs are unsigned 32-bit numbers. | `Gw` L516-540 | `voice-diff`: SSRC above 2³¹ |
| VOX-011 | op 0 IDENTIFY | `{"op":0,"d":{"user_id":"…","max_dave_protocol_version":1,"session_id":"…","video":true,"server_id":"<guild>","channel_id":"…","token":"…"}}`. `user_id` comes from the client's `User-Id` header, `channel_id` has gone through an integer again. `max_dave_protocol_version` is 0 if the DAVE library could not be loaded. | `Gw` L204-215, `GwV5` L41-43, `GwV8` L36-47 | `voice-diff`: first connection |
| VOX-012 | op 7 RESUME | `{"op":7,"d":{"seq_ack":n,"session_id":"…","video":true,"server_id":"…","token":"…"}}`. No `user_id`, no `channel_id`, no DAVE version. | `Gw` L217-227, `GwV5` L46-48, `GwV8` L50-52 | `voice-diff`: close 4015 after READY |
| VOX-013 | op 3 HEARTBEAT | `{"op":3,"d":{"seq_ack":n,"t":<ms since 1970>}}`. `t` is the wall clock time. | `GwV8` L55-59 | `voice-diff`: 200 ms interval |
| VOX-014 | op 15 MEDIA_SINK_WANTS | `{"op":15,"d":{"any":0}}`, plus a `"<ssrc>":0` key for each video stream already announced (VOX-027). Sent after each READY, each op 12 received and each op 13 received. | `Valve` L40-52, `GwV5` L56-68 | `voice-diff`: READY, then op 12, then op 13 |
| VOX-015 | op 16 | `{"op":16,"d":{}}`, once after each READY. The response is only logged. | `Gw` L271-274, L298-301 | `voice-diff`: first connection |
| VOX-016 | op 1 SELECT_PROTOCOL | `{"op":1,"d":{"rtc_connection_id":"<uuid v4>","mode":"M","protocol":"udp","address":"IP","data":{"mode":"M","address":"IP","port":P},"port":P,"codecs":[{"payload_type":120,"name":"opus","priority":1000,"type":"audio"}]}}`. `address`, `port` and `mode` are **duplicated**: in `data` and at the first level. `codecs` only contains Opus. New UUID on each READY. | `Gw` L400-429, `KoeCfg` L43, `K/codec/OpusCodecInfo.java` L16 | `voice-diff`: first connection |
| VOX-017 | op 5 SPEAKING | `{"op":5,"d":{"speaking":m,"delay":0,"ssrc":S}}`, `m` = 0 or 1 (never any other bit), `S` = SSRC received in READY. When it is sent: VOX-019, RTP-050, RTP-051. | `Gw` L197-202, `Conn` L32, L279-286 | `voice-diff`: full playback of a track |
| VOX-018 | op 12 VIDEO | `{"op":12,"d":{"audio_ssrc":S,"video_ssrc":0,"rtx_ssrc":0}}`, once after each op 1. | `Gw` L433-436 | `voice-diff`: first connection |
| VOX-019 | Order after READY | op 15, op 16, [UDP discovery], op 1, op 5 with `speaking` 0, op 12. The first two go out without waiting for UDP; the last three go out together on the discovery response. | `Gw` L268-276, L410-437, `GwV5` L71-73 | `voice-diff`: discovery response delayed by 3 s |
| VOX-020 | Channel closed | A message is only sent if TCP is open; otherwise it is dropped with no error and no queue. | `Gw` L527-540 | `unit`: send after a drop, nothing goes out |

### 1.3 Messages received

| ID | Function | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| VOX-021 | op 8 HELLO | Reads `d.heartbeat_interval`, truncated to an integer (`13750.5` becomes 13750), and arms the heartbeat (VOX-034). `v` and the other fields are ignored. | `Gw` L247-254 | `voice-diff`: interval with a decimal point |
| VOX-022 | op 2 READY | In order: session marked "resumable"; read of `port`, `ip`, `ssrc`, `modes`; `gatewayReady` reported up; op 15; op 16; choice of the encryption mode; new UDP socket (the old one is closed); discovery. `modes` or `ip` missing: VOX-033. | `Gw` L255-277, L400-440, `Conn` L308-314 | `voice-diff`: normal READY, then without `modes` |
| VOX-023 | op 4 SESSION_DESCRIPTION | Resets the attempt counter to 0. If no UDP socket exists: warning, message ignored. Otherwise, in order: op 5 resent if already speaking; mode and key (RTP-015); pacing start; DAVE (DAVE-003). An op 4 received later redoes everything: new key, new nonce counter, DAVE reset. | `Gw` L278-293, `Udp` L82-115, `GwV8` L178-182 | `voice-diff`: second op 4 in the middle of playback |
| VOX-024 | op 6 HEARTBEAT_ACK | `ping` = now − time of the last heartbeat sent, in ms. The returned `t` is not compared. | `Gw` L294-297 | `voice-diff`: ACK delayed by 150 ms, wrong `t` |
| VOX-025 | op 9 RESUMED | Resets the attempt counter to 0. Nothing else: no client event, UDP has not moved. | `Gw` L302-307 | `ws-diff`: successful resume, silence on the client side |
| VOX-026 | op 11 | `d.user_ids` (list): added to the members recognized by DAVE. No client event. | `Gw` L319-329, `GwV8` L185-189 | `voice-diff`: member announced, then op 27 concerning them |
| VOX-027 | op 12 | `video_ssrc` null or missing: the user is removed from the known streams, then op 15. Otherwise their `streams[].ssrc` replace the previous ones, then op 15; `streams` missing: VOX-033. **Then** op 5 is resent if speaking. | `Gw` L308-318, `Valve` L54-86, `OpusPoll` L179-183 | `voice-diff`: camera turned on then off during playback |
| VOX-028 | op 13 | `d.user_id`: removed from the video streams (op 15 sent even if it was unknown), then from the DAVE members. | `Gw` L330-336, `GwV8` L192-197 | `voice-diff`: departure of a never-announced member |
| VOX-029 | Other opcodes | 5, 10, 14, 17, 18, 19, 20, 32 and unknown ones: ignored, but their `seq` counts (VOX-030). | `Gw` L337-338, `GwV8` L65-67 | `voice-diff`: op 18 with `seq`, then heartbeat |
| VOX-030 | JSON `seq` | If the `seq` key is at the first level, it replaces the current value, with no order check. Stored **before** the message is processed. Initial value −1, so `"seq_ack":-1` as long as nothing numbered has arrived. Never reset to zero, even after a new IDENTIFY (except on a new Lavalink connection). | `GwV8` L23, L65-67 | `voice-diff`: decreasing `seq`, then new IDENTIFY |
| VOX-031 | Binary `seq` | Binary frame = `seq` (2 bytes, big-endian), `op` (1 byte), payload. `seq` is read as a **signed** 16-bit integer: 32768 becomes −32768 in `seq_ack`. Koe defect; see Pitfalls. Fewer than 3 bytes: VOX-033. | `GwV8` L118-125 | `voice-diff`: binary frame with `seq` 40000 |
| VOX-032 | JSON reading | Text message limited to 32,768 bytes. Missing field: 0, `null` or null list depending on the type, so often VOX-033 a bit further on. Non-JSON text or non-object root: VOX-033. | `K/internal/json/JsonTokener.java`, `Gw` L605-610 | `voice-diff`: truncated JSON, 40 kB message |
| VOX-033 | Processing error | Any exception: `gatewayError`, log, Close frame `4000` `Internal error`, TCP closed, then resume per VOX-041. The offending message is not replayed, since its `seq` is already acknowledged. | `Gw` L623-639 | `voice-diff`: op 2 without `modes` |

### 1.4 Heartbeat

| ID | Function | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| VOX-034 | Deadlines | First heartbeat one full interval after HELLO, then at a fixed rate. **No jitter**, no immediate heartbeat. | `Gw` L388-398 | `voice-diff`: 1000 ms interval, 5 timestamped heartbeats |
| VOX-035 | Ping | 0 before the first ACK, then the last measured round trip. Kept during and after a resume. There is no average. | `Gw` L81, L192-194, L295 | `ws-diff`: `playerUpdate` before and after the first ACK |
| VOX-036 | Missing ACK | Nothing: no close, no resume, heartbeats continue. A dead connection is only seen when TCP drops. | `Gw` L388-398 | `voice-diff`: no more ACKs for 5 intervals |
| VOX-037 | Edge cases | A second HELLO adds a second timer without stopping the first. `heartbeat_interval` null or missing: exception on arming, so VOX-033 (contract of the Java scheduler, NOT VERIFIED in Netty). Not to be copied: replace the timer and reject 0. | `Gw` L388-393, L447-454 | `voice-diff`: two HELLOs in a row |

### 1.5 Closes and resumes

| ID | Function | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| VOX-038 | Close received | `isOpen` becomes false, heartbeat stopped, handling according to the code (VOX-041 to 043) with `byRemote=true`. Koe **does not send back** a Close frame and does not close TCP itself: it waits for the server to cut. Close without a code: −1 (observed). | `Gw` L615-620, L447-454 | `voice-diff`: Close 4014, TCP left open |
| VOX-039 | TCP drop without Close | Equivalent to `1006`, reason `Abnormal closure`, `byRemote=false`. | `Gw` L564-569 | `voice-diff`: hard drop during playback |
| VOX-040 | WebSocket Ping | No Pong is sent back; Ping, Pong and continuation frames are ignored. Answering the Ping is a harmless difference, to be noted. | `Gw` L605-620 | `voice-diff`: Ping, wait 5 s for a Pong |
| VOX-041 | Codes followed by a reconnection | 1001, 1006, 4000, 4001, 4002, 4003, 4005, 4009, 4012, 4015, 4016, 4020 (and 4900, internal to Koe, never used by Lavalink). Same URL, then RESUME if a READY has been received, otherwise IDENTIFY. | `Gw` L471-488, `K/gateway/CloseCode.java` | `voice-diff`: one scenario per code |
| VOX-042 | 4006 session invalid | If a READY was received: forget the session and reconnect with a new IDENTIFY. Otherwise: give up. | `Gw` L489-498 | `voice-diff`: 4006 after READY, then before READY |
| VOX-043 | Codes followed by giving up | All others, including 1000, 4004, 4011, 4014, 4021, 4022: reported to the client right away, no further attempt. Observed: a code forbidden by the protocol (1004 to 1006, 1015 to 2999) is rejected by Netty and leads to a resume; 1014 is passed through as is. | `Gw` L499-502, L509-514 | `ws-diff`: 1000, 4004, 4014, 4022, 4999 |
| VOX-044 | Number of attempts | At most 3 reconnections with no op 4 or op 9 between them. On the next close: give up, whatever the code. Only op 4 and op 9 reset the counter to 0, **not READY**. | `Gw` L471, L486, L493, L503-505, L280, L303 | `voice-diff`: 4015 after each 101, then after READY |
| VOX-045 | Delay between attempts | None: the reconnection starts within the same millisecond, with no increasing wait and no jitter. | `Gw` L486-487 | `voice-diff`: timestamps of the 3 attempts |
| VOX-046 | Reconnection that fails | Closed port, TLS, 10 s timeout or HTTP other than 101: counts as a `1006` close, so a new attempt. When exhausted: `WebSocketClosedEvent` code 1006, `byRemote=false`, `reason` = message of the Java exception. This text depends on Netty and on the system: compare its presence, not its content. | `Gw` L149-163, L447-507 | `ws-diff`: server stopped during playback |
| VOX-047 | During a resume | The client receives nothing. Audio **continues** over UDP with the same key. `connected` is false until the next 101. | `Gw` L471-506, `OpusPoll` L90-93 | `voice-diff`: continuous RTP during a 1 s resume |
| VOX-048 | Close by Lavalink | Close frame `1000`, empty reason, then TCP closed without waiting for a response. Code 1006 is never written on the network. | `Gw` L165-177, `Conn` L79-82 | `voice-diff`: DELETE of the player |

### 1.6 What is reported to the client

Only three callbacks are listened to by Lavalink. They run on the gateway network thread, in message order.

| ID | Function | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| VOX-050 | READY received | An immediate `playerUpdate` (`connected: true`, `ping` 0 or the last known), **before** op 15 and UDP discovery. Happens again on each new successful IDENTIFY, not on a resume. | `Gw` L268, `Ctx` L232-234 | `ws-diff`: connection, then 4006 |
| VOX-051 | Permanent close | `WebSocketClosedEvent` {`guildId`, `code`, `reason`, `byRemote`}, then `playerUpdate`. `reason` is `""` if there is none. | `Ctx` L219-230 | `ws-diff`: 4014 with then without reason |
| VOX-052 | Error | No message to the client. Error-level log: `Koe encountered a voice gateway exception for guild <id>`. | `Ctx` L236-238 | `ws-diff`: invalid JSON, nothing on the client side |
| VOX-053 | Once per connection | A given connection reports only one close: DELETE after a 4014 does not produce a second one. A connection never established (no 101) produces none. | `Gw` L456-469 | `ws-diff`: 4014 then DELETE |
| VOX-054 | Paused Lavalink session | `WebSocketClosedEvent` is queued and replayed when the session resumes. `playerUpdate` messages are **not** queued; one per player is sent after the queue. | `Ctx` L154-194, `Srv` L66-67 | `ws-diff`: 4014 during the pause, then resume |
| VOX-055 | Not exposed | Members present, video streams, SSRC, external address, encryption mode, DAVE version, session loss: never passed to the client or the REST API. | `Ctx` L219-239 | `ws-diff`: no extra message |

---

## 2. Connection seen from the Lavalink client

### 2.1 The `voice` field of PATCH

| ID | Function | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| VOX-060 | Field validation | `token`, `endpoint`, `sessionId` or `channelId` empty or made of spaces, or `channelId` set to `null`: 400 `token, endpoint, sessionId and channelId must be provided in voice state`. **Missing** field, `channelId` included: 400 `Bad Request` (observed). Checked before any modification. | `Rest` L101-106 | `rest-diff`: one empty field at a time, `channelId` missing |
| VOX-061 | When to reconnect | If any one is true: no connection; gateway not open (`connected` false); `endpoint`, `token`, `sessionId` or `channelId` different from the previous one (exact string comparison, except `channelId` compared as a number). | `Rest` L118-126 | `voice-diff`: change each field alone |
| VOX-062 | `voice` identical and open | Nothing: no packet, no event, no wait. | `Rest` L119-126 | `voice-diff`: same PATCH twice |
| VOX-063 | Effect of a change | **The same for all four fields**: complete destruction of the old connection (Close 1000, UDP closed, DAVE destroyed), then a fresh connection: IDENTIFY, never RESUME, new UUID, `seq_ack` at −1, random RTP `seq`, RTP timestamp at 0. There is no "hot" channel change. Observed once in fifteen: Koe also opens a connection that sends RESUME for the already closed session. Koe defect, not to be copied. | `Rest` L127-143, `Conn` L56-90 | `voice-diff`: change `channelId` during playback |
| VOX-064 | Waiting | PATCH blocks until the gateway 101, at most `timeouts.connectTimeoutMs` (3,000 ms, also if the `timeouts` block is missing). It **does not wait for READY, UDP or DAVE**: a 200 does not prove that sound will get through. A rejected token (4004) therefore arrives after the 200. | `Rest` L131-143, `Conn` L65-70 | `rest-diff`: 101 delayed by 2.5 s, then by 3.5 s |
| VOX-064a | Grouped reconnection | Rust limits simultaneous MLS computations to four. A connection waiting on the network takes no slot. The individual GET with `diagnostic=true` distinguishes the gateway, UDP and key availability (JOU-004a). | decision | `operations::burst`, `operations::diagnostic` |
| VOX-065 | Failure | Connection destroyed, 500 `Failed to connect to voice server`. No `WebSocketClosedEvent` for the connection that failed. The rest of the PATCH (pause, volume, track…) **is not applied**. The player itself was created and exists. Code and message observed on the reference. | `Rest` L114, L139-142 | `rest-diff`: closed port, PATCH with `volume`, then GET |
| VOX-066 | Order within PATCH | `voice` first, then `paused`, `userData`, `volume`, `position`, `endTime`, `filters`, and the track last. | `Rest` L116-235 | `voice-diff`: `voice` and track in the same PATCH |
| VOX-067 | Two PATCH requests at once | `voice` is processed one PATCH at a time per player; the second waits for the first, then compares. | `Rest` L117 | `rest-diff`: two simultaneous PATCH requests, a single connection |
| VOX-068 | Non-numeric `channelId` | Observed: 500, `Request processing failed: java.lang.NumberFormatException: For input string: "abc"`. Missing field: 400 `Bad Request`. If another field changed, the old connection is **already destroyed** when the error occurs. Same for VOX-003. | `Rest` L125-138 | `rest-diff`: `channelId` set to `abc` |
| VOX-069 | `voice` in the response | Returned as received (`endpoint` not normalized), including after a close by Discord. Without a connection: `token`, `endpoint`, `sessionId` set to `""`, `channelId` to `null`. After a DELETE then a new track: empty too. | `Util` L91-111 | `rest-diff`: GET before, during, after 4014 |
| VOX-070 | Track without `voice` | An empty connection is created: nothing on the network, the position stays at 0 because nobody reads the frames, and **no** `TrackStuckEvent` (it is only checked when a frame is read). After 60 to 70 s: VOX-099. A `voice` sent in the meantime starts playback. | `Rest` L228-233, `Conn` L45-53, `lavaplayer/main/…/player/DefaultAudioPlayer.java` L208-263 | `ws-diff`: track alone 75 s; then with `voice` at 3 s |
| VOX-071 | User | One Koe client per Lavalink session; `user_id` = `User-Id` header of that session. Two sessions can have the same guild without interfering with each other. | `Srv` L97-130, `Client` L24-56 | `voice-diff`: two sessions, same guild |

### 2.2 `connected` and `ping` at every moment

Read live in each `playerUpdate` and each REST response (`Srv` L66-82, `Util` L91-105).

| ID | Moment | `connected` | `ping` | Evidence |
|---|---|---|---|---|
| VOX-080 | Player without `voice`, or track played without `voice` | `false` | −1 | `rest-diff`: GET after creating the player |
| VOX-081 | PATCH in progress, 101 not yet received | `false` | 0 | `rest-diff`: GET during a slow handshake |
| VOX-082 | From the 101, **before READY**, until the first ACK | `true` | 0 | `ws-diff`: READY and ACK delayed |
| VOX-083 | After an ACK | `true` | last round trip | `ws-diff`: ACK delayed by 150 ms |
| VOX-084 | Resume in progress | `false` | last known | `rest-diff`: GET during a slow resume |
| VOX-085 | Resume done, before the next ACK | `true` | last known | `ws-diff`: 4015 then RESUMED |
| VOX-086 | Permanent close by Discord or resume exhausted | `false` | last known | `ws-diff`: 4014 after an ACK |
| VOX-087 | Connection destroyed by Lavalink | `false` | −1 | `ws-diff`: `endpoint` change |

### 2.3 End of connection

| ID | Function | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| VOX-090 | Deliberate destruction | **Each** destruction of a still-open connection sends the client `WebSocketClosedEvent` {code 1000, reason `""`, byRemote `false`}, then `playerUpdate` {connected `false`, ping −1}. It is emitted before the HTTP response. True for DELETE and for each `voice` change. | `Client` L59-65, `Conn` L74-90, `Ctx` L219-230 | `ws-diff`: DELETE, then `token` change |
| VOX-091 | Full sequence of a `voice` change | 1000; `playerUpdate` false/−1; (101) HTTP response with true/0; (READY) `playerUpdate` true/0. The order between the HTTP response and the last `playerUpdate` is not guaranteed. | `Rest` L127-143, `Ctx` L232-234 | `ws-diff`: `endpoint` change, track playing |
| VOX-092 | DELETE of the player | Player removed; track stopped (`TrackEndEvent`, see `20-media-and-player.md`); then connection destroyed: VOX-090. 204 response, even if the player does not exist. | `Ctx` L131-138, `Rest` L240-244 | `ws-diff`: DELETE during playback, message order |
| VOX-093 | Internal order of destruction | Pacing stopped, Close 1000 and TCP, client event, UDP socket closed, DAVE freed. Packets already queued are still sent: RTP-047. | `Conn` L74-90 | `voice-diff`: DELETE during playback, order of closes |
| VOX-094 | End of Lavalink session | All players are destroyed and each gateway receives Close 1000. The corresponding events are produced but are not sent: the client WebSocket is closed, or its queue dropped. | `Ctx` L154-162, L196-205 | `voice-diff`: client cut off without resume, Close 1000 received |
| VOX-095 | Paused session | Voice connections and playback continue for the whole duration of `timeout`. | `Ctx` L140-146, `Srv` L147-166 | `voice-diff`: client cut off, continuous RTP, resume |
| VOX-096 | After a close by Discord | The connection stays in memory. Pacing and UDP sending **continue** to the old server, the track advances, track events arrive. Only a new `voice` or a DELETE ends it. | `Gw` L447-514, `OpusPoll` L90-134 | `voice-diff`: 4014, then count the packets |
| VOX-097 | Same `voice` after a close by Discord | Since `connected` is false, PATCH reconnects. No second `WebSocketClosedEvent` (VOX-053). | `Rest` L120 | `ws-diff`: 4014, then identical PATCH |
| VOX-098 | PATCH during a Koe resume | `connected` is false at that instant: even an identical `voice` destroys the connection and starts from scratch, with the 1000 event of VOX-090. | `Rest` L120, `Gw` L125-128 | `ws-diff`: identical PATCH during a slow resume |
| VOX-099 | Frames never read | When pacing is not running or is not allowed to read (no `voice`, UDP discovery failed, op 4 never received, DAVE key never ready), lavaplayer stops the track after 60 s without a frame request, checked every 10 s: `TrackEndEvent` reason `cleanup`. A paused player with an established voice connection is not concerned: pacing keeps requesting frames. **Rust difference, work package 24.** As long as pause is requested, the player is kept even when DAVE prevents any playback (PLY-021). | `DefaultAudioPlayer.java` L380-387, `…/player/AudioPlayerLifecycleManager.java` L16, L64-68, `…/DefaultAudioPlayerManager.java` L41 | `ws-diff`: op 4 never sent, wait 75 s |

### 2.4 Reference client: Shoukaku 4.3.0

| ID | Function | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| VOX-100 | What it sends | `voice: {token, endpoint, sessionId, channelId}`. `token` and `endpoint` come as is from `VOICE_SERVER_UPDATE` (so `endpoint` carries the port given by Discord), `sessionId` and `channelId` from `VOICE_STATE_UPDATE`. | `shoukaku-npm/package/dist/index.js` L739-751, L234-243 | `rest-diff`: replay this PATCH |
| VOX-101 | When | On joining the channel (PATCH with `voice` alone), then on **each** `VOICE_SERVER_UPDATE`. A mere `VOICE_STATE_UPDATE` (channel changed, same server) sends nothing. `resume()` and `move()` resend `voice` with the track, position, pause, filters and volume in a single PATCH. | same file L418-456, L506-524, L689-702, L1357-1362 | `rest-diff`: full PATCH on a fresh node |
| VOX-102 | Reaction to the close | `WebSocketClosedEvent` is only re-emitted under the name `closed`. No reconnection, no sorting by code: it is up to the bot to decide. A bot that handles `closed` without looking at the code therefore also reacts to the 1000 closes of VOX-090. | same file L782-784 | `ws-diff`: same event sequence as the reference |
| VOX-103 | What it reads | `state.position` and `state.ping`. Never `state.connected`. | same file L756-761 | `ws-diff`: fields present and typed |

---

## 3. UDP, RTP and transport encryption

### 3.1 Address discovery

| ID | Function | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| RTP-001 | Discovery socket | A new UDP socket per READY, connected to the `ip:port` of READY (packets from another address are discarded by the system). `SO_REUSEADDR`, TOS field `0x18`. The old socket is closed as soon as the new one is started, without waiting for the response. | `Udp` L47-72, `K/internal/NettyBootstrapFactory.java` L18-29, `Gw` L409-439 | `voice-diff`: second READY with another port |
| RTP-002 | Request | 74 bytes: `00 01` (type), `00 46` (length 70), SSRC on 4 big-endian bytes, then 66 zero bytes. | `Hole` L68-75 | `voice-diff`: request bytes |
| RTP-003 | Repetition | Sent on open, then every 1,000 ms as long as there is no response: 10 sends in total (t = 0 to 9 s). | `Hole` L57-81 | `voice-diff`: ignore 3 requests, then respond |
| RTP-004 | Response | Exactly 74 bytes, otherwise ignored. Address: ASCII text from byte 8 up to the first zero. Port: bytes 72-73, big-endian. **Type, length and SSRC are not checked.** Subsequent packets are ignored. | `Hole` L35-55 | `voice-diff`: responses of 73 and 75 bytes, then a good one |
| RTP-005 | Failure | After 10 s: a single log line `Discovery failed.` at debug level. No op 1, no close, no event, no new attempt. The connection stays `connected: true` and silent; the track ends in `cleanup` (VOX-099). | `Hole` L60-64, `Gw` L410 | `ws-diff`: UDP never answered for 75 s |
| RTP-006 | Advertised address | op 1 carries the address and port read from the response, never the local address. No setting allows forcing it. | `Gw` L414-417 | `voice-diff`: response with made-up address and port |
| RTP-007 | **Actual source port** | In udpqueue mode (the default), audio leaves from a **socket other** than the discovery one: the source port of the RTP packets is not the one advertised in op 1. This socket is shared by several guilds and has no TOS. In Netty mode, it is the same socket. | `sender.rs` L48-78, L255-259, `NasPoll` L58 | `voice-diff`: compare discovery port and RTP port |
| RTP-008 | Keepalive | No UDP keepalive packet. When paused, nothing flows over UDP anymore. | `Hole` L57-60, `OpusPoll` L90-134 | `voice-diff`: 30 s pause, no packet |

### 3.2 Choice of encryption

| ID | Function | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| RTP-010 | Known modes | `aead_aes256_gcm_rtpsize`, `aead_aes256_gcm`, `aead_xchacha20_poly1305_rtpsize`, `xsalsa20_poly1305_lite_rtpsize`, `xsalsa20_poly1305_lite`, `xsalsa20_poly1305_suffix`, `xsalsa20_poly1305`, `plain`. Both AES-GCM modes disappear if the runtime does not have this algorithm. | `Crypto/DefaultEncryptionModes.java` L17-38 | `voice-diff`: offer each mode alone |
| RTP-011 | Common rule | Walk the preference list and take the first mode that is offered and known. If none: first known mode **in the server's order**, including deprecated modes and `plain` (unencrypted audio). | `Crypto/CipherPolicies.java` L24-43 | `voice-diff`: offer `["plain"]`, then unknown mode + suffix |
| RTP-012 | `HEURISTIC` (default) | Preference: AES-GCM rtpsize then XChaCha20 rtpsize if the JVM reports AES instructions (`UseAES` flag), the reverse order otherwise. In Rust: test for the presence of hardware AES. | `Crypto/CipherPolicies.java` L45-49, `K/internal/util/AesAcceleration.java` L24-51 | `voice-diff`: real offer, mode chosen in op 1 |
| RTP-013 | Other policies | `SERVER_ORDER`: server order. `PREFERRING`: `ciphers` list, then server order. `BENCHMARK`: measures at startup all known modes except `plain`, on 160 bytes, and prefers the fastest (so it can choose a deprecated mode if it is offered). | `K/experimental/crypto/CipherPreferencePolicy.java`, `…/CipherBenchmark.java` L25-109 | `voice-diff`: one offer, four policies |
| RTP-014 | No common mode | Exception during READY: VOX-033 (Close 4000, then RESUME). If the server accepts the resume, the connection stays open and silent. | `Crypto/EncryptionMode.java` L50-63 | `voice-diff`: offer `["unknown"]`, then RESUMED |
| RTP-015 | op 4 | The mode applied is the one **from op 4**, even if it differs from the one requested, provided it is known. `secret_key`: list of 32 integers; any other size is rejected (except `plain`). Unknown mode, key missing or of the wrong size: VOX-033. Unknown `audio_codec`: just a warning, sending continues. The other fields are ignored, except `dave_protocol_version` (DAVE-003). | `Udp` L82-115, `Crypto/EncryptionMode.java` L21-26 | `voice-diff`: different mode, 31-byte key |

### 3.3 Packet construction

A packet = 12-byte RTP header, then the frame (already passed through DAVE if it is active), encrypted by the transport mode.

| ID | Function | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| RTP-020 | Header | `80 78` (version 2, no padding, extension, CSRC or marker; type 120), u16 sequence, u32 timestamp, u32 SSRC, all big-endian. | `K/internal/util/RTPHeaderWriter.java`, `K/codec/OpusCodecInfo.java` L11 | `voice-diff`: first 12 bytes |
| RTP-021 | Sequence | Drawn at random over 16 bits at each READY, **incremented before** the first packet, 65535 followed by 0. Kept across a resume. A packet dropped by DAVE does not consume one. | `Udp` L55-56, L172, L216-224 | `voice-diff`: continuity over 70,000 accelerated packets |
| RTP-022 | Timestamp | **Starts at 0**, not at random. +960 per frame sent, silences included. Does not advance when nothing is sent: on resume, it restarts just after the last one, with no gap. Kept after a resume and a new IDENTIFY; reset to 0 at each `voice` change. | `OpusPoll` L15, L20, L123-124, L152-153 | `voice-diff`: 5 s pause, then `token` change |
| RTP-023 | SSRC | The one from the last READY, for audio, op 5 and op 12. | `Gw` L261, `Udp` L47-57 | `voice-diff`: new IDENTIFY with another SSRC |
| RTP-024 | AEAD nonce | 32-bit counter. Start: drawn between 1 and 418 inclusive at each op 4, +1 per packet, wraps at 2³². Nonce = counter on 4 **little-endian** bytes, followed by zeros (12 bytes for AES-GCM, 24 for XChaCha20). | `Crypto/AEADAES256GCMEncryptionMode.java` L22-42, `Crypto/AEADXChaCha20Poly1305RTPSizeEncryptionMode.java` L16-36 | `voice-diff`: first nonces, then second op 4 |
| RTP-025 | AEAD, layout | `header(12) ‖ ciphertext(N) ‖ tag(16) ‖ counter(4, little-endian)`: N + 32 bytes. AAD = the 12 header bytes. Same layout for `aead_aes256_gcm_rtpsize`, `aead_aes256_gcm` and `aead_xchacha20_poly1305_rtpsize`, since Koe sends no extension in audio. | same files, L44-72 and L38-53 | `unit`: RTP-033 vectors |
| RTP-026 | Algorithms | AES-256-GCM with a 16-byte tag; standard XChaCha20-Poly1305 with a 24-byte nonce. No Discord-specific variant. | `Crypto/XChaCha20Poly1305.java` L36-65 | `unit`: RTP-033 vectors |
| RTP-027 | `xsalsa20_poly1305` | Nonce = RTP header + 12 zeros. `header ‖ tag ‖ ciphertext`. | `Crypto/XSalsa20Poly1305EncryptionMode.java` L13-29 | `unit`: RTP-033 vectors |
| RTP-028 | `…_lite` and `…_lite_rtpsize` | 32-bit counter that starts at `0x80000000`, little-endian, followed by 20 zeros. `header ‖ tag ‖ ciphertext ‖ counter(4)`. Identical to each other in audio. | `Crypto/XSalsa20Poly1305LiteEncryptionMode.java` L12-44 | `unit`: RTP-033 vectors |
| RTP-029 | `…_suffix` | 24 random nonce bytes. `header ‖ tag ‖ ciphertext ‖ nonce(24)`. | `Crypto/XSalsa20Poly1305SuffixEncryptionMode.java` L25-41 | `unit`: RTP-033 vectors |
| RTP-030 | `plain` | `header ‖ frame`. Key not checked. To be reserved for testing: recommended difference, accept it only as an option. | `Crypto/PlainEncryptionMode.java` | `voice-diff`: offer `["plain"]` alone |
| RTP-031 | Impossible packet | No key yet, DAVE failure or encryption failure: frame silently lost (debug log), with no retry. The timestamp advances anyway. | `Udp` L130-201, `OpusPoll` L123-124 | `voice-diff`: frames between READY and op 4 (RTP-058) |
| RTP-032 | Frame size | Opus frame of at most 1,568 bytes. With DAVE: +12 bytes and more (DAVE-063). The whole fits within the udpqueue limit of 4,096 bytes. | `lavaplayer/…/OpusAudioDataFormat.java` L28, `NasPool` L14 | `unit`: maximum frame encrypted |
| RTP-033 | Reusable vectors | `koe/core/src/test/resources/moe/kyokobot/koe/internal/crypto/encryption-mode-vectors.txt`: 8 packets per mode. Key `A0 A1 … BF`; SSRC `DEADBEEF`; sequence `FFFE + i`; timestamp `01020304 + 960·i`; sizes 200, 3, 1, 57, 200, 16, 2, 120; byte `j` of frame `i` = `(37·i + 11·j + 1) mod 256`; initial counter `FFFFFFFD`. The `suffix` vectors depend on the Java generator: decrypt them instead of recomputing them. | `koe/…/EncryptionModeOracleTest.java` L33-49, L253-289 | `unit`: 7 modes byte for byte, `suffix` decrypted |

---

## 4. Audio sending

### 4.1 Pacing

A 20 ms loop per connection requests frames from the player. In udpqueue mode, it fills a queue; a native thread drains this queue every 20 ms. In Netty mode, it sends directly.

| ID | Function | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| RTP-040 | Startup | The loop starts at op 4, first request 20 ms later. A subsequent op 4 does not restart it. It only stops when the connection is destroyed. | `Udp` L113, `Conn` L179-194, `Poll` L31-41 | `voice-diff`: delay between op 4 and first packet |
| RTP-041 | Loop lag | Fixed deadlines (start + 20 ms × n). Less than 80 ms behind: passes chained without waiting until caught up. From 80 ms on: one immediate pass, then restart from the current time. | `Poll` L51-79 | `unit`: simulated clock, delays of 60 and 100 ms |
| RTP-042 | One pass | As long as the queue has room (1 frame in Netty mode): 1. UDP socket present and DAVE key ready, otherwise stop; 2. silence left to send, send it and continue; 3. request a frame from the player; 4. no frame while the previous one existed: 5 silences, the first one leaves right away; 5. no frame: stop; 6. otherwise send it. | `OpusPoll` L62-134 | `unit`: frame/empty sequences, expected output |
| RTP-043 | udpqueue: filling | Capacity = `bufferDurationMs / 20`, integer division (400 gives 20). The first pass therefore requests **up to 20 frames at once**, then about one per pass. Packets are numbered and encrypted when queued, not when sent. | `NasPool` L20-36, `NasPoll` L28-62, `sender.rs` L137-143 | `voice-diff`: delay between pause and last packet, about 400 ms |
| RTP-044 | udpqueue: emission | New queue: first packet immediately. Then one packet every 20 ms, deadline computed from the previous one (no drift). | `sender.rs` L20-28, L145-161, L261-300 | `voice-diff`: gaps between 3,000 packets |
| RTP-045 | udpqueue: lag | Send less than 40 ms late: next deadline unchanged (catch-up). 40 ms or more: next deadline = now + 20 ms, no burst. | `sender.rs` L286-299 | `unit`: simulated clock, delays of 30 and 50 ms |
| RTP-046 | udpqueue: distribution | One thread and one pair of sockets (IPv4, and IPv6 if possible) per available processor. Each voice connection gets a queue, assigned round-robin. New queue if the server address changes. The old one drains on its own. | `NasPool` L20-63, `NasPoll` L20-26, L51-58, `sender.rs` L48-65 | `voice-diff`: new READY with another address |
| RTP-047 | udpqueue: never flushed | Koe never cancels a queue. After pause, stop, seek, track change, `voice` change or DELETE, packets already queued are still sent: up to 400 ms (`bufferDurationMs`), even to a server that was just left. | `sender.rs` L127-129, L219-253, `NasPoll` (no deletion call) | `voice-diff`: DELETE during playback, count the late packets |
| RTP-048 | Netty mode | `bufferDurationMs` ≤ 0, unrecognized system or missing library: one frame per pass, sent by the discovery socket. No send buffer. | `K/poller/netty/NettyOpusFramePoller.java`, `Udp` L117-128 | `voice-diff`: `bufferDurationMs: 0`, same scenario |
| RTP-049 | UDP send error | Ignored: one line on standard error in udpqueue mode, nothing in Netty mode. Playback continues. | `sender.rs` L280-284 | `voice-diff`: server UDP port closed |

### 4.2 Speaking, silence, pause

| ID | Function | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| RTP-050 | op 5 at the start | `speaking: 1` just **after** queuing the first packet, on the transition from "silence" to "audio". It travels over TCP while audio goes over UDP: arrival order is not guaranteed. | `OpusPoll` L117-127, L161-171 | `voice-diff`: first frame, op 5 and RTP timestamps |
| RTP-051 | op 5 repeated | If speaking at that instant: resent on each op 4 and each op 12 received. Deliberate workaround: without it, newcomers do not hear the bot. | `OpusPoll` L173-189, `koe/DISCORD_VOICE_QUIRKS.md` L6-21 | `voice-diff`: op 12 during playback, then while paused |
| RTP-052 | op 5 at the end | **Never** `speaking: 0` at the end of audio (Koe's choice: clients would cut off the end). The only `speaking: 0` is the one that follows op 1. | `OpusPoll` L165-169, `Opts` L72, `GwV5` L71-73 | `voice-diff`: end of track, 5 s of observation |
| RTP-053 | Silence | 5 `F8 FF FE` frames as soon as the player has nothing left to give: pause, end of track, stop, empty buffer. Normal RTP packets (sequence, timestamp, transport encryption), never encrypted by DAVE. | `OpusPoll` L16, L100-112, L145-159 | `voice-diff`: pause, then end of track |
| RTP-054 | Empty player | After the 5 silences: no more packets. The player is asked again on each 20 ms pass. Nothing before the first track (neither silence nor op 5). | `OpusPoll` L104-115 | `voice-diff`: connection without a track for 5 s |
| RTP-055 | Single-frame gap | Costs 5 silences: during that time the player is not polled, its next frame leaves 100 ms later. Then op 5 is resent. | `OpusPoll` L100-112 | `unit`: frame, empty, frame |
| RTP-056 | Pause | The player answers "nothing" right away. What follows on the network: end of the queue (≤ 400 ms), 5 silences, nothing more. No message to the voice server. | `lavaplayer/…/DefaultAudioPlayer.java` L208-217, `LPlayer` L95-97 | `voice-diff`: pause during playback, full sequence |
| RTP-057 | Resume after pause | On the next pass: frames without waiting, sequence and timestamp continuous, op 5 `speaking: 1` resent. | `OpusPoll` L117-127 | `voice-diff`: 5 s pause, resume |
| RTP-058 | New IDENTIFY during playback | Between READY and op 4, the new socket has no key: frames are **taken from the player and lost**. In udpqueue mode the queue drains without filling up, so the loop takes more and more of them per pass (1, 2, 3… 20): about 1.1 s of music skipped for 200 ms of waiting. Koe defect, not to be copied: wait for the key, as is done for DAVE. | `Udp` L130-133, `NasPoll` L28-49, `OpusPoll` L117-126 | `voice-diff`: 4006 during playback, op 4 delayed by 200 ms |
| RTP-059 | Expected DAVE key | If op 4 announces DAVE, nothing is taken from the player and **nothing is sent, not even a silence**, as long as the sender key is missing. The track does not advance, then starts from the beginning. Beyond 60 s: VOX-099. | `OpusPoll` L90-93, L136-143, `Dave` L115-131 | `voice-diff`: op 29 delayed by 5 s |
| RTP-060 | Losses (`frameStats`) | One "loss" per request left without a frame, one "send" per frame taken from the player (even if the packet is then lost). Counted per calendar minute. Expected: 3,000 per minute. The **first** request without a frame is followed by 5 silences during which nothing is counted; the following ones count one loss per 20 ms pass. | `LPlayer` L134-144, `Loss` L26-103 | `ws-diff`: `stats` after 2 min, then with gaps |
| RTP-061 | Players counted in `frameStats` | Players of the session that have a track, are not paused, and have been playing since before the start of the previous calendar minute without an interruption of more than 100 ms (pause or gap between two tracks): it therefore takes 1 to 2 minutes of continuous playback. `sent` and `nulled` = integer average per player over the last completed minute; `deficit` = (3,000 × players − sends − losses) / players, can be negative. No player retained: `frameStats` is `null`. The counters only change minute on the next frame request. | `Loss` L55-94, `L/io/StatsCollector.kt` L161-186 | `ws-diff`: 1, 2 and 3 min of playback, pause in the middle |

---

## 5. Reception

| ID | Function | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| RTP-070 | Received UDP packets | All thrown away without being read, once discovery is over. No RTCP, no statistics, no decryption, no Opus decoding. In udpqueue mode, what comes back on the actual audio port is never read. | `K/internal/handler/RTCPHandler.java`, `Udp` L252-259 | `voice-diff`: flood the bot, nothing changes |
| RTP-071 | Silence request | Lavalink declares itself deaf to the voice server with op 15 `any: 0` (VOX-014), so as not to receive the others' audio. This is the only thing related to reception. | `KoeCfg` L44, `Conn` L65-70 | `voice-diff`: `any` is 0 from the first op 15 |
| RTP-072 | DAVE in reception | The keys of the other members are computed then thrown away. No decryptor is created. Nothing observable: do not write it. | `Dave` L94-97, L324-332 | `voice-diff`: a DAVE member speaks, nothing changes |

---

## 6. DAVE (end-to-end encryption)

Two layers. **Java** (`Dave`, `GwV8`) holds the state machine: which message triggers what, and when the sender key changes. **C++** (libdave and mlspp, embedded in libdave-jvm) does the MLS and encrypts the frames. The MLS group carries the voice channel number. The Discord server is an "external sender" in it: only it proposes additions and removals; a member validates them with a commit.

Additional abbreviations: `Sess` = `D/mls/session.cpp`, `Enc` = `D/encryptor.cpp`, `mlspp/` = `libdave-jvm/natives/mlspp/`. `<V>` = vector preceded by its length (QUIC-style variable-length integer, shortest form). `‖` = concatenated.

### 6.1 Negotiation and lifetime

| ID | Function | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| DAVE-001 | Announced version | `max_dave_protocol_version: 1` in each IDENTIFY (libdave constant). 0 if the native library could not be loaded: op 21, 22, 24 and binary frames are then ignored (their `seq` counts) and audio is sent without DAVE, whatever op 4 says. No Lavalink setting disables DAVE. | `D/version.cpp`, `GwV8` L36-47, L118-125, `Opts` L73 | `voice-diff`: first connection |
| DAVE-002 | Lifetime | One DAVE manager per connection. It **survives** resumes and new IDENTIFY messages: recognized members, external sender and pending transitions are kept. It is only recreated when Lavalink changes `voice`. | `Conn` L326-345, `Dave` L44-52 | `voice-diff`: 4006, then group with a member who left in the meantime |
| DAVE-003 | op 4 | Reads `d.dave_protocol_version` (0 if missing, no cap at 1). In all cases the sender key is thrown away. **Version > 0**: MLS session reinitialized on the channel number, **op 26 sent immediately**, and nothing more goes out over UDP as long as the key is missing (RTP-059). **Version 0**: session cleared, unencrypted audio (in the DAVE sense) right away, no message sent. | `GwV8` L178-182, `Dave` L170-181, L292-303 | `voice-diff`: op 4 version 0, 1, missing field |
| DAVE-004 | Recognized members | All `user_ids` from op 11 received since the connection was created, minus the `user_id` from op 13, plus the bot itself. Used to reject a stranger (DAVE-055, DAVE-059). **Never cleared** by a new IDENTIFY. | `Dave` L72-113, L433-442 | `voice-diff`: addition of an unannounced user |
| DAVE-005 | MLS failure | Warning log `MLS Failure - Source: {}, Reason: {}`. No client event, no close. The useful `Reason` texts are quoted below. | `Dave` L413-415 | `ws-diff`: invalid commit, nothing on the client side |
| DAVE-006 | Not exposed | Verification code between two members, epoch authenticator, current DAVE version: libdave can compute them, but neither Koe nor Lavalink asks for them and the client cannot get them. Do not write them. | `Sess` L103-111, L744-826; no call in `koe/` or `lavalink/` | `ws-diff`: no extra field |

### 6.2 Messages: exact layout

Binary frames received: `seq(u16 big-endian) ‖ op(u8) ‖ payload`. Binary frames sent: `op(u8) ‖ payload`, **without `seq`**. The rest is JSON.

| ID | Function | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| DAVE-010 | op 21, received, JSON | Announcement of a version change: `{"op":21,"seq":n,"d":{"transition_id":t,"protocol_version":v}}`. | `GwV8` L70-81 | `voice-diff`: switch to 0, then to 1 |
| DAVE-011 | op 22, received, JSON | Execution: `{"op":22,"seq":n,"d":{"transition_id":t}}`. | `GwV8` L82-92 | `voice-diff`: after op 23 |
| DAVE-012 | op 23, **sent**, JSON | "Ready": `{"op":23,"d":{"transition_id":t}}`. If it is received, it is only logged. | `GwV8` L93-98, L215-219 | `voice-diff`: after op 21, 29 and 30 |
| DAVE-013 | op 24, received, JSON | Epoch preparation: `{"op":24,"seq":n,"d":{"epoch":e,"protocol_version":v}}`. | `GwV8` L99-110 | `voice-diff`: epoch 1, then 2 |
| DAVE-014 | op 25 (`19`), received, binary | External sender: `signature key<V> ‖ 00 01 ‖ identity<V>`. Uncompressed P-256 key: `40 41 04 …` (65 bytes). | `GwV8` L137-145, `mlspp/include/mls/messages.h` L30-36 | `voice-diff`: group start |
| DAVE-015 | op 26 (`1A`), **sent**, binary | **Bare** KeyPackage (no MLSMessage header): DAVE-054. | `GwV8` L199-202, `Sess` L704-721 | `voice-diff`: read by a third-party MLS library |
| DAVE-016 | op 27 (`1B`), received, binary | Proposals. First byte `00`: additions, followed by a list<V> of MLSMessage. First byte `01`: revocations, followed by a list<V> of references<V>. Other first byte: rejected. | `GwV8` L150-157, `Sess` L159-200, `mlspp/lib/tls_syntax/src/tls_syntax.cpp` L74-85 | `voice-diff`: addition, then revocation |
| DAVE-017 | op 28 (`1C`), **sent**, binary | `MLSMessage(commit)`, followed by the **bare Welcome** if there is at least one addition. The commit starts with `00 01 00 01`, the Welcome with its suite `00 02`: it has no MLSMessage header. | `GwV8` L204-207, `Sess` L238-248, `mlspp/include/mls/messages.h` L230-249 | `voice-diff`: split and accepted by the second member |
| DAVE-018 | op 29 (`1D`), received, binary | Retained commit: `transition_id(u16 big-endian) ‖ MLSMessage(commit)`. | `GwV8` L162-170 | `voice-diff`: commit from the bot, then from another |
| DAVE-019 | op 30 (`1E`), received, binary | Welcome: `transition_id(u16 big-endian) ‖ bare Welcome`. | `GwV8` L128-136 | `voice-diff`: bot added by another member |
| DAVE-020 | op 31, **sent**, JSON | Commit or welcome rejected: `{"op":31,"d":{"transition_id":t}}`, with the number received. | `GwV8` L209-213 | `voice-diff`: altered commit |
| DAVE-021 | Other binary opcodes | Log, nothing else. Their `seq` counts. | `GwV8` L171-174 | `voice-diff`: binary op 200, then heartbeat |

### 6.3 State machine (Java)

General rule: a message prepares a transition; **op 22 applies it**. Number 0 is separate: immediate effect, never an op 23.

| ID | Function | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| DAVE-030 | op 21, number ≠ 0 | Stores `number → version`, sends op 23 immediately. Audio does not change until op 22. The same number received twice: the last version wins. | `Dave` L183-194, L343-365 | `voice-diff`: op 22 delayed by 2 s, frames decrypted |
| DAVE-031 | op 21, number 0 | Immediate effect, no op 23. Version 0: unencrypted audio, but the MLS group is **kept**. Version > 0: key recomputed from the current group; no group: silence until a key. | `Dave` L183-194, L358-364 | `voice-diff`: number 0, versions 0 then 1 |
| DAVE-032 | op 21 to 0, bot listed in op 11 | Koe defect: if the bot identifier appears in the `user_ids` of op 11, the switch to unencrypted happens **as of op 21**, without waiting for op 22. Not to be copied: wait for op 22. Whether Discord sends this identifier or not: NOT CHECKED. | `Dave` L343-347, L324-332 | `voice-diff`: op 11 with and without the bot |
| DAVE-033 | op 22 | Known number: applies its version, then forgets it. Unknown number ≠ 0: ignored. Number 0: always executed, with the current version. | `Dave` L196-204, L367-382 | `voice-diff`: unknown number, nothing changes |
| DAVE-034 | Effect of op 22, version > 0 | New key computed from the MLS group **as it is at that instant**, nonce restarted at 1. If the commit of the next transition is already processed, that one's key is taken, ahead of time. No group: silence until a key. | `Dave` L380, L334-341, L444-457, `Sess` L723-742 | `voice-diff`: op 29 (#6) received before op 22 (#5) |
| DAVE-035 | Effect of op 22, version 0 | MLS group and list of encrypted members forgotten, unencrypted audio right away. The external sender stays known. | `Dave` L375-378, `Sess` L80-91 | `voice-diff`: back to version 0, then to 1 |
| DAVE-036 | op 22 #0 repeated | Koe defect: the same key is reinstalled and the nonce restarts at 1, so **the same nonces are used again with the same key**. AES-GCM security flaw. Not to be copied: keep the counter as long as the base secret is identical (which libdave v1.3.0 does). | `Dave` L367-382, `Enc` L28-35 | `voice-diff`: two op 22 #0, no repeated nonce |
| DAVE-037 | op 24, epoch 1 | New group: MLS session reinitialized with the announced version, then op 26. Audio **continues** as before (unencrypted or old key) until the next transition. | `Dave` L206-218, L317-322 | `voice-diff`: switch from 0 to 1 during playback |
| DAVE-038 | op 24, other epoch | Nothing at all. | `Dave` L206-218 | `voice-diff`: epoch 2, no outgoing message |
| DAVE-039 | op 25 | Given to libdave (DAVE-053). No response. | `Dave` L220-228 | `voice-diff`: no outgoing message |
| DAVE-040 | op 27 | Proposals accepted: op 28. Rejected: **nothing**, neither op 28 nor op 31, only the DAVE-005 warning. | `Dave` L230-243 | `voice-diff`: valid addition, then unknown |
| DAVE-041 | op 29 accepted | Transition prepared; op 23 if the number ≠ 0, key applied right away if it is 0. | `Dave` L245-267 | `voice-diff`: numbers 0 and 5 |
| DAVE-042 | op 29 rejected | op 31 with the number received, MLS session reinitialized (same version), op 26. In that order. Audio continues with the **old** key, if there was one. | `Dave` L252-256, L292-297 | `voice-diff`: altered commit during playback, then new group |
| DAVE-043 | op 29 ignored | Commit received while there is neither a group nor proposals: nothing is sent. | `Dave` L250, `Sess` L338-346 | `voice-diff`: commit before op 27 |
| DAVE-044 | op 30 accepted | Like DAVE-041. | `Dave` L281-286 | `voice-diff`: welcome, numbers 0 and 7 |
| DAVE-045 | op 30 rejected | op 31, then op 26: same leaf and same leaf keys, new init key. **No** session reinitialization. In ours, `davey` keeps the signature key and renews the leaf's HPKE key; S24 checks that sound comes back. | `Dave` L273-279, `Sess` L641-665 | `voice-diff`: altered welcome |
| DAVE-046 | Duplicate op 30 | Welcome received while the bot is already in the group: rejected, op 31, then an **empty** op 26 (the byte `1A` alone). Audio continues. Koe defect; do not send an empty op 26. | `Dave` L275-279, `Sess` L425-444, L641-645, L704-713 | `voice-diff`: same op 30 sent twice |
| DAVE-047 | Already encrypted queue | Frames are encrypted when queued. In udpqueue mode, up to 400 ms of frames under the old key (or unencrypted) are still sent **after** op 22. The libdave decryptor, on the listeners' side, keeps the old key for 10 s. | `Udp` L170-201, RTP-043, `D/common.h` L38 | `voice-diff`: op 22 during playback, next 25 frames |
| DAVE-048 | Duration of the switch to unencrypted | On the sender side, none: the change is immediate in both directions. The 10 s delay of libdave only concerns decryption, which Lavalink does not use. | `Dave` L444-457, `D/common.h` L38 | `voice-diff`: first frame after op 22 |
| DAVE-049 | Bot alone in the channel | No specific handling in Koe or libdave: without op 21, 22, 27, 29 or 30 from the server, the key never arrives and the bot stays silent (RTP-059). When the last listener leaves, the DAVE protocol ("Sole member reset") provides for op 24 epoch 1, then op 21 #0: the old key is thrown away, nothing more is read or sent, and the track ends in `cleanup` after 60 to 70 s (VOX-099). If a listener comes back before that, Lavalink resumes the same track where it was; after that, it is over. **Rust difference.** After 2 s without a key and without any other member announced (op 11, op 13), the track advances without sending anything, hence without `cleanup`, and a returning listener finds it where it should be. If a member is present and the key is missing, nothing changes: `cleanup`, which signals broken voice. | `Dave` L129-131, `Sess` L723-728 | `voice-diff`: S34, S35 |

### 6.4 MLS group (C++)

| ID | Function | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| DAVE-050 | Suite | MLS 1.0 (RFC 9420), suite `0x0002`: P-256, AES-128-GCM, SHA-256. Same parameters for every DAVE version. No GREASE values. | `D/mls/parameters.cpp` L7-12, `libdave-jvm/natives/CMakeLists.txt` L83 | `voice-diff`: decoded KeyPackage |
| DAVE-051 | Identities | Group = channel number, 8 **big-endian** bytes. Member = `basic` credential whose identity is the user identifier, 8 **big-endian** bytes. | `Sess` L68, `D/mls/user_credential.cpp` L11-19 | `voice-diff`: decoded KeyPackage |
| DAVE-052 | Initialization | Forgets group, proposals and keys in progress. New signature key, new leaf HPKE key. **The bot's signature key changes at each initialization** (op 4, op 24 epoch 1, rejected op 29): nothing is kept on disk. The external sender does stay. | `Sess` L56-91, L586-639, `libdave-jvm/natives/src/main/cpp/bind_session.cpp` L204-212 | `voice-diff`: two KeyPackage, different keys |
| DAVE-053 | External sender | Stored. As soon as the channel number **and** the sender are known, a provisional group is created with the bot alone, epoch 0, `external_senders` (5) extension with one entry. Both orders op 4 / op 25 work on a fresh connection. If the bot is already in a group: rejected (`Cannot set external sender after joining/creating an MLS group`), the old one stays. Consequence: after a new IDENTIFY, an op 25 arriving **before** op 4 is lost. Not to be copied: a fresh DAVE state on each IDENTIFY. | `Sess` L72-77, L113-137, L667-702 | `voice-diff`: 4006, then op 25 before op 4 |
| DAVE-054 | KeyPackage | `0001 ‖ 0002 ‖ init key<V> ‖ leaf HPKE key<V> ‖ signature key<V> ‖ 0001 ‖ 08 ‖ user(8) ‖ 02 0001 ‖ 02 0002 ‖ 00 ‖ 00 ‖ 02 0001 ‖ 01 ‖ 00×8 ‖ FF×8 ‖ 00 ‖ signature<V> ‖ 00 ‖ signature<V>`. Keys are 65 uncompressed bytes. Validity from 0 to 2⁶⁴−1. Capabilities: version 1, suite 2, no extension, no proposal, credential 1. ECDSA P-256/SHA-256 signatures in DER (`30 …`, variable length), not fixed 64 bytes. New initialization key on each op 26. | `Sess` L624-657, `D/mls/parameters.cpp` L29-42, `mlspp/include/mls/core_types.h` L124-138, L244-250, L330-335, `mlspp/src/core_types.cpp` L57-104, `mlspp/lib/hpke/src/group.cpp` L124-149, `mlspp/lib/hpke/test/signature.cpp` L110-122 | `voice-diff`: fixed bytes compared, signatures verified |
| DAVE-055 | Added proposals | Each one must be: a PublicMessage, of the current epoch, a proposal, signed by the external sender, of type add (of a recognized member) or remove. Otherwise the whole batch is rejected. Texts: `Got proposal without MLS state`, `Invalid proposal wire format`, `Proposal epoch mismatch`, `Unexpected proposal sender type`, `Unexpected user ID in add proposal`, `Unexpected proposal type`. | `Sess` L139-148, L197-220, L280-331 | `voice-diff`: one faulty batch per text |
| DAVE-056 | Revocation | Removes the cited proposals, then replays the remaining ones. Unknown reference: `Unrecognized proposal revocation`, nothing is sent. | `Sess` L168-196 | `voice-diff`: known revocation, then unknown |
| DAVE-057 | Produced commit | After **each** accepted op 27: one commit of all queued proposals, by reference, as a PublicMessage. Ratchet tree included in the Welcome. No update path (`path`) if there are only adds; a path if there is a remove or if the queue is empty. The new state is kept aside, not applied. A queue that is empty after revocation still produces a commit (see DAVE-071). | `Sess` L222-255, `mlspp/src/state.cpp` L2217-2233 | `voice-diff`: the second member applies the commit |
| DAVE-058 | Received commit | Three cases. The bot produced it: its state kept aside becomes the group. Another member produced it: applied on the queued proposals. No group yet and commit different from the **last** produced one: `Unexpected commit before welcome`. Other rejections: `ProcessCommit called without queued proposals`, `MLS commit message was for unexpected group`, `Commit epoch mismatch`, `Unexpected commit sender type`, `Unexpected non-ref proposal`. | `Sess` L333-419, `mlspp/src/state.cpp` L945-958 | `voice-diff`: commit from the bot, from another, wrong epoch |
| DAVE-059 | Received welcome | Requires an op 26 already sent and a known external sender. Checks: group number, exactly one external sender, identical to the one of op 25, **all** members recognized (DAVE-004). Texts: `Missing join key package`, `Missing external sender`, `Unexpected group ID in Welcome`, `Welcome message lists unexpected external sender`, `Welcome message lists unrecognized user ID`. | `Sess` L421-483, L540-584 | `voice-diff`: welcome with an unannounced member |

### 6.5 Sender key and frame

| ID | Function | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| DAVE-060 | Base secret | MLS exporter of the group: label `Discord Secure Frames v0`, context = bot identifier on 8 **little-endian** bytes (the reverse of DAVE-051), 16 bytes. That is `ExpandWithLabel(DeriveSecret(exporter_secret, label), "exported", SHA-256(context), 16)`. | `Sess` L730-741, `mlspp/src/key_schedule.cpp` L423-431 | `voice-diff`: the second member decrypts |
| DAVE-061 | Ratchet | Generation `g` from 0. `key = ExpandWithLabel(secret, "key", g, 16)`; `next secret = ExpandWithLabel(secret, "secret", g, 32)`; `g` as big-endian u32; label prefix `MLS 1.0 `. The first secret is **16 bytes**, the following ones 32: an HKDF function that requires a key of at least 32 bytes will reject it. | `mlspp/src/key_schedule.cpp` L22-70, `mlspp/src/crypto.cpp` L167-201 | `unit`: generations 0 to 2 against libdave |
| DAVE-062 | Nonce | 32-bit counter, **first send = 1**, +1 per encrypted frame. 12-byte AES nonce = 8 zeros ‖ little-endian counter. Generation = counter >> 24 (a new key every 16,777,216 frames, i.e. 93 h of continuous audio); beyond 255 it keeps rising in steps of 256. | `Enc` L123-127, L278-296, `D/cryptor_manager.cpp` L15-22 | `unit`: counters FFFFFF, 1000000, FFFFFFFF |
| DAVE-063 | Encrypted frame | `ciphertext(N) ‖ tag(8) ‖ LEB128 counter(1 to 5) ‖ size(1) ‖ FA FA`. AES-128-GCM, tag truncated to 8 bytes, empty AAD. Size = 11 + counter bytes. Overhead: 12 bytes up to counter 127 (size byte `0C`), 13 up to 16,383, 14 after that, 16 at most. No part of the Opus frame is left in cleartext. | `Enc` L77-198, `D/common.h` L21-44 | `voice-diff`: the second member decrypts 20,000 frames |
| DAVE-064 | Silence | The 3-byte frame `F8 FF FE` is never encrypted or followed by DAVE bytes, and does not consume a counter. Caution: the silence produced by lavaplayer, `FC FF FE`, **is** encrypted. | `Dave` L141-153 | `voice-diff`: pause under DAVE, 5 frames of 3 bytes |
| DAVE-065 | Cleartext | Version 0: frame copied without adding anything. | `Enc` L56-63 | `voice-diff`: op 4 version 0 |
| DAVE-066 | Key missing at encryption | If a frame reaches the encryptor while the key is missing (race case), it is replaced with `F8 FF FE`. In normal operation RTP-059 prevents it. | `Dave` L155-161 | `unit`: encrypt during the wait |

### 6.6 Embedded libdave and libdave v1.3.0

File-by-file comparison: MLS suite, identities, exporter, ratchet, nonce and frame are identical. **The wire format is therefore the same.** The differences concern robustness. Advice: follow v1.3.0 for all these lines; they are deliberate differences from Lavalink, to be approved.

| ID | Function | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| DAVE-070 | Rejected proposal batch | Embedded: the already-read proposals of the batch stay queued. v1.3.0: nothing is retained. | `Sess` L201-219; `libdave/cpp/src/mls/session.cpp` L168-260 | `voice-diff`: good + bad batch, then op 29 |
| DAVE-071 | Empty proposal queue | Everything revoked, or op 27 without a proposal. Embedded: op 28 with an empty commit. v1.3.0: no op 28. | same files | `voice-diff`: revoke the only proposal, then op 27 `00 00` |
| DAVE-072 | Several commits produced in one epoch | Embedded: only the last one is known. If the server retains an earlier commit from the bot: rejection (no group yet) or, worse, **wrong state adopted without an error** (group already formed), and nobody can decrypt the bot anymore. v1.3.0: 16 commits kept, the right one is found. | `Sess` L242-251, L352-366; `libdave/cpp/src/mls/session.cpp` (`kMaxRetainedOutboundCommits`) | `voice-diff`: two op 27, then op 29 with the first commit |
| DAVE-073 | Commit check | v1.3.0 additionally requires that the commit cites exactly the queued proposals, without duplicates, and does not change the identity of its author. | `libdave/cpp/src/mls/session.cpp`, `ProcessCommit` | `unit`: partial commit |
| DAVE-074 | Identical repeated op 25 | Embedded: the provisional group is recreated, but the queued proposals stay attached to the old one. v1.3.0: ignored. | `Sess` L123-128 | `voice-diff`: op 25 twice, then op 27 |
| DAVE-075 | Reinstalling the same key | See DAVE-036. v1.3.0 keeps the nonce sequence. | `libdave/cpp/src/encryptor.cpp`, `SetKeyRatchet` | `unit`: same secret installed twice |
| DAVE-076 | Test cases to take over | `libdave/cpp/test/mls_session_tests.cpp` (35 cases: multiple commits, revocations, departed members) and `cryptor_tests.cpp` (13 cases). There is no frozen vector of an encrypted frame or of a key derivation in them: produce them with libdave. | cited files | `unit`: cases ported to Rust |

---

## 7. Exposed settings

All under `lavalink.server`. Read once at startup. Each key also exists as an environment variable (Lavalink's `docs/configuration/config/environment-variables.md`), which takes precedence over the file.

| ID | Function | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| VCF-001 | `bufferDurationMs` | Duration of the send buffer (RTP-043). Missing or `null`: 400. **≤ 0**: bufferless mode (RTP-048), log `JDA-NAS is disabled! GC pauses may cause your bot to stutter during playback.` From 1 to 39: warning `Buffer size of <n>ms is illegal. Defaulting to 400ms`, then 400. Otherwise the value, rounded down to 20 ms (50 gives 2 frames). No maximum. Variable: `LAVALINK_SERVER_BUFFER_DURATION_MS` or `LAVALINK_SERVER_BUFFERDURATIONMS`. | `KoeCfg` L57-82, `L/config/ServerConfig.kt` L34, `NasPool` L20-36 | `voice-diff`: 0, 20, 50, 400, 1000; packets received after a pause |
| VCF-002 | Native buffer systems | Linux arm, x86, x86_64, aarch64; Linux musl x86_64, aarch64; Windows x86, x86_64, aarch64; macOS x86_64, aarch64. Elsewhere, or if loading fails: warning and bufferless mode. In Rust, a single native mode everywhere: these warnings disappear. | `KoeCfg` L21-36, L63-88 | `unit`: same pacing on the shipped targets |
| VCF-003 | `koe.cipherPreferencePolicy` | `heuristic` (default), `serverOrder`, `preferring`, `benchmark`: RTP-011 to RTP-013. Case, hyphens and underscores do not matter (`SERVER_ORDER` = `serverOrder`), unknown value = stop at startup: Spring rules, NOT CHECKED here. Variable: `LAVALINK_SERVER_KOE_CIPHER_PREFERENCE_POLICY`. | `L/config/KoeConfig.kt` L4, L11-16, `KoeCfg` L91-104 | `voice-diff`: op 1 mode for each value |
| VCF-004 | `koe.ciphers` | Ordered list, used only by `preferring`. Empty: warning `No ciphers specified for the preferring cipher preference policy, falling back to server order`, then server order. An unknown name in the list has no effect. Variable: `LAVALINK_SERVER_KOE_CIPHERS` (comma-separated). | `L/config/KoeConfig.kt` L5, `KoeCfg` L96-101, `Crypto/CipherPolicies.java` L24-43 | `voice-diff`: list with a single mode, then empty list |
| VCF-005 | `koe.daveLogging` | `true` by default. `false`: no more logging at all from the DAVE library, **errors included**; the DAVE-005 warning remains. Levels: detail → trace, info → debug, warning → warn, error → error, format `[file:line] message`. No effect on the network. Variable: `LAVALINK_SERVER_KOE_DAVE_LOGGING`. | `KoeCfg` L46, `K/internal/dave/DAVELogger.java` L9-26, `libdave-jvm/natives/src/main/cpp/bind_logging.cpp` L21-27, L53-67 | `voice-diff`: same frames with `true` and `false` |
| VCF-006 | `koe.gatewayConnectTimeoutMs` | 10,000 by default, 0 = no limit, negative = the server does not start (`gatewayConnectTimeout cannot be negative`). Applies to Koe **reconnections**; the first connection is cut earlier by VCF-008. Variable: `LAVALINK_SERVER_KOE_GATEWAY_CONNECT_TIMEOUT_MS`. | `Opts` L213-219, `Gw` L139-146 | `voice-diff`: 500 ms, silent server during a resume |
| VCF-007 | `koe.verifyWSSHostname` | `true` by default. `false`: the certificate host name is no longer compared, the chain is still validated (VOX-004). Variable: `LAVALINK_SERVER_KOE_VERIFYWSSHOSTNAME` or `…_VERIFY_W_S_S_HOSTNAME`; `…_VERIFY_WSS_HOSTNAME` is ignored (observed). | `KoeCfg` L48, `Gw` L642-649 | `voice-diff`: certificate for another name |
| VCF-008 | `timeouts.connectTimeoutMs` | 3,000 by default, also if the `timeouts` block is missing. Maximum wait of the `voice` PATCH (VOX-064). Shared with the HTTP clients of the sources. Variable: `LAVALINK_SERVER_TIMEOUTS_CONNECT_TIMEOUT_MS`. | `Rest` L131, `L/config/ServerConfig.kt` L54-62 | `rest-diff`: 500 ms, 101 delayed by one second |
| VCF-009 | `playerUpdateInterval` | 5 (seconds) by default. Period of the `playerUpdate` messages, which carry `connected` and `ping` (2.2). | `L/config/ServerConfig.kt` L41 | `ws-diff`: 1 s period, playback in progress |
| VCF-010 | `benchmark` policy | Measurement at startup, before the server responds: about 0.1 s per mode, seven modes. The result depends on the machine. | `K/experimental/crypto/CipherBenchmark.java` L25-109 | `unit`: stable order with forced measurements |
| VCF-011 | Startup logs | In order: `Using HEURISTIC cipher preference policy`; `OS: LINUX, Arch: X86_64` (or `unknown`); `Enabling JDA-NAS`. Info level. | `KoeCfg` L45, L55, L66, L92 | `unit`: comparison of the text at startup |
| VCF-012 | Log levels | `logging.level` accepts `moe.kyokobot.koe.internal.gateway` and `moe.kyokobot.koe.internal.dave`; the documentation recommends `TRACE` for diagnosis. To be mapped to the Rust modules. | `lavalink/docs/getting-started/troubleshooting.md` L45-47 | `unit`: these two keys enable the voice logs |
| VCF-013 | Fixed in code, not configurable | Gateway v8; DAVE active; deafened; Opus only; TOS `0x18` on the discovery socket; `epoll` if available, otherwise NIO; no `:80` fix; no `speaking: 0` at end of audio; 3 reconnections; 20 ms per frame. | `Opts` L49-77, `KoeCfg` L43-44 | `voice-diff`: default configuration |

---

## 8. Unchecked points

Eight scenarios of section 10 were played by the real Lavalink against the fake server (`crates/fake-discord/README.md`). For the rest, the first points are settled the same way; the last ones require a real Discord server.

| Point | Lines | How to settle |
|---|---|---|
| SNI sent or not when `verifyWSSHostname` is `false` | VOX-004 | capture of the ClientHello |
| HTTP code and body for an invalid endpoint | VOX-003 | `rest-diff` against the reference |
| Code given by Netty for a Close without a code (−1 assumed) | VOX-038 | `ws-diff`, empty Close |
| `heartbeat_interval` at 0 or missing | VOX-037 | `voice-diff` |
| `reason` texts coming from Java exceptions | VOX-046 | `ws-diff`; compare the presence, not the text |
| Lenient spelling of enum values, stop on unknown value | VCF-003 | start the reference with each spelling |
| udpqueue read at a commit of the repository; Lavalink loads artifact 0.2.12: equality not proven | RTP-041 to RTP-049 | measure the pacing of the reference |
| Bot alone in a DAVE channel: what does it receive, does it play? | DAVE-049 | `live` |
| Does Discord put the bot identifier in op 11? | DAVE-032 | `live` |
| Order of op 25 and op 4 after a new IDENTIFY | DAVE-053 | `live` |
| Messages replayed by Discord after RESUME, binary frames included | VOX-025, VOX-031 | `live` |
| `VOICE_SERVER_UPDATE` emitted or not when the bot changes channel on the same voice server | VOX-101 | `live` |

---

## 9. Compatibility pitfalls

From the most surprising to the most expected. **Keep**: the client or Discord can see it, we do the same. **Fix**: a Koe or libdave defect, the advice is to depart from it; each difference is to be approved, then recorded in the list of accepted differences.

1. **A 200 on the `voice` PATCH proves nothing.** The response is sent at the 101 of the WebSocket, before READY, UDP and DAVE, and `connected` is already `true`. Rejected token, blocked UDP or missing DAVE key come later, sometimes with no sign at all. **Keep.** VOX-064, VOX-082, RTP-005.
2. **Every `voice` change and every DELETE produce a `WebSocketClosedEvent` 1000**, `byRemote: false`, followed by a `playerUpdate` `connected: false`, `ping: -1`. Forgetting it breaks the bots that use it; sending it twice does too. **Keep.** VOX-090, VOX-091, VOX-053.
3. **Without a DAVE key, complete silence.** No frame, no silence, no op 5, and the track does not advance. After 60 to 70 s without being paused, `TrackEndEvent` `cleanup`, never `TrackStuckEvent`. Difference when the bot is alone: DAVE-049. RTP-059, VOX-099.
4. **The send key changes at op 22**, not at op 29 or op 30, and it is computed from the group as it is at that moment. Transition number 0 is an exception: immediately, without op 23. Changing too early makes the bot mute for the others with no error anywhere. **Keep.** DAVE-030 to DAVE-044.
5. **The same user identifier is big-endian in the MLS credential and little-endian in the exporter.** The first secret of the ratchet is 16 bytes, the following ones 32. The first nonce is 1, not 0. An error here only shows on the side that decrypts. **Keep.** DAVE-051, DAVE-060 to DAVE-063.
6. **Five DAVE defects not to copy**: nonces reused on op 22 no. 0 (security flaw), wrong state adopted when the server retains an earlier commit, empty op 26 after a duplicate welcome, early switch to cleartext, external sender lost after a new IDENTIFY. **Fix.** DAVE-036, DAVE-072, DAVE-046, DAVE-032, DAVE-053.
7. **The audio does not leave from the announced port.** In udpqueue mode, discovery and audio use two different sockets. **Fix**: a single socket, like the Netty mode. RTP-007.
8. **Up to 400 ms of packets are still sent** after a pause, a stop, a seek or a DELETE, including to the old server and under the old DAVE key. A queue emptied at once would change the end of tracks to the ear. **Keep** for pause, end and seek; either way for DELETE. RTP-047, DAVE-047.
9. **IDENTIFY or RESUME is sent without waiting for HELLO.** The first heartbeat waits a full interval, without jitter, and a missing ACK has no effect. **Keep.** VOX-009, VOX-034, VOX-036.
10. **Resumes are invisible.** Three immediate reconnections, with no delay, no event; the audio continues over UDP meanwhile. READY does not reset the counter, only op 4 and op 9 do. **Keep.** VOX-041 to VOX-047.
11. **After a permanent close by Discord, the track continues** and the packets go to the old server, until a new `voice` or a DELETE. **Keep** the advance of the track. VOX-096.
12. **An identical `voice` is not always without effect.** Sent during a resume, it destroys the connection and starts from zero, with event 1000. **Keep.** VOX-062, VOX-098.
13. **A rejected `voice` cancels all the rest of the PATCH**, and the old connection is already destroyed at that moment. **Keep.** VOX-065, VOX-068.
14. **After an invalid session (4006), the music skips.** Frames are taken from the player and lost between READY and op 4: about 1 s lost for 200 ms of waiting. **Fix**: wait for the key. RTP-058.
15. **`seq_ack` becomes negative** after a binary frame numbered 32768 or more. A resume will probably fail. **Fix**: read 16 unsigned bits. VOX-031.
16. **The RTP timestamp starts at 0 and freezes when nothing is sent.** The sequence number, on the other hand, is drawn at random, and incremented before the first packet. **Keep.** RTP-021, RTP-022.
17. **op 5 follows the first packet instead of preceding it**, never announces the end (`speaking: 0`), and is sent again on each op 4 and op 12 during playback. Without these resends, some listeners hear nothing. **Keep.** RTP-050 to RTP-052.
18. **Two different silences.** `F8 FF FE` (Koe) is never encrypted by DAVE. `FC FF FE` (lavaplayer) is, like a normal frame. **Keep.** DAVE-064.
19. **op 1 carries `address`, `port` and `mode` twice**, and IDENTIFY announces `video: true`. According to Koe's notes, op 15 (the silence request) only works with this field. **Keep.** VOX-011, VOX-014, VOX-016.
20. **`:80` is not fixed**, although `koe/DISCORD_VOICE_QUIRKS.md` says the opposite. The code is authoritative. **Keep.** VOX-002.
21. **`verifyWSSHostname: false` does not accept a self-signed certificate**, despite the Koe code comment. **Keep.** VOX-004.
22. **An abandoned encryption mode, or `plain`, is accepted** if the server offers nothing else. **Fix** for `plain`: reject it outside tests. RTP-011, RTP-030.
23. **No Pong and no Close echo.** WebSocket libraries in Rust answer on their own: a difference without risk. **Fix.** VOX-038, VOX-040.
24. **A pause counts losses, but a paused player is excluded from `frameStats`**, and an interruption of more than 100 ms removes it from them for 1 to 2 minutes. **Keep.** RTP-060, RTP-061.
25. **Stage channels.** As long as the bot has not asked to speak, Discord gives it an SSRC above 2³¹ that does not work: everything looks normal, nobody hears. It is not up to Lavalink to fix it, but SSRCs must stay unsigned everywhere. **Keep.** VOX-010, `koe/DISCORD_VOICE_QUIRKS.md` L22-44.

### Decisions

All the **Keep** are kept. Differences retained, hence accepted by the bench:

| Point | What ours does |
|---|---|
| 6 | The five DAVE defects are fixed. Lines DAVE-070 to DAVE-075 follow libdave v1.3.0. |
| 7 | A single UDP socket per connection, discovery and audio. |
| 8 | A single frame queue, that of the player, of `bufferDurationMs`; encryption at send time (`../design.md`, section Tampons). Pause: silences immediately, the frames wait for playback to resume. Seek, stop, another track, DELETE and `voice` change: queue emptied. End of track: the queue plays to the end. RTP-043, RTP-046 and RTP-047 are replaced by this rule. |
| 14 | The player is not read while the transport key is missing. |
| 15 | `seq` read as 16 unsigned bits. |
| 22 | `plain` rejected. It only exists in the fake server. |
| 23 | Pong and Close echo sent. |
| DAVE-049 | Bot alone: the track advances without sending anything instead of ending in `cleanup`. |
| VOX-036 | Two heartbeats in a row without a response count as a TCP drop, hence RESUME. A dead gateway would cause a DAVE transition to be missed and would make the bot mute for the others. |
| VOX-037 | A second HELLO replaces the heartbeat, a zero interval is a gateway error. |
| VOX-063 | No ghost RESUME for the session that was just closed. |
| RTP-053 | Only a real absence of sound triggers the five silences. A command can hold the lock while the queue contains sound. The pacer serves the other voices then retries the busy voices up to 4 ms after the start of the round, without exceeding the next deadline. If the voice stays busy, no datagram is sent for it. The sequence, the timestamp and the remaining silences are preserved. The client can thus make up the delay without receiving 20 ms of forced silence. See `busy_source_preserves_audio_and_silences`. |
| RTP-055 | The five silences are interrupted as soon as a frame is ready: a gap or a seek no longer costs 100 ms. op 5 is only resent after five complete silences. |
| VOX-001, RTP-001 | The address of the `endpoint` and the `ip` of READY go through the internal network check, like any address coming from outside. Rejection: same response as an impossible connection. |

---

## 10. Fake voice server

A single fake server, played twice: against the real Lavalink, which validates it and gives the reference, then against ours. It records; the bench does the comparing.

### 10.1 What it must be able to do

| Building block | Required minimum |
|---|---|
| TLS and handshake | Certificate signed by a test CA, **imported into the certificate store of the reference's JVM** (`verifyWSSHostname: false` is not enough, VOX-004). Chosen port and path. Keeps the raw request and the ClientHello. Can delay the 101, never respond, respond 403 or 503, present an unknown CA or a wrong name. |
| Log | All bytes in both directions, on **a single clock** common to the WebSocket, the UDP and the simulated Lavalink client. It is the order between these three channels that must be proven. |
| Scripts | Sequence of steps: wait for a given message, send another after N ms, close with a given code, cut TCP. By default everything goes well; a scenario only describes its difference. |
| Gateway v8 | Sends op 2, 4, 6, 8, 9, 11, 12, 13, 18, 21, 22, 24 as JSON and op 25, 27, 29, 30 as binary, with a chosen or missing `seq`. Can also send missing fields, truncated JSON, a message that is too large, a Ping. |
| UDP | At least two addresses, for a second READY elsewhere. Discovery: respond, ignore N requests, respond 73 or 75 bytes, announce a made-up address, never respond. For each packet: time, source address and port, bytes. |
| Transport decryption | The eight modes of RTP-010. Check of sequence, timestamp, SSRC, and that no nonce is used twice with the same key. |
| DAVE | External sender, and a complete virtual member: it produces or applies a commit, reads a welcome, derives the bot's key, decrypts its frames. Check that no counter is used twice with the same key. |
| Marker track | Opus 48 kHz stereo, 20 ms frames all different, served over local HTTP. At volume 100 and without a filter, it is not re-encoded: each received frame gives its exact place in the track. Essential for RTP-055, RTP-058 and RTP-059. |
| Neutralized values | `rtc_connection_id`, `t`, starting sequence and nonce, keys, signatures. Their shape and continuity are checked, they are not compared. |

The simulated Lavalink client (PATCH, DELETE, GET, session disconnect and resume) belongs to the bench, not to the fake server.

### 10.2 DAVE recipe

1. Create a P-256 key for the external sender, with any `basic` credential (`00 01 01 00` in the libdave tests).
2. Send op 4 with `dave_protocol_version: 1`. The bot answers op 26.
3. Send op 25 (DAVE-014), then op 11 with the identifier of the virtual member. Without op 11, every add is rejected.
4. **The bot forms the group.** Send op 27: `00`, then a list of one external "add" proposal for the virtual member (signed PublicMessage, group = channel, epoch 0, external sender no. 0). The bot answers op 28. Separate commit and welcome, send the commit back to the bot through op 29, give the welcome to the virtual member.
5. **Or someone else forms it.** The virtual member creates the group with the same external sender, adds the bot from the KeyPackage of op 26, and the server sends the welcome to the bot through op 30.
6. Wait for op 23 with the right number, then send op 22.
7. The virtual member derives the bot's key (DAVE-060, DAVE-061) and decrypts each frame (DAVE-063).

Models to follow: `libdave-jvm/natives/libdave/cpp/test/external_sender.cpp` (proposal, splitting of op 28) and `libdave-jvm/api/src/testFixtures/java/moe/kyokobot/libdave/TestGroup.java` (two-member group). Facing the real Lavalink, it is libdave that answers: if the virtual member decrypts its frames, it is correct, even if it shares its MLS library with our server.

### 10.3 Scenarios

"VOX-001…003, 068" reads VOX-001, 002, 003 and 068. **Failure**: scenario where the server behaves badly.

| No. | Scenario | Proven lines |
|---|---|---|
| S01 | Connection without DAVE, 10 s marker track, end, DELETE | VOX-001, 005, 009…011, 013…019, 021…024, 034, 035, 048, 050, 055, 064, 066, 071, 080…083, 087, 090, 092, 093, 100, 103; RTP-001, 002, 004, 006, 007, 010…012, 020…026, 040, 042…044, 050, 052…054, 071; DAVE-003, 065; VCF-009, 013 |
| S02 | Endpoints: with scheme, without port, `:80`, with path, with a space | VOX-001…003, 068 |
| S03 | **Failure.** Unknown CA, wrong name; option at `true`, then `false` | VOX-004, 008; VCF-007 |
| S04 | **Failure.** 101 at 2.5 s then 3.5 s, silent server, 403, 503, closed port | VOX-007, 008, 053, 064, 065, 081; VCF-006, 008 |
| S05 | `voice` PATCH: one empty field at a time, `channelId` missing then `abc`, same PATCH twice, each field changed alone, two simultaneous PATCHes, GET at each step | VOX-060…063, 067…069, 087, 090, 091, 100, 101; RTP-022 |
| S06 | Track without `voice` for 75 s; then with `voice` at 3 s | VOX-070, 080, 099 |
| S07 | **Failure.** HELLO delayed by 2 s, doubled, interval 200 ms, `13750.5`, 0; ACK delayed by 150 ms, wrong `t`, missing | VOX-009, 013, 021, 024, 034…037, 082, 083 |
| S08 | JSON `seq` missing then decreasing, binary frame 40000, unknown opcodes, then 4015 | VOX-012, 013, 029…031; DAVE-021 |
| S09 | **Failure.** Truncated JSON, 40 kB message, frame of 1,280,001 bytes, 2-byte binary frame, READY without `modes`, op 4 with a 31-byte key or unknown mode | VOX-006, 022, 031…033, 052; RTP-014, 015 |
| S10 | **Failure.** Every close code from 1000 to 4022, 4999, no code; with and without reason; TCP left open; abrupt cut; Ping | VOX-038…043, 051, 053, 086, 102 |
| S11 | **Failure.** During playback: 4015 then RESUMED; 4015 after each 101; 4015 after each READY; server stopped; identical PATCH during the resume | VOX-012, 025, 041, 044…047, 084, 085, 098; RTP-021, 022 |
| S12 | **Failure.** 4006 during playback, op 4 delayed by 200 ms; 4006 before READY | VOX-042, 050; RTP-021…023, 031, 058 |
| S13 | **Failure.** 4014 during playback, 10 s of observation, then same PATCH; then 4014 and DELETE | VOX-053, 069, 086, 096, 097 |
| S14 | Client disconnected then resumed, disconnected without resume, 4014 during the pause; two sessions on the same guild | VOX-054, 071, 094, 095 |
| S15 | op 11, op 12 with and without video, op 13 from a stranger, op 18; during playback, then paused | VOX-014, 026…029; RTP-051, 071 |
| S16 | Second op 4, then second READY (new address, port and SSRC), during playback | VOX-023; RTP-001, 023, 024, 046, 051 |
| S17 | **Failure.** Discovery: 3 requests ignored, responses of 73 and 75 bytes, made-up address, never a response (75 s) | VOX-099; RTP-003…006 |
| S18 | Each encryption mode alone, real offer, `plain`, unknown mode, op 4 with another mode; the four policies | RTP-010…015, 024…030; VCF-003, 004 |
| S19 | 5 s and 30 s pause, resume, seek, stop, end of track, one-frame gap, DELETE during playback | VOX-090, 092, 093; RTP-008, 022, 042, 043, 047, 052…057 |
| S20 | Pacing over 60 s, buffer at 0, 20, 50, 400 and 1000 ms | RTP-040, 041, 043…045, 048; VCF-001, 002 |
| S21 | **Failure.** Server UDP port closed; bot flooded with packets, valid RTP included | RTP-049, 070, 072 |
| S22 | Continuous playback for 3 min, then pause | RTP-060, 061; VCF-009 |
| S23 | DAVE: the bot forms the group, 20,000 frames, pause in the middle | RTP-032, 059; DAVE-001, 003, 004, 006, 011, 012, 014…018, 033, 034, 039…041, 050…055, 057, 058, 060…064 |
| S24 | DAVE: another member adds the bot; then welcome containing an unannounced member | DAVE-004, 012, 019, 044, 059 |
| S25 | **Failure.** op 25 before op 4, repeated identically, changed, then received after a 4006 | DAVE-002, 052, 053, 074 |
| S26 | op 22 delayed by 2 s, next op 29 received before op 22, unknown number, number 0, op 22 no. 0 repeated | DAVE-030, 031, 033, 034, 036, 041, 044, 047, 048, 075 |
| S27 | During playback: version 1 to 0, then 0 to 1; bot present in op 11; op 24 epoch 2 | DAVE-010, 013, 030, 032, 035, 037, 038, 047, 048, 065 |
| S28 | **Failure.** Altered commit, wrong epoch, other group, received before op 27; altered welcome, then duplicate | DAVE-005, 020, 042, 043, 045, 046, 052, 058, 059 |
| S29 | **Failure.** Proposals: unknown user, wrong epoch, wrong type, mixed batch, known revocation then unknown, empty batch | DAVE-004, 016, 040, 055…057, 070, 071 |
| S30 | **Failure.** Two op 27, then op 29 with the first commit; commit that does not cover everything | DAVE-057, 072, 073 |
| S31 | **Failure.** op 4 in version 1, one listener announced, without ever giving a key; then key given after 5 s | VOX-099; RTP-059; DAVE-049 |
| S32 | Departure of a member (op 13, then removal by op 27); 4006, then new group without them | DAVE-002, 004, 055, 057 |
| S33 | Startup with each setting, reading of the log | VCF-003…006, 010…012 |
| S34 | Last listener gone (op 13, op 24 epoch 1, op 21 no. 0), 75 s alone, then a listener comes back | DAVE-049; VOX-099 |
| S35 | Last listener gone, then back after 10 s; op 29 and op 30, no. 0 and 10 | DAVE-049; RTP-059 |

Four lines have no scenario and are proven with `unit`: VOX-020, RTP-033, DAVE-066, DAVE-076. RTP-041, RTP-045, DAVE-061 and DAVE-062 additionally require a simulated clock or counter: a real test does not reach their edge cases.

### 10.4 What it does not prove

- That Discord accepts our packets and that real listeners hear the bot: a [first test](../measurements/final.md#first-trial-on-a-real-discord) showed it for one channel and one listener, on December 29, 2026. Several channels and a long duration remain to be seen.
- The real order and timings of the DAVE messages, the `live` cases of section 8, stage channels (pitfall 25).
- That `davey` and libdave agree in all cases: the fake server only covers the scenarios written here. The cases of DAVE-076 complete them.
