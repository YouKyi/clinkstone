# Discord voice v8

The library starts from a `VoiceState` already extracted from the player request.
It depends neither on the player nor on the HTTP server. The bench that speaks the
Lavalink API is in [tests/client](tests/client/mod.rs).

## Plugging in

1. Create `Service::new(Config::new(roots, allowed))` once at startup.
   `roots` is the rustls root store. `allowed` is the server's IP check.
   It applies to the addresses coming from DNS on each attempt and to
   the numeric address of READY. The TCP connection uses the verified
   address directly. The name stays that of the endpoint for TLS validation.
2. Call `service.player(user_id, guild_id, source, events)` for each player.
   Both callbacks are synchronous and must return immediately.
   `source(&mut [u8]) -> usize` writes at most `MAX_OPUS` bytes (1,568), zero
   if no frame is ready. It can also return a `Poll<usize>`
   to distinguish a busy source (`Pending`) from an empty source
   (`Ready(0)`). It runs only on the cadence thread.
   `events(Event)` receives `Ready { ping }` or
   `Closed { code, reason, by_remote, ping }` on the gateway task.
3. Call `voice.connect(state).await` from Tokio. Two concurrent calls
   are serialized. The result arrives at the 101. The `voice.state()` snapshot
   contains `connected`, `ping` and the original `VoiceState`, including the token
   to give back to the client. Do not log it.
4. Call `voice.close().await` before removing the player. The server
   translates `Ready` into an update and `Closed` into a close event then
   an update. The ping carried by the event lets you keep the value
   of the old connection during a voice change.

The single `voice-cadence` thread sleeps when it has no player left. At each
absolute 20 ms deadline, it tries to take the audio state of each player
without waiting, pulls at most one frame, encrypts then writes to the
non-blocking UDP discovery socket. Lag is caught up under 40 ms, beyond that the
next pass starts from the current time. A pause drains the run of five
silences, interrupted as soon as a frame is ready. The frame buffer stays
with the player.

The cadence loop comes back to busy voices after the other voices of the round.
The shared budget stops 4 ms after the start of the round or at the next
deadline if it comes earlier. A voice still busy transmits
nothing in that round. The RTP counters and the remaining silences are kept.

## Limits and DAVE

The network path is in [wire.rs](src/wire.rs) and [gateway.rs](src/gateway.rs).
The default timeouts are 3 s for the first call and 10 s per
reconnection. Three attempts are possible, rearmed at op 4 or op 9. The
first starts immediately and the following attempts are spaced by at least
one second per player, even if the gateway accepts each RESUME before
dropping. The absolute limit is 120 s, including for a gateway timeout
configured to zero. Writes have a 2 s timeout. After UDP
discovery, the receive buffer is reduced to the kernel minimum
since voice no longer listens.

Voice accepts 32 concurrent requests per player, 32 DNS results,
65,536 bytes of headers, 32,768 bytes of JSON, 1,280,000 bytes per WebSocket
message, 1,024 members, 16 streams per user and 64 modes in READY.
The transport key check rejects a reinstallation and keeps at
most 4,096 fingerprints per connection. The transport stops before a nonce
repeats under the same key, after 2²⁶ sends for `xsalsa20_poly1305`
(RTP-027) and at most 2³² for the other modes. Local errors do not
repeat the content of the voice server's messages.

[DAVE](src/dave.rs) uses `davey` without modification. Each connection can
wait 30 s for a slot among the four simultaneous MLS computations.
A network wait takes no slot. The computation timeout
of 4 s starts afterwards. The bench covers the simultaneous negotiation
of 500 voices on one vCPU. The per-player caps are 512 KiB per MLS
message, 128 proposals and 64 pending transitions. A library panic
during processing closes the connection concerned. The mutation
tests triggered this case on a `tls_codec` debug assertion
with a truncated message.

The group exports the sending secret. The [ratchet](src/crypto.rs) and the
frame encryption live on the audio thread. The MLS computations never hold
its lock. A new installation of the same secret keeps the counter.

The `tracing` targets use the reference's class names for
`logging.level` filtering. Configuration and application errors
go to `lavalink.server.config.KoeConfiguration` and `lavalink.server.io.SocketContext`.
Under `moe.kyokobot.koe.internal`, the suffixes are
`gateway.AbstractMediaGatewayConnection`, `handler.HolepunchHandler`,
`dave.DAVELogger` and `DAVEManager`. The last one keeps the MLS rejection
warnings even when `dave_logging` is `false`.

## Reproduction

From the repository root, with Docker, OpenSSL, jq and the project tools.

```sh
tools/cargo test
tools/cargo clippy --all-targets -- -D warnings
tools/cargo fmt --check
crates/voice/check
```

The full check compiles in `release`, verifies the vectors and the
mutations, measures the thread, verifies the 500-voice burst and plays the six
cadence series, the scenarios and the startup settings. It uses the pinned 4.3.0 image, a temporary
CA, two internal networks for the S16 address change and
no published port. The JVM mounts only the CA certificate. The same
executable is kept across restarts of the reference.

To target one case, use `crates/voice/check s11 s12`, `crates/voice/check cpu`,
`crates/voice/check burst`, `crates/voice/check s20` or `crates/voice/check s33`.
The `crates/fake-discord/check` entry point keeps the eight initial scenarios against the
reference alone.

Each scenario is defined once in [scenarios.rs](tests/scenarios.rs),
[suite/gateway.rs](tests/suite/gateway.rs) and [suite/dave.rs](tests/suite/dave.rs).
The Java client plays a local Ogg track. The Rust adapter provides the same
markers directly. Both paths share the scenario's assertions,
the packet checks and the virtual member. The bench compares the neutralized
negotiation messages. It releases the full traces at the end of each
case to bound memory during the 6,050 combinations of S10. The latter
runs on its own JVM so as not to disturb the audio playbacks. The
500 ms profile initializes TLS by first checking that an unknown CA
is rejected. Both sides of each scenario are still played simultaneously.

## Compatibility to preserve

Of the 33 scenarios of [the inventory](../../docs/inventory/40-voice.md),
30 are common to both implementations. The assembly still has to cover
S06, S14 and S22, the decoding and the API errors of S02 and S05, the order of the
PATCH, the periodic updates and the `cleanup` end in S17 and S31.

- **VOX-006, 033 and 038 to 043.** On 1,280,001 bytes, Lavalink resumes without
  a Close 4000 visible to the bench. An empty Close is reported with code −1.
  Codes 1004 to 1006 and 1015 to 2999 cause a resume. The reference
  passes on 1014 as is, hence reading the Close before conversion by Tungstenite.
- **RTP-047, 055, 058 and 059.** Keep the frame queue with the player.
  In S12, delaying op 4 by 200 ms after a 4006 made Java skip 55 to 91 markers
  during the tests. In Rust, no reading without a key. After the gateway is
  closed for good, the already established transport continues over UDP
  until the voice change or the removal of the player (VOX-096).
- **RTP-031, 046 and 058.** S16 follows the two sockets separately until
  the end of the track. A second READY without IDENTIFY is enough to reproduce the loss.
  With op 4 delayed by 60 ms, Java went from marker 61 to 68, 72 or 78
  depending on the run. With no added delay, Java also skipped marker 62 on one
  run. Rust chains 41 and 42 without loss. Keep the timestamp check
  on each socket, because Java's two queues can drain simultaneously.
- **DAVE-036 and 060 to 065.** S23 decrypts 20,000 markers in order and ten
  silences, pause included. The same key reinstalled keeps its counter.
  The ratchet test covers generations 0, 1, 2, 255 and 256. Koe's 64
  vectors (RTP-033) are in [rtp.txt](tests/rtp.txt). In S32, the
  bench waits for a reply to a message sent after op 22 before starting
  the track. Sending alone does not prove execution.
- **DAVE-045.** After a rejected welcome, [davey 0.2.1](https://docs.rs/crate/davey/0.2.1/source/src/session.rs)
  keeps the signature key and renews the leaf HPKE key that
  Java keeps. S24 checks the new KeyPackage and the return of the audio.
- **DAVE-070 to 073.** Cancel the prefix of a rejected batch and check that the
  commit covers all the proposals before exporting the secret. Java
  may accept an old commit or an incomplete commit. Rust sends op 31
  then op 26 and continues to encrypt for the old group until the transition.

## Cost of the cadence thread in release

`crates/voice/check cpu` reads the CPU time of `voice-cadence` in
`/proc/self/task/<tid>/schedstat` on Linux ARM64. The container has
one vCPU and 768 MiB. After 250 ms of warm-up, each series lasts about
5 s, with no other test of the work package in parallel. The cost includes producing the
160-byte markers, encryption and local UDP sending in AES-256-GCM.
It excludes the MLS negotiations and the player. Frames are counted at the
source callback, independently of UDP reception.

| Voices | DAVE |  Frames | Duration (s) | CPU time (ms) | Share of one core |
| -----: | :--- | ------: | -----------: | ------------: | ----------------: |
|      1 | No   |     250 |        5.011 |        19.099 |            0.381% |
|      1 | Yes  |     250 |        5.009 |        19.400 |            0.387% |
|    100 | No   |  25,000 |        5.001 |       103.364 |            2.067% |
|    100 | Yes  |  25,000 |        5.006 |       149.251 |            2.981% |
|  1,000 | No   | 250,030 |        5.002 |     1,354.874 |           27.089% |
|  1,000 | Yes  | 250,000 |        5.002 |     1,683.843 |           33.664% |

The machine is shared. Over three passes with no concurrent test of the work package,
the thread at 1,000 voices used 14.341 to 27.089% of one core without DAVE and
25.182 to 33.664% with DAVE. On the full verification, started during
the end of another S23 run, the values reached 27.128%
and 42.324% respectively.

The separate test `crates/voice/check burst` prepares the sockets then releases 500 op 4 simultaneously on one vCPU.
The 500 members decrypted their ten markers then received five silences,
in 4.22 s after socket preparation on the pass of the table and
5.09 s on the full verification.

## Regularity in release

One line corresponds to 3,000 receive intervals for 60 s of audio
with markers, without DAVE. The start of both playbacks is synchronized.
The JVM and the Rust container each have one vCPU and 768 MiB in
Docker on an ARM64 machine. The Rust container also hosts the two
fake servers and the bench. The added load is one compute loop per
container competing with the sender. Each value is in milliseconds.

| Reference buffer     | Load       | Rust median | Rust p99 | Rust max | Java median | Java p99 | Java max |
| -------------------- | ---------- | ----------: | -------: | -------: | ----------: | -------: | -------: |
| 0 ms                 | None added |      19.998 |   26.876 |   61.278 |      19.886 |   27.348 |   91.102 |
| 20 ms, raised to 400 | None added |      19.986 |   26.543 |   84.642 |      19.975 |   25.152 |   88.562 |
| 50 ms                | None added |      20.001 |   23.665 |   30.173 |      20.000 |   23.756 |   25.899 |
| 400 ms               | None added |      19.998 |   26.990 |   35.388 |      19.983 |   27.007 |   30.111 |
| 1,000 ms             | None added |      19.995 |   23.659 |   24.417 |      19.986 |   23.784 |   24.558 |
| 400 ms               | Loaded CPU |      19.984 |   42.780 |  121.186 |      19.974 |   47.957 |  154.982 |

On a first pass, the maxima at the 20 ms setting reached
1,096.606 ms for Rust and 1,089.812 ms for Java. This shared spike did not
recur on the pass of the table. All the markers were present
and ordered. These receive timestamps do not allow attributing
the pause to the producer, the system or the bench.

After the pause request, the bench still read 0, 21, 2, 21, 51
and 21 Java markers respectively in table order, against zero for each Rust series.
After the response to the PATCH, there remained 0, 19, 2, 20, 50 and 20
Java markers respectively and still zero for Rust. The pause takes effect between the
request and its response. The bench checks that the expected capacity lies
between the two counts, within five packets in transit. Another pass
under load gave 108 Java markers after the request and six after the
response. On this run, the p99 were 65.496 ms for Rust and
83.225 ms for Java. Host load strongly affects these measurements.

## Dependencies and licenses

Versions and licenses recorded with `tools/cargo metadata --locked --format-version 1 --offline`.

| License           | Direct dependencies                                                                                                                                                                                                                                |
| ----------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| MIT               | `davey 0.2.1`, `openmls 0.8.3`, `openmls_rust_crypto 0.5.1` from the repository, `tokio 1.55.0`, `tokio-tungstenite 0.30.0`, `tracing 0.1.45`                                                                                                      |
| MIT or Apache-2.0 | `aes-gcm 0.10.3`, `chacha20poly1305 0.10.1`, `crypto_secretbox 0.1.1`, `futures-util 0.3.34`, `hmac 0.12.1`, `rand 0.8.8`, `serde_json 1.0.157`, `sha2 0.10.9`, `socket2 0.6.7`, `tokio-rustls 0.26.6`, `zeroize 1.9.2`, `anyhow 1.0.105` in tests |
| BSD-3-Clause      | `subtle 2.6.1`                                                                                                                                                                                                                                     |

The bench also uses `fake-discord` from the workspace in development. No
new external package in the lockfile.
