# Media and codecs

Local measurements of December 26, 2026. The reference is the `lavaplayer-2.2.7.jar` included in the `Lavalink.jar` of the 4.3.0 image pinned in [CONTRIBUTING.md](../.github/CONTRIBUTING.md#the-reference). The identifiers below refer to [the inventory](inventory/20-media-and-player.md). Production decoding runs in Rust, without a JVM.

## Contract with the sources and the player

- `media::detect(&mut input, hints)` consumes the stream. The source gives the final identifier and, depending on the origin, the raw MIME type or the extension without a dot. It can also provide the reference title and the three ICY fields. The priority probes run in CNT-001 order, then the others in the same order.
- `Detection::Track` provides `probe`, `parameters` and `info`. `Detection::Reference` provides the identifier to resolve, the title if any and the descriptor of a local list if any. The sources work package handles the redirect hop limit, the timeouts, the redirects, the address checks and HLS. A radio M3U returns the first URL. An `#EXT-X-` directive or a `.ts` segment associated with an entry identifies HLS. A list without these clues stays ambiguous.
- `media::parse_probe` splits at the first `|` and returns `None` if the name is unknown. `media::open(probe, input)` opens the recorded descriptor on a new input at byte zero. The replacement tests change the bytes between the two calls. Lists and HLS parameters have to be resolved before opening.
- `Reader::next_block` lends the buffer until the next mutable borrow. Re-read `format()` after each block, notably after the first AAC frame, an ADTS reconfiguration or an OGG link change. In PCM, the front pair is at indices 0 and 1. FLAC 5.1 keeps left, right, center, LFE, rear left and rear right. Vorbis 5.1 swaps center and right. AAC reorders according to the layout returned by the decoder. Mono stays mono.
- Complete Opus packets are borrowed directly from the OGG packet buffer or the Matroska block. The player decides on passthrough according to COD-021. It stays responsible for stereo, resampling, effects, encoding and removing the lead-in before the `seek` target. The time provided by a container can be far earlier than the target.

## Choosing the decoders

Each line corresponds to one `release` run on the shared machine. The speed column is the number of seconds of signal processed per second of real time. The following tests include opening and copying into a float vector, ten decodes of a four-second signal in memory, under Docker with one processor. The error is the maximum of the per-channel relative RMS after alignment. The activity date is the publication date of the version tried, taken from the public Cargo index. Licenses come from the manifests of the downloaded versions.

| Signal | Decoder | Relative RMS | Speed | Rejections out of 64 | License | Publication |
|---|---|---:|---:|---:|---|---|
| MP3 CBR 128 kbit/s | **[nanomp3 0.2.0](https://docs.rs/nanomp3/0.2.0/nanomp3/)** | 0.02003% | 602.21× | 1 | MIT or Apache-2.0 | 30/09/2026 |
| MP3 CBR | [rusty_mp3 1.8.1](https://docs.rs/crate/rusty_mp3/1.8.1) | 0.01907% | 1,314.04× | 0 | Apache-2.0 | 24/12/2026 |
| AAC-LC 128 kbit/s | **[ruaac 0.2.0](https://docs.rs/ruaac/0.2.0/ruaac/)** | 0.01678% | 1,527.90× | 0 | MIT | 16/12/2026 |
| HE-AAC v1 64 kbit/s | **ruaac** | 0.02128% | 1,442.64× | 2 | MIT | 16/12/2026 |
| HE-AAC v2 32 kbit/s | **ruaac** | 0.01237% | 1,579.69× | 4 | MIT | 16/12/2026 |
| AAC-LC | [rusty_aac 2.3.1](https://docs.rs/crate/rusty_aac/2.3.1) | 0.01678% | 3,008.04× | 26 | Apache-2.0 | 17/12/2026 |
| HE-AAC v1 | rusty_aac | 0.02128% | 905.47× | 11 | Apache-2.0 | 17/12/2026 |
| HE-AAC v2 | rusty_aac | incomplete output | 1,571.14× | 16 | Apache-2.0 | 17/12/2026 |
| AAC-LC | [oxideav-aac 0.2.0](https://docs.rs/crate/oxideav-aac/0.2.0) | 0.01783% | 126.69× | 26 | MIT | 13/12/2026 |
| HE-AAC v1 | oxideav-aac | 0.02206% | 111.40× | 16 | MIT | 13/12/2026 |
| HE-AAC v2 | oxideav-aac | 0.01389% | 131.55× | 29 | MIT | 13/12/2026 |
| Vorbis 44.1 kHz quality 6 | **[rusty_vorbis 0.6.0](https://docs.rs/rusty_vorbis/0.6.0/rusty_vorbis/)** | 0.000016% | 4,213.79× | 1 | Apache-2.0 | 17/12/2026 |
| Vorbis | [lewton 0.10.2](https://docs.rs/crate/lewton/0.10.2) | 0.00003% | 697.46× | 1 | MIT or Apache-2.0 | 20/01/2021 |
| FLAC 16 bits 44.1 kHz | **project decoder** | 0% | 645.19× | 20 | project code | 26/12/2026 |
| FLAC | [claxon 0.4.3](https://docs.rs/crate/claxon/0.4.3) | 0% | 1,750.76× | 64 | Apache-2.0 | 09/08/2020 |

In this isolated test, for each integer `i` from 0 to 63, a XOR `0x5a` is applied to byte `N/2 + (239*i mod (N/2))` of the original signal, then it is decoded. None of the tests panicked. A rejection is a failure returned by the path tried. It can be desirable on a damaged stream. The integrated readers can resume after an error, the candidate adapters stop at the first failure reported. A success can therefore contain less audio. Performance also depends on demultiplexing, conversions and concurrent load. The exploratory program under `target/media/alt` and the discarded candidates are not part of the repository's dependencies.

- `nanomp3`, without default features, allows providing the PCM buffer and reading the LAME delay and padding. Its only dependency is [nanomp3-core 0.2.0](https://docs.rs/crate/nanomp3-core/0.2.0), MIT or Apache-2.0, published on 30/09/2026. The `rusty_mp3` path tried returns vectors per frame and keeps the priming.
- `ruaac` with `he-aac` uses the provided buffer and detects SBR and PS on the first packet. The same HE v2 stream gives 401,408 values with this path and 200,704 with `rusty_aac::decode::Decoder::new` at the core sample rate. This observation holds for this configuration. The `oxideav-aac` path returned both channels and was slower on all three profiles. No fallback under MPL, LGPL or Fraunhofer license in the server.
- `rusty_vorbis` writes directly interleaved and reuses its buffers. The `lewton` path tried rebuilds the per-channel vectors on every packet.
- The FLAC reader follows CNT-062 and CNT-063. The CRC check of `claxon` interrupts the 64 modified files. Java still decodes `crc.flac` with its last byte inverted. The project decoder follows Java on this case, at the price of additional CPU cost and maintenance. An incorrect CRC therefore does not guarantee a rejection.

## Reproducible bench

Run [`crates/media/check`](../crates/media/check) from the repository. The script stops with a non-zero code at the first failing step. It builds the `lvrs-media-fixtures` image from the [Dockerfile](../crates/media/reference/Dockerfile). The JAR comes from the digest `sha256:8fa81eeb4d7599536a4dfc2a4f1faab1b963280f63ae8c96805bc48672a85a8d`. The packages of the generation tools come from Debian trixie and may change on a rebuild without cache.

1. [fixtures.py](../crates/media/reference/fixtures.py) makes frequency sweeps distinct per channel, with a variable envelope, then encodes them or alters their bytes. It covers 117 files and 17 seeks, from mono to 5.1 and from 8 to 96 kHz. The signals, the measurement files and the raw outputs stay in `target/media/bench`. The local server of PL-004 listens on the container's loopback with no external network. No host port is published.
2. [Reference.java](../crates/media/reference/Reference.java) uses lavaplayer's registry and executor. It configures the channel count and sample rate of the signal, intercepts the PCM before the output, normalizes the integers by 32,768 and writes interleaved big-endian 32-bit floats. For Opus, each packet is preceded by its size on four bytes. `waitOnEnd` lets the bench drain the buffer at the end of the track. The `late.ogg` case requests the seek after 3.5 s of PCM and relays the interruption to the Java player.
3. [reference.rs](../crates/media/tests/reference.rs) calls both Rust entry points and also checks the format after each block. [compare.py](../crates/media/reference/compare.py) compares the recognition fields, the rejection, the severity, the message, the root cause and, in case of a seek, the provided position. The exceptions documented below have one assertion on the Java behavior and another on the Rust fix.
4. [mutations.rs](../crates/media/tests/mutations.rs) modifies one to eight bits of the whole file or of its head, truncates one case in three, also tries the forced openings and the seeks, including to `u64::MAX`. Xorshift seed `0x5eed_2026_d15c_0a11`, 60 s per format, three simultaneous tests on one processor. Stops on panic, 4,096 blocks exceeded for a short signal, more than 70 s or process peak resident memory reaching 384 MiB. The number of iterations depends on the machine. The seed determines their order.

### Performance of the integrated reader

The reference test also measures ten openings and reads of the four seconds in memory, in `release`, without detection or PCM export. These figures describe one local run. They measure neither server capacity nor the number of simultaneous tracks.

| File | Path | Speed |
|---|---|---:|
| `test.wav` | PCM 16 bits | 32,080.17× |
| `cbr.mp3` | MP3 | 907.68× |
| `aac.aac` | LC | 2,737.40× |
| `he5.aac` | SBR | 1,372.56× |
| `he29.aac` | SBR and PS | 979.03× |
| `vorbis.ogg` | Vorbis | 2,495.31× |
| `audio.flac` | FLAC | 501.66× |
| `opus.ogg` | extraction only | 903,118.01× |
| `audio.webm` | extraction only | 211,826.26× |

An isolated measurement executable, `tools/cargo run --release --manifest-path target/media/alloc/Cargo.toml`, used [stats_alloc 0.1.10](https://docs.rs/stats_alloc/0.1.10/stats_alloc/) (MIT, 30/03/2022). With `INSTRUMENTED_SYSTEM` as the global allocator, the region starts just after the first block and ends at the end of the stream before destroying the reader. Result on 26 healthy files, **zero allocations and zero reallocations over 3,603 blocks**. The instrumentation is external to the workspace. It excludes seeks, format changes, errors, link changes and packets larger than the buffers already reserved.

Reads are grouped by 32 KiB after the 1,024-byte head. The main caps are 1 MiB per list or packet, 4 MiB for a metadata element, 16 MiB for `moov` or a sequential seek, 2,000,000 MP4 samples and 262,144 chunks. FLAC processing separately bounds the size of a frame, of the block and of the unary codes. An OGG seek walks page headers on demand. Startup loads no table of the size of the file. A legitimate file outside these limits can be rejected.

### Audio thresholds and differences

The integer offset is determined by correlation of the first channel in a ±100 ms window. All channels use the same offset. The check covers the intersection of the aligned signals. The remaining length difference cannot exceed 100 ms. The bench rejects non-finite floats. The thresholds apply to the bench's synthetic signals.

| Signal | Criterion and justification |
|---|---|
| WAV and FLAC, including FLAC in OGG | Same length and same PCM values after reduction to 16 bits. |
| Opus | Sizes and bytes of each packet identical, order included. The DTX case replaces only the first packet of the control with its first byte. |
| Vorbis | Zero offset, same length, relative RMS error ≤ 0.001%. This margin covers float rounding. 5.1 is compared in the same channel order. For chaining, see CNT-074 below. |
| MP3 | Relative RMS ≤ 0.1%. The rounding differences in 16-bit output reach 0.028891% on the 8 kHz signal. After a seek, ≤ 5% on the join and ≤ 0.1% past the first frame of 1,152 samples, with a separate check for Xing described below. |
| AAC | Per channel, RMS of the error ≤ one 16-bit step + 0.1% of the reference RMS. On the weakly fed LFE channel, 0.502201% of relative error corresponds to 0.0000056584 in absolute value. A purely relative threshold would penalize this almost silent channel. |
| Fragmented AAC seek | The overlap state differs during one access unit. Overall limit of 2% (1.444666% measured) then ordinary AAC threshold after 1,024 samples. |
| Damaged AAC or TS frame | The decoders do not always reject the same frames. Overall limit of 20%, region where the peak error exceeds 0.01 limited to less than 100 ms, then back to the ordinary threshold outside this region extended by 512 samples on each side. The measured RMS are 11.724020% on `bad-middle.aac` and 15.344510% on `broken.ts`. |

**Joins to be aware of.** On `vbr.mp3` at 1,200 ms, both readers report 1,149 ms. The signal from the Java seek and the Rust signal differ by 57.093626% in relative RMS over the aligned whole. The peak differences above 0.01 concentrate on samples 0 to 12,910. The bench separately checks the rest against Java's real seek after 12 frames (0.019178%) and the start against its continuous playback at 1,149 ms (offset of −3,474 samples, RMS of 3.318815%). The start of the Xing seek therefore does not reproduce the mpg123 reservoir identically.

On two chained copies of `vorbis.ogg`, Java returns 353,984 samples per channel, of which 576 at the junction. Rust recreates the decoder and returns 353,408. The bench imposes these two lengths and checks the two links separately. The `Reader` contract allows re-reading the sample rate and channels but does not signal a position reset between two links of the same format. This part of CNT-074 remains to be handled with the player.

## Inventory checks

The first three lines were priorities. The bench observes lavaplayer's loading, execution, bytes and errors. It does not capture Lavalink's WebSocket events.

| Line | Reference result and chosen handling |
|---|---|
| CNT-103 | **Confirmed** on local OGG Opus, Vorbis and FLAC. A start at 1,500 ms returns zero bytes and `FAULT`, `Something went wrong when seeking to a position.` with `NullPointerException` on `opusPacketRouter` or `downstream`. Rust resumes at 1,000, 0 and 1,056 ms respectively. The bench compares the packets or the audio with continuous Java playback at these positions. |
| CNT-101 | **Confirmed** without `sidx`. A single fragment gives zero bytes without error. Three fragments give 958,464 bytes of stereo floats against 1,540,096 for classic MP4. Rust keeps the first fragment and returns 1,548,288 bytes in both cases, compared with Java classic MP4 of the same AAC. |
| PL-004, PL-006 | **Confirmed** for the `#EXTINF:-1,Radio` radio. With the HTTP identifier and an MP3 server on loopback, Java chooses `m3u\|hls-outer`, zero audio, no exception. Locally it returns `m3u\|hls-inner` without the radio's title. Rust returns the MP3 URL and `Radio` in both cases. |
| CNT-012, CNT-047, CNT-059 | Replay uses the already recorded probe. A file starting with `wide` fails MP4 detection but plays through the forced probe. On the MP4 replaced by an empty file, Java reports the empty list of possible codecs with `SUSPICIOUS`. On ALAC, the list contains `soun\|alac` followed by a line break. Both messages are checked in full. |
| CNT-026 to CNT-033 | **To be clarified** in the inventory. The WAV probe fails on the odd-sized chunk and on RF64. The MP3 probe can then win because of the PCM bytes. On `odd.wav`, Java thus reports an MP3 of 1,534,464 ms. Rust accepts the odd-sized chunk and recovers exactly the PCM of the intact WAV. The shift from 16-bit padding, the rejections of 24- and 32-bit padding, the 0 and 0xffffffff lengths and EOF are reproduced. |
| CNT-034 to CNT-040 | AAC, Vorbis and Opus read. The Opus track wins in the two-track file. FLAC, AC-3 and MP3 in Matroska are rejected. Without a duration, 0 ms and `isStream=false`. With a unit of 500,000 ns Java keeps 4,008 ms, Rust computes 2,004 ms, with identical packets. |
| CNT-053 to CNT-058 | The DASH file with several `sidx` reports 1,002 ms and plays the whole signal. With no track or no size in a fragment, the JVM causes mention `fragment` and `fragment.sampleSizes` respectively. Both full texts are checked. |
| CNT-060 to CNT-064 | Identical PCM at 8, 16 and 24 bits, including 5.1 at 96 kHz. Final CRC ignored. A 48 kHz frame contradicting the 44.1 kHz of STREAMINFO fails with the exact cause. Without a sample count, 0 ms and `isStream=false`. |
| CNT-065, CNT-069, COD-002 | OGG Speex is accepted then fails at playback. Opus with an original rate of 44.1 kHz gives 4,360 ms and a Java failure. Rust keeps 48 kHz, 4,006 ms and the original packets. A one-byte DTX packet does trigger `java.nio.BufferUnderflowException` in Java. Rust passes it through. |
| CNT-072 to CNT-076, COD-004 | **Clarification** on the seek to 1,500 ms during the last Vorbis page. Java reports 1,013 ms then `Passing input failed with error -135.` with no PCM after the seek. Rust resumes with overlap. A missing final page, stray bytes and a cut in the middle of a packet produce the three expected causes. A damaged Vorbis setup header does fail on the first packet, code `-136`. The chained join is described above. |
| CNT-077 to CNT-089, COD-006 | A single MP3 header can be enough. The Java durations at 8 and 24 kHz are 8,496 and 8,160 ms, corrected to 4,248 and 4,080 ms. A seek to 1 ms without ID3 causes `IllegalArgumentException` in Java. Rust clamps the byte to zero. A Xing seek to 5,000 ms does give index 123, outside the table of 100. On the LAME signal of 192,000 samples per channel, Java returns 191,232 of them, Rust 192,000, offset +47 after accounting for delay and padding. |
| CNT-090 to CNT-098, COD-007 to COD-010 | The AAC delay measured on Java is 720 samples at 48 kHz and 480 at 32 kHz, i.e. 15 ms. The HE profiles are recognized in ADTS and M4A. The first altered frame returns `Expected decoding to halt, got: 5`. A TS packet corrupted in the middle of a frame lets Java continue up to 181,248 samples per channel. An inserted byte cuts the signal at 70,656. Rust returns 182,272 and 71,680 of them respectively. |
| PL-009 to PL-014 | **Confirmed in Java** for lists of 10, 11, 25 and 49 entries. The choice is 1, 11, 22 and 44 respectively. Rust favors `File1` and keeps the last value of a repeated key. The tests also include letter case, empty lists, CR-only line endings and the BOM. |

For a request of 1,234 ms, both players report the same points on the following signals.

| WAV | MP3 CBR | WebM Opus | WebM Vorbis | Classic MP4 | Indexed fMP4 | FLAC without table | FLAC with table |
|---:|---:|---:|---:|---:|---:|---:|---:|
| 1,234 | 1,224 | 1,241 | 1,247 | 0 | 1,002 | 0 | 938 |

## Scope

The results cover the constructed inputs and the paths exercised. The native codes for every possible corruption, exotic metadata, the effect of the AAC limiter on high peaks and files of several GiB are not qualified. The Rust decoder may resume on a different packet than the native library. Non-seekable inputs depend on the source's ability to reopen the stream after a probe that goes past the buffered bytes. HTTP transport, HLS playback, resets in the player, WebSocket events and voice output belong to other work packages.
