# Fake Discord voice server

`crates/fake-discord/check` plays the eight scenarios against the Lavalink 4.3.0 image
pinned in [CONTRIBUTING.md](../../.github/CONTRIBUTING.md#the-reference). Allow at least 400 s of real playback
for S23. To target one case, run for example `crates/fake-discord/check s24`.
Each run creates a test CA, its JVM store and two internal Docker networks.
No port is published. The script cleans up its containers, networks and temporary
directory in `target/`, including when a test fails.

## Write a scenario

Start from the normal flow of [S01](../voice/tests/scenarios.rs). The small Lavalink client
is in [tests/client](../voice/tests/client/mod.rs). The future bench can use its own
client and the same `Journal` as the server.

- `Server::bind` accepts a TCP address (port 0 for a free port), a `Config`
  and a journal. Use an IP reachable by the player. `identity` loads the files
  produced by `check` in `LVRS_TLS` under the names `voice`, `wrong` and `unknown`.
- By default, IDENTIFY triggers HELLO and READY, SELECT_PROTOCOL triggers
  SESSION_DESCRIPTION, each heartbeat receives its ACK and RESUME receives HELLO
  and RESUMED. `Config::handshake` chooses the delay and the HTTP response per connection.
  `Config::edit` receives the connection number and each editable JSON response.
  Return `None` to drop it or `Some(duration)` to shift it.
- `Server::peer` gives access to the connection. `Peer::wait` waits for an opcode from the bot.
  Use `json`, `binary`, `transition`, `close` or `cut`. For a Ping or a deliberately
  malformed message, use `send(Message::…)`. Free-form messages
  let you choose or omit `seq`.
- Two UDP sockets listen on distinct ports. `secondary_ip` also allows changing
  the IP of the second one. `Config::discovery` modifies the bytes and the response delay
  based on the request number (zero per socket) and the peer address.
  `Server::datagram` and `close_udp` let you drive sends and closing.
- `Track::serve` serves 20 ms Ogg/Opus pages, 48 kHz stereo. Keep the
  `Track` during playback. Each marker has a number starting at zero, verified
  along with all its padding by `position`. Use at volume 100 without filters.
  A `Gate` suspends the HTTP stream after a given number of markers.
- For DAVE, choose `Config::dave = 1`. `Authority::prepare` handles both directions of
  group formation. `Peer::execute` waits for the right op 23 and sends op 22.
  To modify a step, the individual operations remain available
  in [dave.rs](src/dave.rs), including adds, removes and revocations.

## Read the trace

`Journal::mark` provides a cursor. `since` gives the following entries and `wait`
advances the cursor up to a chosen entry, with a timeout. Clones share
the order, a single monotonic origin and the storage. Saturation (150,000 entries
or 128 MiB of payloads) is an explicit error.

The journal keeps the raw TLS exchanges, the HTTP handshake, the unmasked
WebSocket payloads, the datagrams with both addresses, the HTTP track and
the client events. The small client adds REST methods, statuses and bodies.
Sensitive JSON fields are masked. `Entry::neutral` makes the checks
comparable by verifying the shape of the UUID and of the heartbeat and by isolating the
MLS envelopes. Cryptographic data is verified within the protocol.

`Peer::transport` waits for op 4. Pass each RTP datagram to `Transport::open`
in order, silences included. Reuse this object with `ready` and `rekey` to
change the SSRC and the key while keeping the nonce history. The comparable `Packet`
contains the relative sequence, timestamp, SSRC, counters and payload.
Under DAVE, apply `Member::decrypt` before `position`. Comparing the two
executions belongs to the bench.

## Observations on Lavalink 4.3.0

These lines of [the inventory](../../docs/inventory/40-voice.md) are confirmed
for the variants played. The checks cover what is visible on the
network and in the API.

| Case | Observation                                                                                                                                                                          | Lines concerned                                                                                                                                                |
| ---- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | -------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| S01  | PATCH completed before READY, opcode order, discovery on a port other than the audio one, 500 markers, five silences, close 1000                                                     | VOX-001, 005, 009–011, 013–019, 021–024, 034, 035, 048, 050, 064, 080, 082, 087, 090, 092 · RTP-002, 004, 006, 007, 020–026, 050, 052–054, 071 · DAVE-003, 065 |
| S05  | Empty fields rejected, GET after each step, identical PATCH without reconnection, four isolated changes and two simultaneous PATCH with a single new IDENTIFY                        | VOX-060–063, 067–069, 087, 090, 091 · RTP-022                                                                                                                  |
| S13  | After 4014, position and RTP continue for 10 s. The same PATCH reconnects. A DELETE after the second 4014 does not double the event                                                  | VOX-053, 069, 086, 096, 097                                                                                                                                    |
| S18  | The eight modes work in isolation, including `plain`. The AES and XChaCha offer gives AES rtpsize here. The op 4 mode prevails. Unknown offer alone, Close 4000 then RESUME          | RTP-010–012, 014, 015, 024–030, default policy                                                                                                                 |
| S19  | Pauses of 5 and 30 s, resume, seek to 6 s, stop, end, stream break then retry after five silences, DELETE during playback                                                            | VOX-090, 092, 093 · RTP-008, 022, 043, 047, 052–057                                                                                                            |
| S23  | The bot forms the group. Zero position before execution. The member decrypts the 20,000 markers in order and the two series of five silences consume no DAVE counter                 | RTP-059 · DAVE-001, 003, 011, 012, 014–018, 033, 034, 039–041, 050, 051, 053–055, 057, 058, 060–064                                                            |
| S24  | The member adds the bot and gets back 50 markers. If the member was not announced, op 31 then a new KeyPackage with the same leaf keys and a new init key                            | DAVE-004, 012, 019, 020, 044, 045, 059                                                                                                                         |
| S27  | Downgrade 1 → 0 at op 22, or as early as op 21 if op 11 lists the bot. Op 24 epoch 2 without op 26. Return to DAVE after epoch 1 with new leaf keys and the old packets still queued | DAVE-010, 013, 030, 032, 035, 037, 038, 047, 048, 052, 065                                                                                                     |

**Two unknowns resolved.** For VOX-005, Netty sends in order `user-agent`,
`host`, `upgrade`, `connection`, `sec-websocket-key`, `origin`, `sec-websocket-version`.
For VOX-068, `channelId: "abc"` gives HTTP 500 with the message
`Request processing failed: java.lang.NumberFormatException: For input string: "abc"`.
The missing field gives HTTP 400 and `Bad Request`.

**Intermittent difference on VOX-063.** After a change of `voice`, an additional
connection sent RESUME in parallel with the new IDENTIFY. The first test
expected IDENTIFY on the next socket and timed out. Over 15 repetitions of S05
with a distinct `seq` in each op 4, one showed an op 7 on connection 2,
with the `seq_ack` of connection 1 already closed by Close 1000. The two sockets
each sent heartbeats during the first reproduction. The test still requires
six IDENTIFY and six distinct UUIDs. For each RESUME, it checks the
attachment to an already closed peer. The inventory decisions remain unchanged.

**Nuance for RTP-043 and RTP-047.** One test received 21 packets after the
204 response and failed the initial limit of 20. The queue has 20 slots, but the
reference code of `udpqueue/native/src/sender.rs` (137–143 and 219–265) removes a packet
before waiting for its deadline. The test therefore accepts up to 21 packets and measures
the delay of the last one. This count alone does not demonstrate any overrun of the 400 ms.
The S19 gap is observed from HTTP and RTP, without instrumentation of the Java player.

## DAVE and licenses

[davey 0.2.1](https://docs.rs/davey/0.2.1/davey/) works with the embedded libdave
in both directions of group formation, including at the size changes of the
counter at 128 and 16,384. It serves as the test member. Reading
[session.rs](https://docs.rs/crate/davey/0.2.1/source/src/session.rs), proposal
storage happens partway through a batch and a single outgoing commit is remembered.
S29 and S30 remain to be run.

The compatible version of [OpenMLS](https://docs.rs/openmls/0.8.3/openmls/) here is
0.8.3. The [openmls_rust_crypto](../openmls_rust_crypto) provider is adapted
from the MIT version 0.5.1. The workspace patch replaces the MPL dependency
`hpke-rs` with [hpke 0.15.3](https://docs.rs/hpke/0.15.3/hpke/) and limits
support to the MLS suite 0x0002. The tests use the Base mode vectors of
[RFC 9180, A.3.1](https://www.rfc-editor.org/rfc/rfc9180.html#section-a.3.1)
and also check both export directions and the rejection of another suite.
On each update, check the patch and `tools/cargo tree --locked --target all`.

| License           | Direct dependencies of the two crates                                                                                                                                                              |
| ----------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| MIT               | `davey`, `openmls`, `openmls_basic_credential`, `openmls_memory_storage`, `openmls_rust_crypto`, `openmls_traits`, `tokio`, `tokio-tungstenite`                                                    |
| MIT or Apache-2.0 | `aes-gcm`, `anyhow`, `chacha20poly1305`, `crypto_secretbox`, `futures-util`, `hkdf`, `hmac`, `hpke`, `p256`, `rand`, `rand_chacha`, `serde_json`, `sha2`, `thiserror`, `tls_codec`, `tokio-rustls` |
| BSD-3-Clause      | `subtle` (test client)                                                                                                                                                                             |

The other encryption policies, the 25 other scenarios, the later
generations of the DAVE ratchet and tests on real Discord remain outside this work package.
