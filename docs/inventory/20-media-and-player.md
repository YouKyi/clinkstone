# 20. Media and player (lavaplayer 2.2.7)

Functional inventory of the "media and player" part of lavaplayer, as Lavalink 4.3.0 uses it. It is the reference for the Rust rewrite: each line describes an observable behavior, with its values, order and exact texts.

**Sources read**: lavaplayer, tag `2.2.7` (commit `943194644f4025f7e753c2a8b6a246a5c2460a35`); Lavalink, tag `4.3.0` (commit `cb2b3b4ad3a302f2c0f511d5ec04788657e2d133`), for context only; the real `Lavalink.jar` 4.3.0, read without running it, for the texts of the Java libraries and the default settings of the C libraries.

**Outline**: detection and containers (`CNT`, sections 1 and 2), playlists and HLS (`PL`, 3), codecs and audio processing (`COD`, 4), player (`PLY`, 5), error texts (6), pitfalls with a keep, fix or either verdict (7), native libraries and unchecked points (8).

**Conventions**

- Short paths: relative to `main/src/main/java/com/sedmelluq/discord/lavaplayer/`. `natives/build.gradle` and `natives/connector/…` are relative to the lavaplayer root. `LL:` means `LavalinkServer/src/main/java/lavalink/server/`.
- "Unknown" for a duration means `9223372036854775807` (`Long.MAX_VALUE`), a value visible as is in `info.length`.
- Errors: `SEVERITY` "exact text". These are the lavaplayer texts. **Where the client sees them depends on the moment:**
  - On load, `/v4/loadtracks` answers 200 with `loadType` = `error`, `message` = "Something went wrong while looking up the track." and `severity` = `fault`, whatever the error (observed). The text and cause given in this file appear only in `causeStackTrace`, on `Caused by:` lines (read in the code, the record is truncated before them). `PATCH` with `identifier`: 400 and the same generic message. Details: SRC-012, SRC-013 and SRC-020 in `30-sources.md`.
  - During playback, `TrackExceptionEvent` carries the text directly, the severity in lowercase, and `cause` = `toString()` of the root cause, so **with the Java class name** (PLY-073).
- "Observed": seen on the real 4.3.0 server (record of December 26, 2026).
- "Inferred": consequence established by following the code, not observed at run time. "NOT CHECKED": point that the source alone does not settle.
- The gaps in the numbering are intentional. A published ID no longer changes; an added line takes a free number.
- Neighboring scope: the binary encoding of tracks and the sources (YouTube, SoundCloud…) are described in other inventories. They are cited here only if they change the behavior of a container or of the player.

---

## 1. Container detection

Only the `http` and `local` sources go through detection. A probe receives the stream positioned at 0 and answers: "not me", "recognized but rejected", "recognized", or "see this other reference".

| ID | Feature | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| CNT-001 | Probe order | `wav`, `matroska/webm`, `mp4`, `flac`, `ogg`, `m3u`, `pls`, `plain`, `mp3`, `adts`, `mpegts-adts`, then the probes added by plugins, in their registration order. The first non-null answer wins. | container/MediaContainer.java:22-32 ; container/MediaContainerRegistry.java:28-36 ; LL:config/AudioPlayerConfiguration.kt:114 | rest-diff: one file per format, plus ID3 followed by ADTS |
| CNT-002 | Two passes depending on the hints | Pass 1: only the probes whose hint matches. Pass 2: all the others. In each pass, the order of CNT-001 is kept. | container/MediaContainerDetection.java:52-86 | rest-diff: ADTS named `.aac`, WAV named `.mp3` |
| CNT-003 | Origin of the hints | HTTP: only the `Content-Type` header, **the whole raw value** (`audio/mpeg; charset=x` therefore matches nothing), never the URL extension. Local file: only the extension (text after the last dot of the name), never a MIME type. | source/http/HttpAudioSourceManager.java:133 ; source/local/LocalAudioSourceManager.java:54-58 | rest-diff: same MP3 with three `Content-Type` |
| CNT-004 | Hint table | `mp3`: MIME `audio/mpeg`, extension `mp3`. `adts`: MIME `audio/aac`, extension `aac`. `mpegts-adts`: extension `ts` only. Case-insensitive comparison; a hint that is present and different removes the probe from pass 1. All the other probes ignore the hints. | container/mp3/Mp3ContainerProbe.java:34-38 ; container/adts/AdtsContainerProbe.java:31-35 ; container/mpegts/MpegAdtsContainerProbe.java:30-32 | unit: hint → probe table |
| CNT-005 | Head buffer | The first 1024 bytes are loaded by **a single** read call (it may return fewer) and replayed to each probe. Beyond that, the probe reads the real stream. Return to 0 before each probe: on an HTTP stream without `Content-Length`, going back after passing the head reopens the connection. | container/MediaContainerDetection.java:28,56-57 ; tools/io/SavedHeadSeekableInputStream.java:40-45,82-90 | rest-diff: endless stream without `Content-Length`, count the connections |
| CNT-006 | Failing probe | Any exception in a probe is swallowed (log, warn level: `Attempting to detect file with container {} failed.`) and the next probe is tried. A damaged file therefore ends up as "Unknown file format."; the real reason exists only in the log. | container/MediaContainerDetection.java:88-97 | rest-diff: WAV truncated in the header |
| CNT-007 | Nothing matches | `COMMON` "Unknown file format.", null cause. Observed as errors: empty file, 5000 random bytes, `ID3` followed by 300 null bytes. | source/ProbingAudioSourceManager.java:34-35 | rest-diff: PNG file |
| CNT-008 | Recognized but rejected | Detection **stops** (the next probes are not tried). `COMMON`, message = reason given by the probe (CNT-034, CNT-048, CNT-049, PL-008, PL-012, PL-014), null cause. | source/ProbingAudioSourceManager.java:36-37 | rest-diff: video WebM without audio |
| CNT-009 | Read failure outside a probe | `SUSPICIOUS` "Could not read the file for detecting file type." (failure to load the head or to return to 0). An already formed `FriendlyException` is not rewrapped. | container/MediaContainerDetection.java:64-66 | rest-diff: server that cuts off after the headers |
| CNT-010 | Signature comparison | Byte by byte, `-1` = any value, then return to the original position. End of stream = no match. | container/MediaContainerDetection.java:108-140 | unit: truncated signatures |
| CNT-011 | `probeInfo` produced | Probe name alone when it has no parameter, otherwise `name\|parameters`. Possible values: `wav`, `matroska/webm`, `mp4`, `flac`, `ogg`, `mp3`, `adts`, `mpegts-adts`, `m3u\|hls-outer`, `m3u\|hls-inner`. `pls` and `plain` never produce a track. The client reads it in `pluginInfo` (observed: `"pluginInfo":{"probeInfo":"wav"}`). | source/ProbingAudioSourceManager.java:22,48-53 ; container/playlists/M3uPlaylistContainerProbe.java:34-35 | rest-diff: `probeInfo` read back after decoding `encoded` |
| CNT-012 | `probeInfo` read back | Split at the first `\|`. Name compared exactly. Unknown name: no track (decoding returns `null`). The container is **not** re-detected at playback: the track is opened with the recorded probe, and content that has become different fails at playback. | source/ProbingAudioSourceManager.java:55-68 ; container/MediaContainerRegistry.java:14-22 | rest-diff: `encoded` with a made-up probe name |
| CNT-013 | Default values | Title `Unknown title`, author `Unknown artist`, unknown duration. | container/MediaContainerDetection.java:22-23 ; track/info/AudioTrackInfoBuilder.java:148-163 | rest-diff: MP3 without tags |
| CNT-014 | Metadata priority | From weakest to strongest: default values, title of the reference (from a playlist), icy headers, container tags. A null value replaces nothing; an **empty** string replaces. Applies to `mp4`, `flac`, `ogg`, `mp3`, `adts`, `mpegts-adts`, `m3u`. | track/info/AudioTrackInfoBuilder.java:109-163 | rest-diff: tagged MP3 served with icy headers |
| CNT-015 | Two formats apart | `wav`: title of the reference or default value, author always `Unknown artist`, icy headers ignored. `matroska/webm`: tags of the file or default values, title of the reference **and** icy headers ignored. | container/wav/WavContainerProbe.java:48-57 ; container/matroska/MatroskaContainerProbe.java:63-67 | rest-diff: WAV and WebM referenced by a PLS with a title |
| CNT-016 | Icy headers | Title = `icy-description`, otherwise `icy-url`. Author = `icy-name`. Read once, on load. `Icy-MetaData` is not requested and `icy-metaint` is not handled: no title during broadcast. | tools/io/PersistentHttpStream.java:93-101,299-309 | rest-diff: simulated radio with the three headers |
| CNT-017 | `identifier` and `uri` | Both equal to the identifier of the loaded reference: the **final** URL after redirects, or the local path as requested. `icy://host/x` becomes `http://host/x`. | track/AudioReference.java:60-67 ; source/http/HttpAudioSourceManager.java:99-106 | rest-diff: URL with two redirects |
| CNT-018 | `isStream`, `isSeekable` | Unless given explicitly, `isStream` = unknown duration. `isSeekable` = opposite of `isStream`. Explicit value: `wav` and `matroska/webm` always `false`; `mp3` = "not seekable" (CNT-086). `length` may change at the start of playback (PLY-048). | track/info/AudioTrackInfoBuilder.java:126-139 ; track/BaseAudioTrack.java (`isSeekable`) | rest-diff: one file of each format, with and without `Content-Length` |
| CNT-019 | Artwork and ISRC | `artworkUrl` is always `null` for files and direct URLs: no embedded image is read. `isrc`: read in MP3 (`TSRC`), OGG (`ISRC`), Matroska (`ISRC`); `null` for WAV, FLAC, MP4, ADTS, MPEG-TS. | container/mp3/Mp3TrackProvider.java:377-385 ; container/ogg/OggMetadata.java:55-63 ; container/matroska/MatroskaContainerProbe.java:67 ; container/flac/FlacContainerProbe.java:48-52 | rest-diff: same song tagged in each format |
| CNT-020 | HTTP opening | Accepted codes: 200, 203, 206. 404: no result (`{"loadType":"empty","data":null}`, observed), not an error. Other code: `COMMON` "That URL is not playable.", cause `java.lang.IllegalStateException: Status code N`. Network error: `SUSPICIOUS` "Connecting to the URL failed.". Malformed URL: `COMMON` "Not a valid URL.". | source/http/HttpAudioSourceManager.java:108-138 ; tools/io/HttpClientTools.java:154-157 | rest-diff: 204, 401, 404, 500, closed port, URL with a space |
| CNT-021 | HTTP redirects | 301, 302, 303, 307 with `Location`: the target (resolved against the requested URL) becomes a new reference **without a title**: the title from a playlist is lost. 308 is not followed: "That URL is not playable.". `Location` with a forbidden character (a space, for example): load failure, cause `java.lang.IllegalArgumentException`. Global limit: PL-016. | source/http/HttpAudioSourceManager.java:123-126 ; tools/io/HttpClientTools.java:118-148 | rest-diff: 301, 307, 308, relative `Location`, then with a space |
| CNT-022 | HTTP resume | During playback, position > 0: `Range: bytes=N-`. Codes ≥ 500 on connection: a second immediate attempt. Other code: `java.lang.RuntimeException: Not success status code: N`. Recoverable dropped connection ("Connection reset", "Read timed out", premature end…): one reconnection at the current position, per read. Default timeouts 3000 ms (connection, wait, socket). | tools/io/PersistentHttpStream.java:83-111,147-195 ; tools/io/HttpClientTools.java:40-45,211-255 | voice-diff: server that cuts off in the middle of the file |
| CNT-023 | Moving in the stream | Forward by at most 512 KiB over HTTP: bytes are read and discarded. Further or backward: new `Range` request if `Content-Length` is known, otherwise reopen at 0 then read. Local file: direct positioning. End of stream during a skip: `EOFException` "Cannot skip any further.". A server that ignores `Range` and answers 200 from byte 0 is not detected: the bytes of the beginning are taken for those of the target (observed; NET-045). | tools/io/SeekableInputStream.java:60-102 ; tools/io/PersistentHttpStream.java:32,83-101,279-288 ; source/local/LocalSeekableInputStream.java:31-32,107-111 | voice-diff: seek of 100 kB then of 10 MB, request log, then server without `Range` |
| CNT-099 | Shoutcast server | The status line `ICY 200 OK` is accepted as HTTP/1.0. Twelve junk lines before the status line (11 pass, observed): `SUSPICIOUS` "The server is giving us garbage.", null cause. `COMMON` "ICY protocol is not supported." exists in the code but is not reachable. A strict HTTP client rejects this status line. Same subject: NET-010, NET-011. | tools/http/ExtendedHttpClientBuilder.java:164-204 | rest-diff: raw server answering `ICY 200 OK`, then 15 junk lines |
| CNT-100 | Redirect that appears after loading | During playback, the recorded URL is reopened **without following redirects**: a 302 gives `FAULT` "Something broke when playing the track.", cause `java.lang.RuntimeException: Not success status code: 302`, then end `loadFailed`. Same subject: SRC-048. | source/http/HttpAudioTrack.java:49-57 ; source/http/HttpAudioSourceManager.java:50-55 ; tools/io/PersistentHttpStream.java:83-91 | ws-diff: URL served as 200 on load, as 302 at playback |
| CNT-024 | Local opening | Existing path, regular and readable file, otherwise no result (the next source is tried). `SUSPICIOUS` "Failed to open file for reading." exists in the code but is not reachable (SRC-093). During playback, file gone: `FAULT` "Something broke when playing the track.", cause `java.io.FileNotFoundException: {path} (…)`, the end of the text coming from the system. | source/local/LocalAudioSourceManager.java:37-62 ; source/local/LocalSeekableInputStream.java:31-41,83-89 ; source/local/LocalAudioTrack.java:44-48 | rest-diff then ws-diff: directory, file without permission, file deleted after loading |

---

## 2. Containers

Rules common to all formats, to read before the tables:

- End of file: no container calls `flush()` on the audio chain (exhaustive search for `.flush()`). The samples that do not fill a 20 ms frame, and the tail of the resampler, are **lost** (see COD-038).
- The priming and ending samples added by encoders ("gapless") are not removed by the Java code. For MP3, mpg123 has this option enabled (COD-006).
- In the tables, "seek" means moving in the track; "requested" the wanted position; "provided" the position where the container actually resumed. The difference is decoded then discarded (COD-036).

### 2.1 WAV (`wav`)

| ID | Feature | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| CNT-025 | Signature and information | `RIFF????WAVE` at byte 0. The `LIST`/`INFO` and `id3 ` chunks are not read. `isStream` = `false`. | container/wav/WavFileLoader.java:18 ; container/wav/WavContainerProbe.java:39-58 | rest-diff: WAV with `LIST INFO` |
| CNT-026 | Chunks | Sequential reading, size as unsigned 32-bit little-endian. `fmt ` is read, the others are skipped, `data` stops the parsing. The padding byte of an odd-sized chunk is **not** skipped: the file becomes unreadable ("Unknown file format."), or passes for an MP3 if its bytes look like one (observed). With us the padding is skipped and the audio is exact. RF64 and W64 rejected (different signature). | container/wav/WavFileLoader.java:36-63 | rest-diff: odd-sized `LIST` chunk before `data` |
| CNT-027 | Accepted formats | Code 1 (PCM), or 0xFFFE (extensible) with the PCM subformat `01000000 0000 1000 8000 00aa00389b71`. 1 to 16 channels, 100 to 384000 Hz, 16, 24 or 32 bit integers. | container/wav/WavFileLoader.java:19,127-139 | pcm-diff: extensible 24 bits, 48 kHz, 6 channels |
| CNT-028 | Formats rejected on load | 8 bits, float (code 3), A-law, µ-law, ADPCM, 64 bits. The probe exception is swallowed: the reason returned is "Unknown file format.", the real one is only in the log. | container/wav/WavFileLoader.java:127-151 ; container/MediaContainerDetection.java:93-96 | rest-diff: 8-bit WAV, float 32 WAV |
| CNT-029 | Alignment | Block size between `channels × bytes` and this minimum + 32, and a multiple of the bytes per sample. Padding between blocks accepted in 16 bits, but **wrongly skipped**: for P padding bytes, reading only advances by P/2 bytes, so everything shifts and the audio is wrong (bug). In 24 and 32 bits playback fails: `java.lang.IllegalStateException: Cannot process N-bit PCM with padding!`. | container/wav/WavFileLoader.java:141-151 ; container/wav/WavTrackProvider.java:92-113 ; container/wav/WavFileInfo.java:59-61 | unit: 16 and 24 bits with 2 padding bytes |
| CNT-030 | Duration | `(data size / block size) × 1000 / rate`, integer divisions. The announced size is trusted without checking the file: `0xFFFFFFFF` (recording not finalized, ffmpeg pipe output) gives a wrong duration, not a stream. Size 0: duration 0 and no audio. | container/wav/WavFileLoader.java:124 ; container/wav/WavFileInfo.java:53 ; container/wav/WavTrackProvider.java:139-142 | rest-diff: `ffmpeg -f wav -` with size 0xFFFFFFFF |
| CNT-031 | Playback | Packets of 4096 blocks. 24 and 32 bits: the 16 most significant bits are kept (truncation, no dithering). | container/wav/WavTrackProvider.java:20,115-142 | pcm-diff: 24-bit ramp |
| CNT-032 | Seek | Direct and exact: `start + (t × rate / 1000) × block size`, provided = requested. Past the end: normal end of the track. | container/wav/WavTrackProvider.java:54-62,139-142 | voice-diff: seek to 1234 ms and past the end |
| CNT-033 | File shorter than announced | `EOFException` at end of file: TrackException `FAULT` "Something went wrong when decoding the track.", then end `finished`. The last incomplete packet (up to 4096 blocks) is lost. | container/wav/WavTrackProvider.java:69-83,129-137 | ws-diff: WAV truncated by half |

Internal messages of the WAV parsing, visible only if the file changes between load and playback (cause of a "Something broke when playing the track."): "Not a WAV header.", "Invalid audio format N, must be 1 (PCM) or 65534 (WAVE_FORMAT_EXTENSIBLE)", "Invalid subformat [1, 0, …]" (signed bytes), "Invalid channel count: N", "Invalid sample rate: N", "Unsupported bits per sample: N", "Block align is not valid: N", "Block align is not a multiple of bits per sample: N", "Negative sample area size: N" (container/wav/WavFileLoader.java:37-39,127-150).

### 2.2 Matroska and WebM (`matroska/webm`)

| ID | Feature | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| CNT-034 | Signature and rejection | `1A 45 DF A3` at byte 0. `DocType` must be `matroska` or `webm`. Without a readable audio track: `COMMON` "No supported audio tracks present in the file.". | container/matroska/MatroskaContainerProbe.java:35,49-61 ; container/matroska/MatroskaStreamingFile.java:115-129 | rest-diff: MKV with AC-3 only |
| CNT-035 | Accepted codecs | **Exact** identifiers `A_OPUS`, `A_VORBIS`, `A_AAC`. Rejected: `A_FLAC`, `A_MPEG/L3`, `A_PCM/*`, `A_AC3`, and the old `A_AAC/MPEG4/…`. | container/matroska/MatroskaContainerProbe.java:31-36,70-78 | rest-diff: MKA with FLAC, MP3, AAC |
| CNT-036 | Chosen track | The first Opus track encountered. Without Opus: the **last** Vorbis or AAC track of the file (each compatible track replaces the previous one). Language and "default" flag ignored. | container/matroska/MatroskaAudioTrack.java:85-102 | pcm-diff: MKV with two different AAC tracks |
| CNT-037 | Metadata | Title: the first one encountered in file order, between the `Title` element of `Info` and the `TITLE` tags; an empty title encountered first blocks the following ones. Author: last `ARTIST` tag. ISRC: last `ISRC` tag. Names compared case-insensitively, values in UTF-8, empty string = missing. The level targeted by the tag (track, album, chapter) is ignored, `TagName` must precede `TagString`. | container/matroska/MatroskaStreamingFile.java:53-63,395-409,423-468 | rest-diff: tags before and after the data |
| CNT-038 | Parsing scope | Reads the segment elements **up to the first `Cluster`**: tags, tracks or index placed after it are ignored on load (tools often place `Tags` at the end). `Segment` must be the second element of the file. | container/matroska/MatroskaStreamingFile.java:93-152 | rest-diff: `Tags` at the end of the file |
| CNT-039 | Duration | `Duration` element truncated to an integer, **without multiplying by `TimecodeScale`** (read but never used): exact only for the 1 ms scale. Missing: `length` = 0, `isStream` = `false`. Copied into `length` at the start of playback (PLY-048). | container/matroska/MatroskaStreamingFile.java:24,43-48,399-402 ; container/matroska/MatroskaContainerProbe.java:66-67 | rest-diff: `TimecodeScale` 100000, and file without `Duration` |
| CNT-040 | Seek | `Cues` index, read before the data or reached through `SeekHead` at the first seek (one more HTTP request). Last point ≤ requested, then start of the cluster; the earlier blocks are skipped. Without a usable index (case of an MKV whose index covers only the video): back to the first cluster and read of the whole file up to the target. Provided = timestamp of the first block kept. | container/matroska/MatroskaStreamingFile.java:181-241,249-299,376-393 | voice-diff: WebM with and without `Cues` |
| CNT-041 | Index weaknesses | Position read outside the index: `IllegalStateException` "The element here should be cue.". Track number higher than the number of tracks: `ArrayIndexOutOfBoundsException` (on load if `Cues` precedes the data, otherwise at the first seek, see PLY-040). Units assumed to be ms (same flaw as CNT-039). | container/matroska/MatroskaStreamingFile.java:227-234,264-267 | voice-diff: extracted audio keeping track number 2 |
| CNT-042 | Unhandled sizes | The size of an element is reduced to signed 32 bits. "Unknown" size (live WebM) or segment of 2 to 4 GiB: "Current position is beyond this element" at the probe, hence "Unknown file format.". Above 4 GiB, the size is taken modulo 4 GiB: the file may be accepted, but playback stops too early (inferred). Invalid EBML size: "More than 4 bytes for length, probably invalid data". | container/matroska/format/MatroskaFileReader.java:37-64 ; container/matroska/MatroskaStreamingFile.java:320-322 ; container/matroska/format/MatroskaEbmlReader.java:71-86 | rest-diff: live WebM; 3 GiB MKV |
| CNT-043 | Blocks and lacing | `SimpleBlock` and `BlockGroup`. EBML and fixed lacing correct; Xiph lacing wrong for a frame of exactly 255 bytes, or of 510 and more. Block with a negative timestamp discarded. Track encryption and compression ignored. | container/matroska/format/MutableMatroskaBlock.java:71-160 ; container/matroska/MatroskaStreamingFile.java:376-393 | unit: laced blocks, frames of 255, 300 and 600 bytes |
| CNT-044 | Opus | Sample rate and channels taken from the `Audio` element. Omitted element (Matroska default value not applied) = 0: failure at playback. `CodecDelay`, `SeekPreRoll` and the `OpusHead` header are ignored. Direct passthrough of packets: COD-021. | container/matroska/MatroskaOpusTrackConsumer.java:20-23 ; container/matroska/format/MatroskaFileTrack.java:162-181 | voice-diff: stereo 48 kHz WebM Opus |
| CNT-045 | Vorbis | The three headers come from `CodecPrivate`: first byte ≠ 2 → "Unexpected lacing count." inside "Reading Vorbis header failed.". Sample rate and channels of the `Audio` element. Channels omitted: value read back at the wrong place, hence wrong. | container/matroska/MatroskaVorbisTrackConsumer.java:48-106 | pcm-diff: stereo 44.1 kHz WebM Vorbis |
| CNT-046 | AAC | Configuration = `CodecPrivate` as is (8 bytes at most, COD-008). Missing: exception at playback. | container/matroska/MatroskaAacTrackConsumer.java:76-78 | pcm-diff: MKA AAC-LC |

Other playback message: `IllegalStateException` "No supported audio tracks in the file." (container/matroska/MatroskaAudioTrack.java:69). Cut file: `java.io.EOFException` without a message (container/matroska/format/MutableMatroskaBlock.java:54 ; container/matroska/format/MatroskaEbmlReader.java:39). Internal messages, swallowed by the probe: "Unable to scan for EBML elements", "EBML Header not the first element in the file", "Segment not the second element in the file: was X (N) instead", "Error: DocType is not matroska, "X"" (container/matroska/MatroskaStreamingFile.java:96,102,110,123).

### 2.3 MP4, M4A and fragmented MP4 (`mp4`)

| ID | Feature | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| CNT-047 | Signature | `00 00 00 ?? 66 74 79 70` at byte 0: `ftyp` box first, shorter than 256 bytes. A QuickTime file starting with `moov`, `wide` or `mdat` is not recognized. | container/mpeg/MpegContainerProbe.java:27,41 | rest-diff: M4A, MOV without `ftyp` |
| CNT-048 | Accepted codec | First track of type `soun` whose **first** `stsd` entry is `mp4a`. Otherwise `COMMON` "No supported audio format in the MP4 file.": ALAC, Opus, FLAC, AC-3, `.mp3` rejected. | container/mpeg/MpegContainerProbe.java:50-54,77-85 | rest-diff: M4A ALAC, MP4 Opus |
| CNT-049 | Unreadable structure | Neither fragments nor tables: `COMMON` "MP4 file uses an unsupported format.". Incomplete tables (one of `stts`, `stsc`, `stsz`, `stco`/`co64` missing): exception swallowed, "Unknown file format.". | container/mpeg/MpegContainerProbe.java:57-61 ; container/mpeg/reader/standard/MpegStandardFileTrackProvider.java:38-60,239-242 | rest-diff: MP4 without `stsz` |
| CNT-050 | Box order | Top-level reading up to: the end of a `sidx`, or the start of an `mdat` or `free` **after** `moov`, or an `emsg` after `moov`. The box that stops the parsing is skipped (CNT-101). `moov` at the end of the file accepted (the `mdat` is skipped, one `Range` request over HTTP). A `free` placed between `moov` and `sidx` loses the index. | container/mpeg/MpegFileLoader.java:50-72,138-150 | rest-diff: M4A not optimized for the web |
| CNT-051 | Metadata | Title `©nam`, author `©ART`, in `moov/udta/meta/ilst`, UTF-8 (type 1) value only. `covr` artwork, ISRC, `aART` and QuickTime metadata not read. | container/mpeg/MpegFileLoader.java:90-136 | rest-diff: tagged M4A with artwork |
| CNT-052 | AAC configuration | `esds` → decoder configuration (8 bytes at most). Missing, too long, or QuickTime `stsd` version 1 or 2: AAC-LC with the sample rate and channels of `stsd`. Other object type in `mp4a` (MP3): accepted on load, decoding failure. | container/mpeg/MpegFileLoader.java:207-291 ; container/mpeg/MpegAacTrackConsumer.java:90-96 | pcm-diff: HE-AAC v2 in M4A |
| CNT-053 | Duration, classic MP4 | Sum of the `stts` durations × 1000 / `mdhd` scale. `mvhd`, `mdhd.duration` and the `elst` edit list are ignored: the AAC priming stays audible and counted. At the start of playback, this duration replaces `length` (PLY-048). From three `stts` entries on, the computation is wrong: the sample counter is never reset to zero, so an intermediate entry is left as soon as the **total** number of samples read reaches its own count. | container/mpeg/reader/standard/MpegStandardFileTrackProvider.java:62-65,239-264,314-333 | rest-diff: M4A with `elst`, then with three different `stts` entries |
| CNT-054 | Seek, classic MP4 | To the start of the *chunk* containing the target; provided = timestamp of the chunk. Target ≥ duration: position at the end, normal end. | container/mpeg/reader/standard/MpegStandardFileTrackProvider.java:86-104 | voice-diff: seek to the middle and past the end |
| CNT-102 | MP4 larger than 2 GiB | `stco` offsets read as **signed** 32-bit integers: above 2 GiB they become negative. Local file: `FAULT` "Something went wrong when decoding the track.", cause `java.lang.IllegalArgumentException`. HTTP: no `Range` is sent for a negative position, the start of the file is read instead of the audio (inferred). `co64` is correct. | container/mpeg/reader/standard/MpegStandardFileTrackProvider.java:67-83,189-207 ; tools/io/PersistentHttpStream.java:93-101 | voice-diff: 3 GiB MP4 movie with `stco` tables |
| CNT-055 | Fragmented: recognition | `mvex/trex` present: fragmented mode is used, even if tables exist. | container/mpeg/reader/fragmented/MpegFragmentedFileTrackProvider.java:116-120 ; container/mpeg/MpegFileLoader.java:156-164 | rest-diff: fMP4 with and without `sidx` |
| CNT-056 | Fragmented: duration | With `sidx`: sum of the durations × 1000 / scale. Without `sidx`: unknown, so `isStream` = `true` and no seek. `mehd` ignored. `firstOffset` and hierarchical indexes ignored. One `sidx` per segment (DASH files): only the first counts, `length` is that of the first segment and a seek does not go past it, but playback goes to the end (inferred). | container/mpeg/reader/fragmented/MpegFragmentedFileTrackProvider.java:101-108,128-155 | rest-diff: `ffmpeg -movflags frag_keyframe+empty_moov` |
| CNT-101 | Fragmented: first fragment lost | Without `sidx`, and without `free` or `emsg` after `moov`, the header parsing stops at the first `mdat` **and skips it**: playback starts at the second fragment. The beginning of the song is missing, `position` still starts from 0. A file with a single fragment ends at once with `finished`, with no audio and no exception (inferred). | container/mpeg/reader/MpegReader.java:259-274 ; container/mpeg/MpegFileLoader.java:50-72,138-150 ; container/mpeg/reader/fragmented/MpegFragmentedFileTrackProvider.java:50-58 | pcm-diff: fMP4 without `sidx`, one then three fragments |
| CNT-057 | Fragmented: seek | Last `sidx` segment whose start ≤ requested; provided = `tfdt` of the first fragment. Past the end: last segment, decoded then discarded, normal end. | container/mpeg/reader/fragmented/MpegFragmentedFileTrackProvider.java:77-99,157-164 | voice-diff: fMP4 with `sidx` |
| CNT-058 | Fragmented: limits | `mdat` expected right after `moof`. Only the last `trun` of a `traf` is read. Default size read in `tfhd`, not in `trex`; missing from both `trun` and `tfhd`: `NullPointerException`. Data offset relative to the start of `moof`. A `moof` without the audio track (audio and video in separate fragments): `NullPointerException`, hence "Something went wrong when decoding the track.". | container/mpeg/reader/fragmented/MpegFragmentedFileTrackProvider.java:50-74,166-241 ; container/mpeg/reader/fragmented/MpegTrackFragmentHeader.java:92-139 | pcm-diff: fMP4 with two `trun` |
| CNT-059 | Playback errors | `SUSPICIOUS` "Unknown MP4 format.". `SUSPICIOUS` "The audio codec used in the track is not supported, options:\n" followed by one line `type\|codec\n` per track. `FAULT` "Something went wrong when loading an MP4 format track.". Reached if the content has changed since loading. File cut in the data: `FAULT` "Something went wrong when decoding the track.", cause `java.io.EOFException: Length to read: N actual: M`. | container/mpeg/MpegAudioTrack.java:46-48,65-69,77-79 ; container/mpeg/MpegAacTrackConsumer.java:67-76 | ws-diff: MP4 `encoded` pointing to an ALAC, then truncated M4A |

### 2.4 FLAC (`flac`)

| ID | Feature | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| CNT-060 | Signature and metadata | `fLaC` at byte 0 (an ID3 tag in front prevents it). `TITLE`, `ARTIST`: keys uppercased, UTF-8, the last value wins. ISRC and artwork not read. | container/flac/FlacContainerProbe.java:25-55 ; container/flac/FlacMetadataReader.java:68-87 | rest-diff: tagged FLAC, lowercase keys |
| CNT-061 | Duration | `samples × 1000 / rate` of the STREAMINFO block. Number of samples at 0 (continuous encoding): `length` = 0 and `isStream` = `false`. | container/flac/FlacTrackInfo.java:50 | rest-diff: `ffmpeg -f flac -` |
| CNT-062 | Decoding | Decoder written in Java, no library. 1 to 8 channels, 4 to 24 bits reduced to 16 bits (shift, hence truncation). CRC-8 and CRC-16 checksums ignored. The "32 bits" size code (RFC 9639) is rejected. | container/flac/frame/FlacFrameReader.java:117-149 ; container/flac/frame/FlacFrameHeaderReader.java:115-141 | pcm-diff: 8, 16, 24 bits; left/side stereo |
| CNT-063 | Frames | Sync searched byte by byte (`FF`, then byte & `FE` = `F8`). Sample rate, channels or size different from STREAMINFO: `java.lang.IllegalStateException: Invalid value N for sample rate, should match value M in stream.` (same for "channel count", "bits per sample"). End between two frames: normal end; in the middle of a frame: decoding error. | container/flac/frame/FlacFrameReader.java:64-76 ; container/flac/frame/FlacFrameHeaderReader.java:121 | ws-diff: FLAC truncated in the middle of a frame |
| CNT-064 | Seek | SEEKTABLE table: binary search, greatest point ≤ requested. Without a table: back to the start and decoding of **everything** before the target. The discarded decoding can exceed the stuck threshold on a long file. | container/flac/FlacTrackProvider.java:72-106 | voice-diff: 1 h FLAC with and without a table |

Internal messages: "Not a FLAC file", "Wrong metadata block, should be stream info.", "Invalid stream info block size.", "Invalid value N for block size", "Invalid number of leading ones in UTF encoded integer", "Invalid content of payload byte, first bits must be 1 and 0.", "Subframe header must start with 0 bit.", "Invalid subframe type.", "Invalid residual coding method N", "Bit stream needs more bytes" (EOFException) (container/flac/FlacFileLoader.java:37 ; container/flac/FlacMetadataReader.java:31,33 ; container/flac/frame/).

### 2.5 OGG (`ogg`)

| ID | Feature | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| CNT-065 | Signature, never a rejection | `OggS` at byte 0. The track is **always** accepted, even if parsing fails (warn log: `Failed to collect additional information on OGG stream.`): an unknown codec (Speex, Theora) gives a valid track of unknown duration, `isStream` = `true`, which fails only at playback. | container/ogg/OggContainerProbe.java:37-53 | rest-diff then ws-diff: OGG Speex |
| CNT-066 | Codecs | First packet: `Opus` (`OpusHead`), `7F 46 4C 41` (FLAC in OGG), `01 76 6F 72` (Vorbis). Other: `java.lang.IllegalStateException: Unsupported track in OGG stream.`. | container/ogg/OggTrackLoader.java:15-61 | pcm-diff: OGG Opus, Vorbis, FLAC |
| CNT-067 | Metadata | `TITLE`, `ARTIST`, `ISRC`: keys uppercased, last value wins. The planned size limits (60 kB kept, 128 kB for Vorbis, 120 MB read) never apply, for lack of an updated counter: tags placed after a large artwork are read. | container/ogg/OggMetadata.java:15-63 ; container/ogg/vorbis/VorbisCommentParser.java:12-45 ; tools/io/DirectBufferStreamBroker.java:77-100 | rest-diff: Opus with 300 kB artwork before `TITLE` |
| CNT-068 | Duration | Only if the stream is seekable: page marked "last" searched in the last 10240 then 65307 bytes. Duration = granule × 1000 / sample rate. No marked page: unknown, so `isStream` = `true`. FLAC in OGG: STREAMINFO first. Chained streams: granule of the **last** link only. | container/ogg/OggPacketInputStream.java:19-20,347-377 ; container/ogg/OggPageScanner.java:40-63 ; container/ogg/opus/OggOpusCodecHandler.java:68-76 | rest-diff: truncated file, chained file |
| CNT-069 | Opus sample rate | The "original" sample rate of `OpusHead` (byte 12) is wrongly used for the duration, the decoder and the chain. At 48000 all is well. At 44100 (output of `opusenc` on a CD): wrong duration, then TrackException, cause `java.lang.IllegalStateException: Failed to create a decoder instance with sample rate 44100 and channel count 2`. At 8000, 12000, 16000 or 24000 (voice notes): correct playback, but decoded and re-encoded, duration and seeks multiplied by 48000 / sample rate (16000: tripled, inferred). Other value: fails as at 44100. At 0: division by zero, unknown duration then failure. | container/ogg/opus/OggOpusCodecHandler.java:36-57,84-86 ; container/ogg/opus/OggOpusTrackHandler.java:38-41 ; natives/opus/OpusDecoder.java:26 | rest-diff then ws-diff: `opusenc` from 44.1 then 16 kHz |
| CNT-070 | Opus: ignored headers | Pre-skip, output gain, channel family and mapping table ignored. More than 2 channels: no multistream decoder, failure. | container/ogg/opus/OggOpusCodecHandler.java:36-44 | ws-diff: Opus 5.1 |
| CNT-071 | Startup cost | Seekable stream: **the whole file is read back into memory** before the first frame, to build the seek table (over HTTP: full download, then a new `Range` request). File of 2 to 4 GiB: failure, `java.lang.NegativeArraySizeException` (inferred). | container/ogg/OggPacketInputStream.java:320-337 | voice-diff: 50 MB OGG over HTTP, request log |
| CNT-072 | Seek | Binary search returning the **last probed index**, which may be past the target; index 0 replaced with 1 (the comments page). Timestamp of a point = end-of-page granule / (sample rate / 1000), **integer divisions** (44100 → 44, that is +0.23%), while playback resumes at the start of that page: the real audio is about one page (≈ 1 s) behind the announced position. Seek requested while the decoder reads the last page, that is about one second just before the last 5: the end mark is kept, the bytes of the new position are split like the old page. Wrong data, then TrackException, cause "Decoding failed with error N", "Stream is not positioned at a page header." or "Unsupported track in OGG stream." (inferred). | container/ogg/OggPacketInputStream.java:74-92,155-163,291-318 ; container/ogg/OggPageScanner.java:71-95 | voice-diff and pcm-diff: seeks to 1.5 s, 60 s, and 5.5 s before the end |
| CNT-103 | Start position | **Any non-zero start position makes the track fail**, as does a seek requested before the first audio, while the file is being read back (CNT-071). The move is executed before the audio chain is created: `FAULT` "Something went wrong when seeking to a position.", cause `java.lang.NullPointerException: …`, then end `loadFailed`. True for Opus, Vorbis and FLAC in OGG, over HTTP as well as local (inferred). Once the audio has started, seeks work. With us: start from the requested position. | container/ogg/OggAudioTrack.java:46-54,62-66 ; container/ogg/opus/OggOpusTrackHandler.java:28-41,60-67 ; container/ogg/vorbis/OggVorbisTrackHandler.java:68-69,97-104 ; container/ogg/flac/OggFlacTrackHandler.java:45-50,73-80 ; track/playback/LocalAudioTrackExecutor.java:243-248,363-396 | ws-diff: OGG Opus started with `position` 5000 |
| CNT-073 | End without a marked page | Truncated file or dropped radio: at the end, `java.lang.IllegalStateException: Cannot load the next track while the previous one has not been consumed.` → TrackException `FAULT` "Something went wrong when decoding the track.", then end `finished`. Inferred. | container/ogg/OggPacketInputStream.java:55-65,83-89,155-170 ; container/ogg/OggAudioTrack.java:62-73 | ws-diff: OGG truncated between two pages |
| CNT-074 | Chained streams (radio) | At each new link the audio chain is recreated: `position` **starts again from 0**. The handler of the first link is kept: initial sample rate, channels and codec apply to the following ones. In Vorbis, the same decoder receives the identification header of the first link and the setup header of the new one: 576 more samples at the junction (observed). Title not updated. | container/ogg/OggAudioTrack.java:46-73 ; container/ogg/vorbis/OggVorbisTrackHandler.java:54-70 | voice-diff: two concatenated Opus, then two concatenated Vorbis |
| CNT-075 | Pages | Checksum and serial number ignored: a multiplexed OGG (video + audio) is not demultiplexed. No resynchronization: `IllegalStateException` "Stream is not positioned at a page header.". | container/ogg/OggPacketInputStream.java:98-125 | ws-diff: OGG with junk bytes |
| CNT-076 | Playback errors | Input/output error during the frames: `FAULT` "Something went wrong when decoding the track.". While reading the Vorbis setup header or the headers of a following link: `SUSPICIOUS` "Stream broke when playing OGG track.". Empty file: `java.io.IOException: Stream terminated before the first packet.` inside "Something broke when playing the track.". | container/ogg/OggAudioTrack.java:42-73 ; container/ogg/opus/OggOpusTrackHandler.java:44-58 | ws-diff: OGG cut during the audio, then in the headers of a second link |

Internal messages: "Cannot start a new packet while the previous one has not been consumed.", "Unknown OGG stream version.", "Track finished in the middle of a packet.", "Stream ended in the middle of a packet.", "Underlying stream ended before the end of a packet." (EOFException), "Seek points have not been set.", "Track or stream end reached within an incomplete packet." (container/ogg/OggPacketInputStream.java:80,106,158,167,245,293,395); "First packet is not an OpusHead.", "No OpusTags packet in track.", "Opus comments header packet longer than allowed." (container/ogg/opus/OggOpusCodecHandler.java:80,92,95); "No comments packet in track.", "Vorbis comments header packet longer than allowed.", "End of track before header setup header." (container/ogg/vorbis/); "Native flac header not found.", "Track ended when more metadata was expected.", "Not enough bytes in packet." (container/ogg/flac/); "Ogg comments vendor length is negative.", "Invalid tag buffer - tag size field out of bounds.", "Ogg comments tag item length is negative." (container/ogg/vorbis/VorbisCommentParser.java:16-39). "Seek points have not been set.": seek on a FLAC in OGG served without `Content-Length`. Never reached, for lack of an updated counter (CNT-067): the two "… comments header packet longer than allowed." and "First packet is too large for any known OGG codec." (container/ogg/OggTrackLoader.java:48-50).

### 2.6 MP3 (`mp3`)

| ID | Feature | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| CNT-077 | Signature | `ID3` at byte 0, or a valid frame header within the first 1000 bytes. **A single** header is enough (the next frame is not checked): any binary file may be taken for an MP3. | container/mp3/Mp3ContainerProbe.java:41-50 ; container/MediaContainerDetection.java:24 | rest-diff: noise containing `FF FB 90 00` at byte 500 |
| CNT-078 | Valid header | 11 sync bits, version ≠ reserved, **layer III**, bitrate neither free nor 15, sample rate ≠ 3. Layers I and II rejected. | natives/mp3/Mp3Decoder.java:99-115 | unit: 256 header combinations |
| CNT-079 | Search for the first frame | After the tags, 2048 bytes at most, otherwise "Mp3 frame not found."; end of file: "File ended before the first frame was found.". At the probe these two errors lead to the next probe. | container/mp3/Mp3TrackProvider.java:77-89 ; container/mp3/Mp3FrameReader.java:44-80 | rest-diff: 3000 null bytes after ID3 |
| CNT-080 | ID3v2 tags | Two successive blocks at most: at the third, "Read more than 3 IDv3 blocks, file is possibly invalid". Versions 2.2 to 2.4 parsed, 2.5 skipped, other version: tag not skipped. ID3v1 and APE never read. | container/mp3/Mp3TrackProvider.java:204-241 | rest-diff: two then three ID3 blocks |
| CNT-081 | Fields read | `TIT2` (or `TT2`) title, `TPE1` (or `TP1`) author, `TSRC` ISRC (`TRC` of 2.2 ignored). The last occurrence wins. Field that is compressed, encrypted, unsynchronized or has a length indicator: ignored; these flags are read at the 2.4 positions, even in 2.3. | container/mp3/Mp3TrackProvider.java:32-36,264-280,305-350,403-418 | rest-diff: ID3 2.2, 2.3, 2.4 |
| CNT-082 | Text | First byte: 0 = ISO-8859-1, 1 = UTF-16 (byte order mark, big-endian by default), 2 = UTF-16BE, 3 = UTF-8, other = ignored. A single final terminator removed; multiple values keep their internal `\0`. Field present but empty: title `""`. Field of size 0: `NegativeArraySizeException`, the file is not recognized as MP3. | container/mp3/Mp3TrackProvider.java:282-303 | rest-diff: four encodings, empty field, two artists |
| CNT-083 | Field sizes | 2.2: three bytes wrongly read as "syncsafe" (7 useful bits): a field of 128 bytes or more loses the following ones. 2.3: 32-bit integer. 2.4: syncsafe. 2.3 extended header wrongly skipped: tags lost. Global unsynchronization ignored. | container/mp3/Mp3TrackProvider.java:243-262,333-350 | rest-diff: ID3 2.2 with artwork before the title |
| CNT-084 | Duration, VBR | `Xing` header at byte **36** of the first frame, with all three flags frames, bytes and table: duration = frames × 1152 × 1000 / sample rate. Byte 36 is only right for MPEG-1 stereo without CRC: in mono, the same header is not seen. `VBRI` not handled. | container/mp3/Mp3XingSeeker.java:19-64 | rest-diff: stereo VBR, mono VBR, VBRI |
| CNT-085 | Duration, other cases | Estimated from the bitrate of the first frame: `⌊(size − start + 8) / average size⌋ × 1152 × 1000 / rate`. On load, up to two `Info` or `LAME` frames (byte 36) are skipped to read the bitrate; **during playback they are not**, and if the `Info` frame has a different bitrate from the audio, seeks land off target. **Always 1152**, even for MPEG-2 and 2.5 (576 in reality): displayed duration **doubled** for 8 to 24 kHz. | container/mp3/Mp3ConstantRateSeeker.java:40-82 ; container/mp3/Mp3TrackProvider.java:91-112 | rest-diff: MP3 24 kHz (speech synthesis), 44.1 kHz CBR, VBR without Xing |
| CNT-086 | Stream | Unknown size and no Xing header: unknown duration, `isStream` = `true`. With Xing, a duration is given even without `Content-Length`. | container/mp3/Mp3TrackProvider.java:98-99 ; container/mp3/Mp3ContainerProbe.java:59-60 ; container/mp3/Mp3StreamSeeker.java:12-27 | rest-diff: MP3 radio; file with `Transfer-Encoding: chunked` |
| CNT-087 | Seek, constant bitrate | Frame = min(⌊t × sample rate / 1000 / 1152⌋, maximum), byte = start + frame × average size − 8, then sync search. MPEG-2: the resumed audio is at **half** the requested time, while `position` reports the target. Local file **without ID3 tag**, going back to less than one frame from the start during playback (including `position: 0`): byte −8, `java.lang.IllegalArgumentException`, so end of track (PLY-040). Inferred. At launch, `position: 0` is not a seek (PLY-036). | container/mp3/Mp3ConstantRateSeeker.java:68-82 ; source/local/LocalSeekableInputStream.java:107-111 | voice-diff: seek to 0 and 30 s, 24 and 44.1 kHz, with and without ID3 |
| CNT-088 | Seek, Xing | Percentile = t × 100 / duration; byte = min(start + size × table[percentile] / 256, length); provided = frames × percentile / 100. t ≥ duration: `ArrayIndexOutOfBoundsException`, so an exception instead of a normal end (PLY-040). | container/mp3/Mp3XingSeeker.java:77-85 ; container/mp3/Mp3TrackProvider.java:147-157 | ws-diff: VBR, seek to duration + 1 s |
| CNT-089 | Decoding | Sample rate and channels fixed by the first frame. Junk bytes between frames skipped without limit. Incomplete last frame: `java.io.EOFException`, so TrackException `FAULT` "Something went wrong when decoding the track." at the very end of the song. The decoder is not reset after a seek. | container/mp3/Mp3TrackProvider.java:119-157 ; container/mp3/Mp3FrameReader.java:116-124 | ws-diff: MP3 cut in the middle of the last frame |

**Intentional difference for CNT-084 and CNT-088.** If the frame or byte count is zero, Rust ignores the Xing table and estimates duration and positions from the bitrate. It removes no sample if the delay and padding exhaust the announced length. With both counters zero, Lavalink 4.3.0 plays the signal but reports 0 ms and fails on seek. On the same synthetic MP3, Rust reads the same sound, estimates 4,056 ms and resumes at 1,992 ms for a seek to 2 s. Evidence in `invalid_xing_counts_do_not_discard_audio` and the `unfinished.mp3` case of `crates/media/check`.

### 2.7 ADTS (`adts`)

| ID | Function | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| CNT-090 | Signature | ADTS header within the first 1000 bytes: sync `FFF`, layer 0, sample rate index ≤ 12, channels ≠ 0, a single block per frame. An ID3 tag of more than 1000 bytes in front prevents detection. `audio/aacp`, the usual type of AAC+ radios, is not a hint: the `mp3` probe then runs first and can wrongly recognize a header in the data (CNT-077). | container/adts/AdtsContainerProbe.java:31-48 ; container/adts/AdtsStreamReader.java:73-164 | rest-diff: ADTS served as `audio/aac` then `audio/aacp`, with and without ID3 |
| CNT-091 | Information | No metadata from the file. Duration **always unknown**, `isStream` = `true`, even for a local file: seek impossible. | container/adts/AdtsContainerProbe.java:47 ; container/adts/AdtsAudioTrack.java:36 | rest-diff: local `.aac` |
| CNT-092 | Playback | Sync searched without limit between frames. Change of profile, sample rate or channels: decoder reconfigured and pipeline recreated, `position` restarts from 0. Incomplete final frame: normal end, no error. | container/adts/AdtsStreamProvider.java:61-130 | voice-diff: two ADTS of different sample rates concatenated |
| CNT-093 | Implicit AAC+ | The PCM format is read from the decoder after the first frame: SBR and PS recognized even if the header announces AAC-LC at half the sample rate. | container/adts/AdtsStreamProvider.java:90-107 | pcm-diff: HE-AAC v2 24 kHz mono radio |

### 2.8 MPEG-TS (`mpegts-adts`)

| ID | Function | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| CNT-094 | Detection limited to the head | Reading beyond the 1024 loaded bytes is forbidden: program table, program map and first ADTS header must fit in the **first 5 packets** of 188 bytes, otherwise no detection. | container/mpegts/MpegAdtsContainerProbe.java:35-69 | rest-diff: audio-only TS; video + audio TS |
| CNT-095 | Information | Title = service name, author = provider, read from the SDT table (ASCII) if it precedes the audio: a TS produced by ffmpeg is titled `Service01`, author `FFmpeg`. Unknown duration, `isStream` = `true`, no seek. | container/mpegts/MpegTsElementaryInputStream.java:57-94,178-211 ; container/mpegts/MpegAdtsContainerProbe.java:53-57 | rest-diff: default ffmpeg TS |
| CNT-096 | Accepted stream | Elementary type `0x0F` (AAC ADTS) only; LATM, MP3, AC-3 rejected. First program of the table; if the first entry designates the network (program 0), the audio is never found. Several AAC tracks: the **last** declared one. Program map in a single packet. | container/mpegts/MpegTsElementaryInputStream.java:251-304 | rest-diff: TS with MP2, TS with two AAC |
| CNT-097 | Robustness | Packet not starting with `0x47`, or encrypted: treated as end of stream, without resynchronization. Lasting offset (one byte added) or encrypted audio: `finished` end, no error. A single damaged packet in the middle of an AAC frame is skipped and playback continues after a glitch; if it falls at the start of a frame or of a PES packet, it is the end (inferred). | container/mpegts/MpegTsElementaryInputStream.java:122-158,314-341 ; tools/io/GreedyInputStream.java:18-31 ; container/adts/AdtsStreamProvider.java:61-88 | ws-diff: one byte added in the middle, then a single damaged packet |
| CNT-098 | PES packets | Length 0 or ≥ 32768 (read as signed 16 bits): packet ignored. | container/mpegts/PesPacketInputStream.java:30-71 | pcm-diff: TS with 40 kB PES |

---

## 3. Playlists and HLS

A playlist file is never returned as a Lavalink playlist: lavaplayer follows **a single** entry of it. An M3U file is either taken for HLS (one track), or read as a plain list of links (one reference followed). All of HLS goes through a minimal player: MPEG-TS with AAC only, no bitrate selection. Source-side view: SRC-060 to SRC-083 of `30-sources.md`.

### 3.1 M3U, PLS and plain text (`m3u`, `pls`, `plain`)

| ID | Function | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| PL-001 | M3U signature | `#EXTM3U` or `#EXTINF` at byte 0, exact case. A BOM or an empty line in front prevents detection. Extension and MIME type ignored. | container/playlists/M3uPlaylistContainerProbe.java:37-38,53-61 | rest-diff: M3U with BOM, then `#extm3u` |
| PL-002 | Reading the text | Whole file loaded into memory **without limit**, decoded as UTF-8, split by `[\r\n\s]*\n[\r\n\s]*`: whitespace around line endings and empty lines disappear. Lone `\r` line endings split nothing. | tools/DataFormatTools.java:23,140-143 | unit: `\n`, `\r\n`, `\r` line endings |
| PL-003 | M3U taken for HLS | As soon as a data line follows `#EXT-X-STREAM-INF:…` **or `#EXTINF:…`**, even with other directives between the two. The directive name is the text between `#` and the first `:`, compared exactly: `#EXTINF -1,Title` does not count. | container/playlists/HlsStreamSegmentUrlProvider.java:68-73 ; source/stream/M3uStreamSegmentUrlProvider.java:157-179 ; container/playlists/ExtendedM3uParser.java:24-51 | rest-diff: `probeInfo` for the three forms |
| PL-004 | Ordinary radio M3U | Consequence of PL-003: `#EXTINF:-1,Ma radio` followed by the URL of an MP3, served over HTTP, gives an `m3u\|hls-outer` track. On playback the URL is read as an MPEG-TS segment: TrackStart, no sound, then TrackEnd `finished`, **without exception** (inferred). Decision to make: follow the entry instead of reproducing this bug. | container/playlists/M3uPlaylistContainerProbe.java:66-78 ; container/mpegts/MpegTsElementaryInputStream.java:140-158 | ws-diff: radio M3U with one MP3 entry |
| PL-005 | HLS track over HTTP | `identifier` = `uri` = URL of the playlist, container `m3u\|hls-outer`. Title from the reference or icy, otherwise the default values. Unknown duration, `isStream` = `true`, seek impossible, **even for a VOD of finite duration**. | container/playlists/M3uPlaylistContainerProbe.java:68-73 ; container/playlists/HlsStreamTrack.java:17-27 | rest-diff: HLS with `#EXT-X-ENDLIST` |
| PL-006 | Local M3U with `#EXTINF` | Reference to the first entry, container `m3u\|hls-inner`, title "Unknown title" by default (the `#EXTINF` text is not reused). The URL is then read as a list of **segments**: this only works if the local file is a master playlist. Entry pointing to a radio: the radio is downloaded into memory endlessly (inferred). `icy://` entry: the container is lost, the URL is probed normally. Relative path: looked up from the server's working directory, not next to the playlist. | container/playlists/M3uPlaylistContainerProbe.java:74-77 ; source/http/HttpAudioSourceManager.java:64-75,99-106 ; source/local/LocalAudioSourceManager.java:37-45 | rest-diff then ws-diff: local M3U master, then of segments |
| PL-007 | Simple M3U | Without the pair of PL-003: first line that starts with `http://`, `https://` or `icy://` (lowercase). The other entries and relative paths are ignored. Null title, unless a `#EXTINF` **without a colon** precedes: text after the first comma. | container/playlists/M3uPlaylistContainerProbe.java:88-109 | rest-diff: `#EXTM3U`, one relative path, two URLs |
| PL-008 | M3U without link | `COMMON` "The playlist file contains no links.", null cause. | container/playlists/M3uPlaylistContainerProbe.java:80-85 | rest-diff: `#EXTM3U` alone |
| PL-009 | PLS signature | `[`, any one character, `laylist]` at byte 0. The rest is compared in exact lowercase: `[playlist]` and `[Playlist]` pass, `[PLAYLIST]` does not. | container/playlists/PlsPlaylistContainerProbe.java:32,48-51 | rest-diff: three casings of the header |
| PL-010 | PLS lines | `File<n>=` followed by `http://`, `https://` or `icy://`, and `Title<n>=`, exact case. Repeated number: the last line wins. `Length`, `NumberOfEntries`, `Version` and relative paths are ignored. | container/playlists/PlsPlaylistContainerProbe.java:34-35,57-73 | rest-diff: lowercase `file1=`, repeated number |
| PL-011 | Chosen PLS entry | The first element of a **Java `HashMap`**, not `File1`. For numbers from 1 to n: `File1` up to 10 entries, `File11` from 11 to 24, `File22` from 25 to 48, `File44` from 49 to 96, `File88` from 97 to 192, then `File110`, `File230`, `File350` (`File11` observed for eleven entries, the rest simulated; calculation rule under SRC-068). Matching `Title<n>` title, otherwise "Unknown title". | container/playlists/PlsPlaylistContainerProbe.java:58-59,75-78 | rest-diff: PLS of 10, 11, 25 and 49 entries |
| PL-012 | PLS without link | `COMMON` "The playlist file contains no links.", null cause. | container/playlists/PlsPlaylistContainerProbe.java:80 | rest-diff: PLS with relative paths only |
| PL-013 | Plain text | The file starts, from byte 0, with `http://`, `https://` or `icy://`: the first line that has this form becomes the reference, null title. | container/playlists/PlainPlaylistContainerProbe.java:30,43-59 | rest-diff: text file of two URLs |
| PL-014 | Plain text rejected | Same message as in PL-008 when no whole line matches: the case of lone `\r` line endings, because the `.` of Java regexes accepts neither `\r`, nor U+0085, U+2028, U+2029. | container/playlists/PlainPlaylistContainerProbe.java:52-61 | rest-diff: two URLs separated by `\r` |
| PL-015 | Never `playlist` | `loadType` is `track`, `empty` or `error`, never `playlist`, whatever the number of entries. | player/DefaultAudioPlayerManager.java:419-433 | rest-diff: simple M3U of twenty URLs |
| PL-016 | Number of referrals | Five loads at most: the original reference then four referrals, HTTP redirects and playlists combined. Beyond that: `empty`, no error (SRC-005). | player/DefaultAudioPlayerManager.java:43,419-433 | rest-diff: M3U to PLS to three redirects |
| PL-017 | Sources queried after a referral | With a container already fixed (PL-006): only `local` and `http`. `http` creates the track **without opening the URL**; `local` ignores the container and probes the file. Without a container: all sources, in order, so a playlist can lead to YouTube or SoundCloud. | player/DefaultAudioPlayerManager.java:435-455 ; source/http/HttpAudioSourceManager.java:64-75 | rest-diff: PLS pointing to a SoundCloud page |

### 3.2 HLS

| ID | Function | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| PL-018 | Master or segment playlist | At the start of playback, the playlist is requested again. No line starts with `#EXT-X-STREAM-INF`: it is the segment list. | container/playlists/HlsStreamSegmentUrlProvider.java:33-48 | voice-diff: segment list loaded directly |
| PL-019 | Variant choice | **The first listed.** `BANDWIDTH`, `CODECS`, `RESOLUTION` and `#EXT-X-MEDIA` are not read: a video variant at the top is therefore downloaded in full for its audio. | container/playlists/HlsStreamSegmentUrlProvider.java:50-60 | voice-diff: three variants, request log |
| PL-020 | Variant kept | For the whole track: no bitrate adaptation, no fallback to another variant on error. | container/playlists/HlsStreamSegmentUrlProvider.java:38-41,59 | ws-diff: variant returning 404 midway |
| PL-021 | Relative variant address | **Not a URL resolution.** Playlist URL cut at its last `/` (a trailing `/` is removed first, a `/` in the query counts), then `/`, then the text. `/root/x.m3u8` and `list.m3u8?u=a/b` therefore give a wrong address. | source/stream/M3uStreamSegmentUrlProvider.java:40-50,143-155 | voice-diff: relative, absolute, with-query variants |
| PL-022 | Segment address | Real resolution, `java.net.URI`: `URI.create(list).resolve(segment)`. Forbidden character (space, `\|`): TrackException "Something went wrong when decoding the track.". | source/stream/M3uStreamSegmentUrlProvider.java:52-54,98 | ws-diff: relative segments, then with a space |
| PL-023 | Segment duration | Text of `#EXTINF:` before the first comma, in decimal seconds, × 1000, truncated. Without a comma or unreadable: missing. | source/stream/M3uStreamSegmentUrlProvider.java:181-212 | unit: `9.009,`, `10`, `abc,` |
| PL-024 | Starting point | The **oldest** segment of the list, for live as for VOD: a live stream starts with the whole window of latency. | source/stream/M3uStreamSegmentUrlProvider.java:214-227 | voice-diff: simulated live stream, window of six segments |
| PL-025 | Next segment | The list is requested again before **each** segment. Next = the oldest placed after the last played one, compared by the text of its address, starting from the end. Last played one gone from the list: resume at the oldest. `#EXT-X-MEDIA-SEQUENCE` ignored. | source/stream/M3uStreamSegmentUrlProvider.java:72-104,214-227 | voice-diff: sliding window of three segments |
| PL-026 | Waiting for a segment | Nothing new: the list is requested again every 200 ms, as long as the wait is less than the duration of the **first** listed segment (51 requests at most for 10 s). Missing, zero or negative duration: no wait. | source/stream/M3uStreamSegmentUrlProvider.java:30,79-91,229-239 | voice-diff: frozen list, count the requests |
| PL-027 | End | Still nothing: normal end, TrackEnd `finished`. `#EXT-X-ENDLIST` ignored, so a VOD only ends after waiting one segment. A live stream lagging by more than one segment is cut off. List without any segment: immediate end, with no sound or exception. | source/stream/M3uStreamSegmentUrlProvider.java:86-95 | ws-diff: short VOD, then live stream interrupted for 12 s |
| PL-028 | Ignored tags | `KEY`, `MAP`, `BYTERANGE`, `DISCONTINUITY`, `PROGRAM-DATE-TIME`, `START`, `MEDIA`. With `BYTERANGE`, all entries have the same address: the whole file is played once, then end (inferred). | source/stream/M3uStreamSegmentUrlProvider.java:181-203 | ws-diff: HLS with `BYTERANGE`, encrypted HLS |
| PL-029 | Accepted audio | MPEG-TS containing AAC ADTS (type `0x0F`), nothing else. | source/stream/MpegTsM3uStreamAudioTrack.java:21-27 | voice-diff: HLS TS and AAC-LC |
| PL-030 | Rejected audio, silently | Bare AAC segments (`.aac`), MP3, fragmented MP4, encrypted TS: immediate TrackEnd `finished`, **with no sound or exception**. TS without AAC ADTS: the whole stream is downloaded without producing anything, TrackStuck possible (inferred). | container/mpegts/MpegTsElementaryInputStream.java:140-158,314-341 | ws-diff: HLS in `.aac`, in fMP4, in TS with MP3 |
| PL-031 | Chaining | Segments are joined end to end without separation. Five empty segments in a row at the very start, or four after a normal segment: end of track. Size not a multiple of 188 bytes: the next packet is offset, so end. | tools/io/ChainedInputStream.java:21-69 ; container/mpegts/MpegTsElementaryInputStream.java:140-158 | ws-diff: three, four then five empty segments |
| PL-032 | Position | Time produced since listening started, never the time of the live stream. Restarts from 0 if the ADTS format changes (CNT-092). | container/adts/AdtsStreamProvider.java:61-130 | voice-diff: live stream joined in progress |
| PL-033 | Timeouts | 5000 ms for connecting, waiting for a connection and silence. Fixed: `timeouts` in the configuration has no effect. | source/stream/M3uStreamSegmentUrlProvider.java:31,112-114 | ws-diff: segment served after 4 s, then 6 s |
| PL-034 | Redirects | None is followed, neither for lists nor for segments: a 302 is an error (PL-035, PL-036). | container/playlists/M3uPlaylistContainerProbe.java:40-45 | ws-diff: segment returning 302 |
| PL-035 | Error on a list | `SUSPICIOUS` "Failed to get next part of the stream.". Cause: `java.io.IOException: Unexpected response code N from HLS stream list` (master playlist), `… from stream segments list` (segments), or the network error. No retry. | source/stream/M3uStreamSegmentUrlProvider.java:99-103 ; tools/io/HttpClientTools.java:289-298 | ws-diff: 403 on each list, then silent server |
| PL-036 | Error on a segment | `FAULT` "Something went wrong when decoding the track.", cause `java.io.IOException: Invalid status code from segment data URL: N`. Dropped connection in the middle of a segment: same wrapper, **no resume**. | source/stream/M3uStreamSegmentUrlProvider.java:122-138 | ws-diff: segment returning 404, truncated segment |
| PL-037 | Empty master playlist | Same wrapper, cause `java.lang.IllegalStateException: No streams listed in HLS stream list.`. | container/playlists/HlsStreamSegmentUrlProvider.java:52-54 | ws-diff: `#EXT-X-STREAM-INF` without address |
| PL-038 | HTTP client | Specific to the probe: `httpConfig` (proxy) is **not** applied, the server's address is exposed. Cookies shared between all HLS tracks. | container/playlists/M3uPlaylistContainerProbe.java:40-45 ; LL:config/AudioPlayerConfiguration.kt:196-217 | voice-diff: fake proxy, request log |
| PL-039 | Unknown `m3u` container | `encoded` with a parameter other than `hls-inner` or `hls-outer`: `FAULT` "Something broke when playing the track.", cause `java.lang.IllegalArgumentException: Unsupported parameters: X`. | container/playlists/M3uPlaylistContainerProbe.java:112-120 | ws-diff: `encoded` with `m3u\|other` |

**Limits to add on our side** (the reference has none): size of a list, number of segments kept, number of list requests per minute, total waiting time. Every address in a list comes from a third party: it goes through the protected HTTP client.

---

## 4. Codecs, audio and encoding

The output is always the same: Opus, 48 kHz, stereo, 20 ms frames. Full path of a track: decoder, mixing to two channels, resampling, Lavalink filters, splitting into frames, volume, encoding, buffer. An Opus track already in the right format skips all of that (4.3).

### 4.1 Decoders

Version numbers and licenses: section 8. No decoder receives any particular setting: the C code only creates, feeds, decodes.

| ID | Function | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| COD-001 | Opus | libopus, one or two channels, 8, 12, 16, 24 or 48 kHz (limits read from the binary, 8.1). Other value: `java.lang.IllegalStateException: Failed to create a decoder instance with sample rate X and channel count Y`. No error correction (`decode_fec` = 0), no concealment of a lost packet. | natives/opus/OpusDecoder.java:20-29 ; natives/connector/opus.c:35-51 | pcm-diff: WebM Opus mono and stereo |
| COD-002 | Opus: packets | Duration read from the first two bytes. Empty packet, without a frame or longer than 120 ms: ignored. **Single-byte** packet in Matroska or WebM: processed; in OGG: `java.nio.BufferUnderflowException`, so end of track (inferred). An encoder in DTX mode produces such packets. Decoder failure: "Decoding failed with error N". | container/common/OpusPacketRouter.java:113-136 ; natives/opus/OpusDecoder.java:45-50,72-113 | ws-diff: OGG Opus encoded with DTX |
| COD-003 | Multichannel Opus | Not handled: only the simple decoder exists, more than two channels fails as in COD-001. | natives/opus/OpusDecoder.java:20-29 | ws-diff: WebM Opus 5.1 |
| COD-004 | Vorbis | libvorbis, float output, blocks of 4096 samples. Messages: "Could not initialise library.", "Passing input failed with error N.", "Invalid channel float buffer length", "Retrieving output failed". The C code returns an integer where Java expects a boolean: on a rejected header the value is not zero and probably passes for a success; the failure would then only appear on the first packet, "Passing input failed with error N.". NOT CHECKED. | natives/vorbis/VorbisDecoder.java:31-95 ; natives/vorbis/VorbisDecoderLibrary.java:21-22 ; natives/connector/vorbis.c:36-70 | pcm-diff: OGG and WebM Vorbis, qualities 0 and 6 |
| COD-005 | MP3 | mpg123 in "feed" mode, without settings. MPEG-1, 2 and 2.5 layer III, mono or stereo, 16-bit output. "Failed to create a decoder instance", "Decoding failed with error N" (a positive mpg123 code becomes `-(code + 100)`). | natives/mp3/Mp3Decoder.java:18-66 ; natives/connector/mpg123.c:17-64 | pcm-diff: MP3 CBR, VBR, 24 kHz, joint stereo |
| COD-006 | MP3: priming | The `Xing` or `Info` frame is sent to the decoder like the others. mpg123 has its "gapless" option **active**: default setting `0x8040`, bit 0x40, read from the shipped binaries (8.1). An MP3 with a LAME tag should therefore lose its priming (generally 1105 samples, 25 ms) and its end padding, while the announced duration counts them. Exact number, and effect after a seek: NOT CHECKED, to be measured before choosing a Rust library. | container/mp3/Mp3TrackProvider.java:119-140 | pcm-diff: LAME MP3, count the samples |
| COD-007 | AAC | fdk-aac, raw frames without transport header. AAC-LC, HE-AAC v1 (SBR) and v2 (PS). Level limiter created with 15 ms attack, 50 ms release, threshold at full level, in automatic mode (read from the binaries, 8.1): it should add 15 ms of delay to all AAC, to be measured. Dynamic range reduction: NOT CHECKED. | natives/aac/AacDecoder.java:16-52 ; natives/connector/fdk-aac.c:4-36 | pcm-diff: AAC-LC, HE-AAC v1, HE-AAC v2 |
| COD-008 | AAC: configuration | 8 bytes at most, padded with zeros. Longer: `java.lang.IllegalArgumentException: Cannot process a header larger than size 8`. Rejected by fdk-aac: read again (type, sample rate, channels) and rebuilt with, for SBR and PS, a doubled extension sample rate and the LC profile. The final return code is **ignored** by all three callers: the failure only appears at decoding. Sample rate index 13 or 14: `ArrayIndexOutOfBoundsException`. | natives/aac/AacDecoder.java:62-105,122-171 ; natives/connector/fdk-aac.c:12-17 | unit: configurations of 2, 5, 8 and 9 bytes |
| COD-009 | AAC: output format | Sample rate, channels and frame size read from the decoder after the first frame, then fixed for the whole track. The decoder is recreated on each seek. | container/common/AacPacketRouter.java:34-76 ; natives/aac/AacDecoder.java:248-269 | pcm-diff: HE-AAC v2 announced as LC mono |
| COD-010 | AAC: damaged frame | Codes 0x4000 to 0x4FFF: warn log `Skipping corrupt AAC frame, decoder returned error {}.`, decoder recreated, playback continues. **First** frame damaged: `java.lang.IllegalStateException: Expected decoding to halt, got: N`, so failure. Others: "Error from decoder N", "Filling decoder failed with error N", "Native library failed to detect stream info.". | natives/aac/AacDecoder.java:182-269 | ws-diff: ADTS with one corrupted frame, at the start then in the middle |
| COD-011 | FLAC | Decoder written in Java, rules in CNT-062. | container/flac/frame/FlacFrameReader.java:64-149 | pcm-diff: 16 and 24 bits, 44.1 and 96 kHz |
| COD-012 | PCM | 16, 24 and 32-bit integers, rules in CNT-027 to CNT-031. | container/wav/WavTrackProvider.java:115-127 | pcm-diff: 16, 24 and 32-bit WAV |
| COD-013 | Never decoded | MP1, MP2, AC-3, E-AC-3, DTS, ALAC, WMA, Speex, AMR, APE, WavPack, and the AIFF, CAF, AVI, FLV, ASF containers. On load: "Unknown file format." or the container's own rejection. | container/MediaContainer.java:22-32 | rest-diff: one file per rejected format |

### 4.2 Opus encoder

| ID | Function | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| COD-014 | Output format | 48000 Hz, 2 channels, 960 samples per channel (20 ms), always. No Lavalink option changes it. | player/AudioConfiguration.java:23-29 ; format/StandardAudioDataFormats.java:10 | voice-diff: TOC byte of each frame |
| COD-015 | Settings | Mode `OPUS_APPLICATION_AUDIO` (2049). Bitrate, VBR, error correction, DTX, bandwidth and signal type: **never set**, so libopus default values, read from the shipped binaries (8.1): automatic bitrate, 3000 + 48000 × 2 = **99,000 bit/s**, about 247 bytes per frame, VBR. Neither FEC nor DTX. | natives/opus/OpusEncoder.java:20-27 ; natives/connector/opus.c:4-13 | voice-diff: average frame size on music and speech |
| COD-016 | Complexity | Only setting: `opusEncodingQuality`, 0 to 10, 10 by default. Out of bounds: 10, and warn log `Opus encoding quality N is not within the range of 0 to 10. Defaulting to 10`. | LL:config/AudioPlayerConfiguration.kt:80-90 ; player/AudioConfiguration.java:43-45 | voice-diff: frames at quality 0 and 10 |
| COD-017 | Sizes | Encoded frame: 1568 bytes at most. Expected size 544, used by the non-allocating buffer. A **source** Opus frame of more than 1568 bytes, in passthrough, does not fit in Lavalink's buffer: `java.nio.BufferOverflowException` on the voice thread (inferred). | format/OpusAudioDataFormat.java:28-29 ; LL:player/LavalinkPlayer.kt:52-53 ; track/playback/MutableAudioFrame.java:43-48 | unit: forged Opus packet of 2000 bytes |
| COD-018 | Errors | `java.lang.IllegalStateException` "Failed to create an encoder instance", "Encoding failed with error N". | natives/opus/OpusEncoder.java:24-26,47-49 | unit: forced error codes |
| COD-019 | Lifetime | One encoder per audio pipeline, so per track. **Not** reset on seek. A temporary encoder and decoder on each volume change (COD-043). | filter/AudioPipelineFactory.java:58-65 ; filter/volume/AudioFrameVolumeChanger.java:75-105 | voice-diff: frames before and after a seek |
| COD-020 | Silence | Three bytes `FC FF FE`, sent in place of each frame when the volume is 0. Different from Koe's silence, `F8 FF FE` (RTP-053). | format/OpusAudioDataFormat.java:15 | voice-diff: volume 0 for 5 s |

### 4.3 Opus frame passthrough

| ID | Function | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| COD-021 | Conditions, **all** required | OGG Opus or Matroska/WebM Opus source; 2 channels and 48000 Hz announced by the container; packet of 960 samples; player volume = 100; no active filter. The packet is then sent byte for byte. The packet's stereo flag is not looked at: a packet encoded in mono passes too. | container/common/OpusPacketRouter.java:95-103,166-193 ; filter/AudioPipelineFactory.java:20-23 | voice-diff: frames identical to those of the WebM |
| COD-022 | What prevents it | Mono, announced sample rate ≠ 48000, packets of 2.5, 5, 10, 40, 60 ms or more, volume ≠ 100, an active filter. `filters: {}` and filters that are present but neutral do not prevent it; `karaoke` present, even neutral, always prevents it. | LL:player/LavalinkPlayer.kt:57-61 ; LL:player/filters/FilterChain.kt:93 ; LL:player/filters/filterConfigs.kt:57 | voice-diff: volume 101, neutral `karaoke`, 60 ms WebM |
| COD-023 | Switching during playback | Checked on **each** packet, in both directions. Towards re-encoding: decoder and pipeline created at that moment, without warm-up. Back to passthrough: both destroyed. In both cases the buffer is brought to the new volume (COD-043). | container/common/OpusPacketRouter.java:175-222 | voice-diff: volume 100, 50, then 100 |
| COD-024 | Timestamping | That of the **end** of the packet: the first frame carries 20, whereas it carries 0 for the other formats. Still true when re-encoding is active from the start, because the pipeline is created after the time update. Packet duration rounded down to the millisecond (2.5 ms counts as 2). | container/common/OpusPacketRouter.java:133-134,166-173,195-201 | ws-diff: first `position` of a WebM and of a WAV |
| COD-025 | Seek | Packets whose end is ≤ the requested time are dropped, without warm-up of the client's decoder. In passthrough, the first frame sent carries a timestamp strictly greater than the requested time, by 20 ms at most. When the track is already re-encoded, the decoder is kept and the first frame carries the requested time (observed: seek to 320 ms, 340 in passthrough, 320 in re-encoding). | container/common/OpusPacketRouter.java:66-73,166-173 | voice-diff: seek to 1000 and to 1010 ms |

### 4.4 Channels and resampling

| ID | Function | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| COD-026 | Number of channels | Mono: sample copied to left and right, without attenuation. More than two: the **first two are kept, the others lost**, no mixing. In FLAC and WAV 5.1: left and right. In Vorbis 5.1: left and **center**, the right is lost. In AAC 5.1: fdk-aac reorders the channels (default option, 8.1), in principle into WAV order, so left and right; to be confirmed. | filter/ChannelCountPcmAudioFilter.java:69-133 | pcm-diff: 5.1 with one frequency per channel |
| COD-027 | Place of resampling | Only if the sample rate ≠ 48000. After mixing to two channels, before the filters: the filters always work at 48 kHz. | filter/AudioPipelineFactory.java:45-53 | pcm-diff: 44.1 kHz mono with equalizer |
| COD-028 | Algorithm | libsamplerate. `resamplingQuality`: `LOW` (**default**) = **linear** interpolation, without anti-aliasing filter; `MEDIUM` = `SINC_FASTEST`; `HIGH` = `SINC_MEDIUM_QUALITY`. The library's best level is never used. | filter/ResamplingPcmAudioFilter.java:74-84 ; natives/samplerate/SampleRateConverter.java:19-27,87-93 | pcm-diff: 20 Hz-20 kHz sweep, three qualities |
| COD-029 | Implementation | One mono converter per channel, output blocks of 4096, ratio = 48000 / sample rate in double precision. Reset on seek. The end of input is never signaled: the filter's tail is lost. "Could not create an instance of sample rate converter.", "Failed to convert sample rate, error N.". | filter/ResamplingPcmAudioFilter.java:24-72 ; natives/samplerate/SampleRateConverter.java:48-56 | pcm-diff: 44.1 kHz, exact output length |

### 4.5 PCM pipeline

| ID | Function | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| COD-030 | Order | Channels, resampling, Lavalink filters, frames of 960, player volume, encoding, buffer. | filter/AudioPipelineFactory.java:32-65 | pcm-diff: `volume` filter 2 and player volume 50 |
| COD-031 | Conversions | 16-bit to float: division by 32768. Float to 16-bit: `(int)(x × 32768)`, truncated towards zero, clamped to [-32768, 32767], without dithering. Without filter or resampling, a 16-bit source is never converted to float. | filter/converter/ToFloatAudioFilter.java:88-90 ; filter/FinalPcmAudioFilter.java:44-46 | unit: -1, -0.99999, 0.99999, 1, 1.5 |
| COD-032 | Frame timestamping | Time of the **start** of the frame = base + samples **output** × 1000 / 48000. First frame: 0. The time therefore follows the output: with `timescale` at speed 2, the position advances by one second per second listened, the track ends around half of `length`, and `endTime` is compared to this time. | filter/FinalPcmAudioFilter.java:152-165 | ws-diff: `timescale` 2 over 60 s, last `position` |
| COD-033 | Changing filters on the fly | Enabled by Lavalink. At the next decoded block, if the "filters" object has changed (**identity**, not content): flush then close of the old pipeline, construction of the new one. Sending the same filters again therefore resets their state (phase, delay). The frame being assembled is kept. | filter/UserProvidedAudioFilters.java:31-55,86-92 ; LL:config/AudioPlayerConfiguration.kt:187 | pcm-diff: `rotation` sent twice |
| COD-034 | Filter effect delay | Frames already buffered are **not redone**: the effect is heard after the buffer drains (up to 5 s), and never if the source is already entirely decoded. Only the player volume redoes the buffer: `rebuild` has a single user. | filter/volume/AudioFrameVolumeChanger.java:95-105 ; filter/UserProvidedAudioFilters.java:86-92 | voice-diff: `lowPass` set at 10 s, moment of the effect |
| COD-035 | Errors of a filter | During processing or construction: end of track with exception (FLT-020). During flush, close or seek: swallowed, error log. "Filter must implement at least one data type.": plugins only. | filter/CompositeAudioFilter.java:14-45 ; filter/FilterChainBuilder.java:70-85 | ws-diff: `timescale` at speed 0 |
| COD-036 | Precision of a seek | (requested − provided) × 48 samples per channel dropped **after** the filters, which have therefore already processed this audio. New time base = the larger of the two. | filter/FinalPcmAudioFilter.java:48-58,86-150 | pcm-diff: MP4 seek in the middle of a block |
| COD-037 | Reset on seek | Frame in progress, channel converter output, resampler, and among the filters only `timescale`, `lowPass` and the equalizer. `rotation` and `tremolo` keep their phase, `vibrato` its delay, `karaoke` its state (observed). The Opus encoder keeps its state. | filter/FinalPcmAudioFilter.java:50 ; filter/ChannelCountPcmAudioFilter.java:136-138 ; filter/ResamplingPcmAudioFilter.java:40-44 | pcm-diff: seek with `vibrato` active |
| COD-038 | Truncated end of track | No final flush. Lost: the last incomplete frame (less than 20 ms), the resampler's tail, and for a source that is not stereo the rest of the channel mixing buffer, up to 1024 × channels − 1 samples (46 ms in mono 22.05 kHz, 128 ms in 5.1 at 48 kHz). | filter/ChannelCountPcmAudioFilter.java:34,69-103,140-143 ; filter/FinalPcmAudioFilter.java:60-66 | voice-diff: number of frames of a 1 s mono WAV |

### 4.6 Player volume

For a volume `v` ≠ 100, each 16-bit sample `s` becomes `s × m / 10000`, integer division towards zero, clamped to 16 bits. The integer multiplier `m` is:

- `v` ≤ 150: `m = (int)((float)tan(v × 0.0079f) × 10000)`, computed in `float`;
- `v` > 150: `m = 24621 × v / 150`, integer division.

| v | 1 | 5 | 10 | 20 | 25 | 30 | 40 | 50 | 60 | 70 | 75 | 80 |
|---|---|---|---|---|---|---|---|---|---|---|---|---|
| m | 79 | 395 | 791 | 1593 | 2001 | 2415 | 3269 | 4169 | 5130 | 6172 | 6731 | 7321 |

| v | 90 | 99 | 101 | 110 | 125 | 150 | 151 | 200 | 300 | 500 | 1000 |
|---|---|---|---|---|---|---|---|---|---|---|---|
| m | 8612 | 9934 | 10253 | 11829 | 15154 | 24621 | 24785 | 32828 | 49242 | 82070 | 164140 |

Values computed with the formula above, to be confirmed by vectors produced in Java. 50 is therefore −7.6 dB, 150 is +7.8 dB.

| ID | Function | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| COD-039 | Curve | Formula and table above. `v` = 100: audio unchanged, the formula (10092) is not applied. | filter/volume/PcmVolumeProcessor.java:38-72 | unit: `m` for v from 0 to 1000 |
| COD-040 | Overflow | The product is computed as a signed 32-bit integer. From `v` = 400, loud samples overflow and change sign: \|s\| > 32708 at 400, > 26166 at 500, > 13083 at 1000. Crackling instead of clipping. To decide: reproduce (`wrapping_mul`) or fix in 64 bits. | filter/volume/PcmVolumeProcessor.java:61-72 | unit: s = 32767 at volumes 399, 400, 1000 |
| COD-041 | Bounds | Brought back between 0 and 1000 without error (observed: −1 gives 0, 1001 gives 1000). Default 100. | player/DefaultAudioPlayer.java:281-283 | rest-diff: volumes -1, 0, 1000, 1001 |
| COD-042 | With filters | Applied after them, on 16-bit integers already clamped. Multiplies with the `volume` filter, whose formula is different (FLT-030). | filter/AudioPipelineFactory.java:36-43,58-65 | pcm-diff: `volume` filter 0.5 and volume 50 |
| COD-043 | Change during playback | Noticed when the **next frame is produced**, so after the next slot freed in the buffer. The whole queue is then removed, then each frame is decoded, brought back to level 100 (`s × 10000 / old m`), set to the new volume and re-encoded, with a 5 ms pause between two (≈ 1.3 s for 251 frames). The first 49 form a ramp: `(int)((new − old) × i / 50 + old)`. Meanwhile the queue is almost empty: a frame request can go unanswered, which costs 100 ms of silence (RTP-055). | filter/volume/AudioFrameVolumeChanger.java:43-105 ; filter/volume/VolumePostProcessor.java:24-37 ; track/playback/AllocatingAudioFrameBuffer.java:129-138 | voice-diff: 100 to 50 then 50 to 150 |
| COD-044 | Source already decoded | No more frames are produced, so the volume change **no longer has any effect**: last 5 seconds of a song, or any track shorter than 5 s (inferred). To fix on our side. | filter/volume/VolumePostProcessor.java:24-37 ; track/playback/LocalAudioTrackExecutor.java:260-271 | voice-diff: volume 0 on a 3 s WAV |
| COD-045 | Volume 0 | The frame is encoded at level 100, marked 0, and replaced on output by `FC FF FE`. Bug: a buffered frame that goes from a volume X to 0 keeps level X; if the volume goes back up before it is output, it is played at level X × new. | filter/volume/VolumePostProcessor.java:31-36 ; filter/volume/AudioFrameVolumeChanger.java:56-59 ; track/playback/AllocatingAudioFrameBuffer.java:197-203 | voice-diff: 50, 0, 50 in less than 2 s |
| COD-046 | Non-allocating buffer | No rework of buffered frames: the new volume is heard after the buffer drains (up to 5 s). Debug log `Frame rebuild not supported on non-allocating frame buffer yet.`. | track/playback/NonAllocatingAudioFrameBuffer.java:205-208 | voice-diff: `nonAllocatingFrameBuffer: true`, moment of the effect |

### 4.7 Equalizer

Fifteen band-pass filters in parallel, computed in `float`, separately for each channel. For the input sample `x[n]`:

- per band: `b[n] = α × (x[n] − x[n−2]) + γ × b[n−1] − β × b[n−2]`;
- output: `clamp(4 × (0.25 × x[n] + Σ gain × b[n]), −1, 1)`.

| Band | Hz | β | α | γ |
|---|---|---|---|---|
| 0 | 25 | 9.9847546664e-01 | 7.6226668143e-04 | 1.9984647656e+00 |
| 1 | 40 | 9.9756184654e-01 | 1.2190767289e-03 | 1.9975344645e+00 |
| 2 | 63 | 9.9616261379e-01 | 1.9186931041e-03 | 1.9960947369e+00 |
| 3 | 100 | 9.9391578543e-01 | 3.0421072865e-03 | 1.9937449618e+00 |
| 4 | 160 | 9.9028307215e-01 | 4.8584639242e-03 | 1.9898465702e+00 |
| 5 | 250 | 9.8485897264e-01 | 7.5705136795e-03 | 1.9837962543e+00 |
| 6 | 400 | 9.7588512657e-01 | 1.2057436715e-02 | 1.9731772447e+00 |
| 7 | 630 | 9.6228521814e-01 | 1.8857390928e-02 | 1.9556164694e+00 |
| 8 | 1000 | 9.4080933132e-01 | 2.9595334338e-02 | 1.9242054384e+00 |
| 9 | 1600 | 9.0702059196e-01 | 4.6489704022e-02 | 1.8653476166e+00 |
| 10 | 2500 | 8.5868004289e-01 | 7.0659978553e-02 | 1.7600401337e+00 |
| 11 | 4000 | 7.8409610788e-01 | 1.0795194606e-01 | 1.5450725522e+00 |
| 12 | 6300 | 6.8332861002e-01 | 1.5833569499e-01 | 1.1426447155e+00 |
| 13 | 10000 | 5.5267518228e-01 | 2.2366240886e-01 | 4.0186190803e-01 |
| 14 | 16000 | 4.1811888447e-01 | 2.9094055777e-01 | -7.0905944223e-01 |

The frequencies are not written in the code: they are recomputed from β and γ for 48 kHz.

| ID | Function | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| COD-047 | Coefficients | Table above, `float` values to be copied as is. | filter/equalizer/Equalizer.java:23-39 | unit: impulse response of each band |
| COD-048 | Computation | Formulas above, history in `float`. All gains at 0: the output is the input, clamped. | filter/equalizer/Equalizer.java:121-156 | pcm-diff: sweep with five bands set |
| COD-049 | Gains | lavaplayer provides for −0.25 (band muted) to 1 (0.25 = doubled), but only through a function that Lavalink does not call: **no bound** is applied. Observed: a gain of 9 is accepted and returned as `9.0`. Repeated band: the last one wins. Band outside 0 to 14: HTTP 500, "Request processing failed: java.lang.ArrayIndexOutOfBoundsException: Index 15 out of bounds for length 15" (observed). | filter/equalizer/EqualizerConfiguration.java:17-27 ; LL:player/filters/filterConfigs.kt:29-41 | rest-diff: gains -1, 0.25, 9 and band 15 |
| COD-050 | State | History reset on seek. Active as soon as a gain ≠ 0. Coefficients only correct at 48 kHz, which is always the case here (COD-027). | filter/equalizer/Equalizer.java:65-67,78-83 ; LL:player/filters/filterConfigs.kt:39 | pcm-diff: seek with equalizer active |

---

## 5. Player

One thread decodes ahead and fills a buffer; the voice side drains this buffer, one frame every 20 ms. Almost all surprising behaviors come from this gap: the decoder is up to 5 s ahead of what is heard.

### 5.1 Settings

| ID | Function | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| PLY-001 | Frame buffer | 5000 ms by default, that is 251 frames (duration / 20 + 1). `frameBufferDurationMs` below 200: 5000, and warn log `Buffer size of Nms is illegal. Defaulting to 5000ms`. | player/DefaultAudioPlayerManager.java:40,376-378 ; track/playback/AllocatingAudioFrameBuffer.java:30-35 ; LL:config/AudioPlayerConfiguration.kt:69-78 | voice-diff: media cut off, count the frames still played |
| PLY-002 | Non-allocating buffer | `nonAllocatingFrameBuffer: true`: same number of frames, but in a block of 544 bytes × number of frames. Beyond about 217 kbit/s it therefore holds less than 5 s. Frame larger than the block: `java.lang.IllegalArgumentException: Frame is too big for buffer.`. | track/playback/NonAllocatingAudioFrameBuffer.java:34-42,221-260 ; LL:config/AudioPlayerConfiguration.kt:64-67 | voice-diff: WebM Opus at 256 kbit/s, option active |
| PLY-003 | Stuck threshold | 10000 ms. `trackStuckThresholdMs` below 100: 10000, and warn log `Track Stuck Threshold of Nms is too small. Defaulting to 10000ms`. | player/DefaultAudioPlayerManager.java:86,380-383 ; LL:config/AudioPlayerConfiguration.kt:98-107 | ws-diff: thresholds 99, 100 and 2000 |
| PLY-004 | Cleanup threshold | 60000 ms, checked every 10000 ms. No Lavalink option. | player/DefaultAudioPlayerManager.java:41,88; player/AudioPlayerLifecycleManager.java:16,37-42,63-68 | ws-diff: track without a voice connection |
| PLY-005 | Load queue | 10 threads, 5000 requests. Lavalink loads synchronously: only plugins use it. Errors in SRC-023. | player/DefaultAudioPlayerManager.java:44-45,80-81,180-218 | unit: 5011 simultaneous requests |
| PLY-006 | Other settings | `resamplingQuality` (COD-028), `opusEncodingQuality` (COD-016), `useSeekGhosting` (`true`, PLY-038). All read at startup only. | LL:config/AudioPlayerConfiguration.kt:80-112; LavalinkServer/application.yml.example:41-47 | voice-diff: each option at its non-default value |
| PLY-007 | `gc-warnings` | `true` by default. Java garbage collector log every two minutes. Not applicable in Rust: accept the option, ignore it. | tools/GarbageCollectionMonitor.java:31-32,54-62,123-142; LL:config/AudioPlayerConfiguration.kt:60-62 | unit: configuration with the option |

### 5.2 Event sequences

What the client receives, in order. Details are in the next table.

| Scenario | Messages | Rows |
|---|---|---|
| Normal end | `TrackStartEvent`, periodic `playerUpdate`, `TrackEndEvent` `finished` | PLY-012, PLY-013 |
| Stop requested | `TrackEndEvent` `stopped` | PLY-014 |
| Replacement | `TrackEndEvent` `replaced` (old track), `TrackStartEvent` (new) | PLY-015 |
| Error at startup | `TrackStartEvent`, `TrackExceptionEvent`, `TrackEndEvent` `loadFailed` | PLY-016 |
| Error during playback | `TrackExceptionEvent`, then up to 5 s more of sound, `TrackEndEvent` `finished` | PLY-017 |
| Stuck | `TrackStuckEvent`, `playerUpdate`, and the track keeps waiting | PLY-019 |
| Pause, resume | no message | PLY-020 |
| Frames never requested | `TrackEndEvent` `cleanup` after 60 to 70 s | PLY-021 |
| `endTime` reached | `TrackEndEvent` `finished` | PLY-023 |

| ID | Function | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| PLY-010 | Internal states | `INACTIVE`, `LOADING`, `PLAYING`, `SEEKING`, `FINISHED`. `STOPPING` exists but is never set. None is visible to the client. | track/AudioTrackState.java:6-13; track/playback/LocalAudioTrackExecutor.java:106,136,251,399 | unit: sequence of states of a playback with a seek |
| PLY-011 | One thread per track | Unlimited number. Each track decodes ahead until its buffer is full, then waits for a free slot. | player/DefaultAudioPlayerManager.java:78-79,333-340 | voice-diff: a hundred tracks at the same time |
| PLY-012 | Startup | `TrackStartEvent` is sent **before the media is opened at all** (observed: the HTTP request comes after). `info.position` = requested position. Two `playerUpdate` surround it: the periodic one, started without delay on another thread, can arrive before it (observed), and another follows the `play` call. | player/DefaultAudioPlayer.java:72-105; LL:player/LavalinkPlayer.kt:63-67,86-89,114-125 | ws-diff: URL returning 404 at playback only |
| PLY-013 | Normal end | The last frame is handed over, then `TrackEndEvent` `finished` at the **next** frame request. Since voice requests up to 400 ms ahead (RTP-043), the event precedes the end of the sound by that much. | player/DefaultAudioPlayer.java:219-252 | ws-diff and voice-diff: 3 s WAV |
| PLY-014 | Stop | `TrackEndEvent` `stopped`, sent before the HTTP response. Nothing if there is no track. `position` = last position. | player/DefaultAudioPlayer.java:110-126; track/BaseAudioTrack.java:56-63 | ws-diff: stop, then second stop |
| PLY-015 | Replacement | `replaced` for the old track, then `TrackStartEvent` (observed). | player/DefaultAudioPlayer.java:76-103 | ws-diff: two tracks 2 s apart |
| PLY-016 | Error before any frame | `TrackExceptionEvent` as soon as it fails, then `TrackEndEvent` `loadFailed` at the next frame request. **Without a voice connection**, only the exception arrives (observed), then `cleanup`. | track/playback/LocalAudioTrackExecutor.java:112-128,228-231; player/DefaultAudioPlayer.java:241-252 | ws-diff: invalid filter, with and then without voice |
| PLY-017 | Error during playback | **Immediate** `TrackExceptionEvent`, so up to 5 s before the point of the defect. The buffered frames are played, then `TrackEndEvent` with reason **`finished`**, not `loadFailed`. | track/playback/LocalAudioTrackExecutor.java:112-128,228-231 | ws-diff: FLAC corrupted at 30 s |
| PLY-018 | Order not guaranteed | The buffer is marked "to be terminated" **before** the log is written and the exception sent. With an empty buffer, voice can therefore produce `TrackEndEvent` `finished` before `TrackExceptionEvent`. On our side, guarantee the exception then `loadFailed`. | track/playback/LocalAudioTrackExecutor.java:119-125 | unit: error with an empty buffer, a thousand attempts |
| PLY-019 | Stuck | `TrackStuckEvent` if a frame is requested without success and more than `trackStuckThresholdMs` separate that instant from the last frame (or from startup). **Only once per track**, even if the sound comes back and then stops again. The track is not stopped. Warn log `{title} got stuck! Threshold surpassed: {n}ms`, then `playerUpdate`. A slow load can trigger it. **Rust difference.** Not during the wait expected by `TV_SAMSUNG` (script analysis, announced ads), bounded at 30 s per attempt: many bots would skip a track about to start. | player/DefaultAudioPlayer.java:86,254-263; LL:player/EventEmitter.kt:91-102 | ws-diff: media silent 11 s, resumes, silent 11 s |
| PLY-020 | Pause and resume | **No WebSocket message.** Repeating the same value does nothing. Resume resets the stuck clock. During the pause, decoding continues until the buffer is full. **Rust difference.** On resume of a live stream that cannot seek, after more than 5 s of pause, the retained sound is discarded and the source reopened at the present. No event, and `position` continues. | player/DefaultAudioPlayer.java:304-316; LL:player/EventEmitter.kt:49-102 | ws-diff: 15 s pause, no stuck reported |
| PLY-021 | Cleanup | `TrackEndEvent` `cleanup` when no frame has been **requested** for 60 s, checked every 10 s, so between 60 and 70 s. A request made during a pause counts: a paused player with an established voice connection is never cleaned up (VOX-099). **Rust difference, work package 24.** Pause also protects a player with no frame requests, including without a DAVE key. The 60 s restart on resume to give the pacing time to request the first frame. | player/DefaultAudioPlayer.java:213,380-387 | ws-diff: 90 s pause, with and without voice |
| PLY-022 | Without a voice connection | `position` stays at 0, no end, no stuck, then `cleanup` (VOX-070). | player/DefaultAudioPlayer.java:207-239 | ws-diff: 3 s track without `voice`, wait 75 s |
| PLY-023 | `endTime` | The reason sent is `finished`, not `stopped`. The frame that reaches the limit is still sent, and `position` in the event is that of the **previous** frame. `endTime` ≤ 0: 400 "End time must be greater than 0". `endTime: null` on a track in progress has **no effect**: the old limit remains. | LL:player/TrackEndMarkerHandler.kt:26-38; LL:player/EventEmitter.kt:59-75; LL:player/PlayerRestHandler.kt:108-112,174-178; track/playback/LocalAudioTrackExecutor.java:447-455 | ws-diff: `endTime` 2000, then `null` |
| PLY-024 | Chaining | The client can start the next one after `finished` and `loadFailed`, not after `stopped`, `replaced` or `cleanup`. Lavalink never chains by itself. | track/AudioTrackEndReason.java:11-40 | unit: table of the five reasons |
| PLY-025 | Silent interruption | An error taken for an interruption (with no stop or seek requested) stops decoding **without any event**: the remaining frames are played, then nothing more, `TrackStuckEvent` after 10 s and never an end. Real case: `InterruptedIOException` whose text does not contain "timed out", for example "Timeout waiting for connection from pool". The intended text, "The track was unexpectedly terminated.", is built then swallowed: the client **never** sees it (deduced). On our side: exception then end. | track/playback/LocalAudioTrackExecutor.java:112-118,313-355 | unit: simulated interruption error |
| PLY-026 | Delivery | Synchronous, under a lock specific to the player, in the order listeners were registered: inactivity tracking, Lavalink player, WebSocket emitter, loss counter, then plugins. A listener exception is logged and does not stop the others. | player/DefaultAudioPlayer.java:351-363; player/DefaultAudioPlayerManager.java:462-467; LL:player/LavalinkPlayer.kt:63-67 | unit: failing listener |
| PLY-027 | Same instance played twice | `java.lang.IllegalStateException: Cannot play the same instance of a track twice, use track.makeClone().`. Only plugins can cause it. | track/BaseAudioTrack.java:38-48 | unit: same object played twice |

### 5.3 Frame supply (`provide`)

| ID | Function | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| PLY-030 | A request | 1. the time of the request is recorded, even when paused; 2. when paused: nothing; 3. a frame is in the buffer: it is handed over, the time of receipt is recorded; 4. end marker: end event, then a new attempt with the track a listener may have started; 5. otherwise stuck check, then nothing. Never any waiting. | player/DefaultAudioPlayer.java:207-239 | unit: sequence of requests in each state |
| PLY-031 | Silence on replacement | The documentation states that the old track continues until the new one arrives. **This is false**: stopping detaches the old track's buffer, its frames are never served. So there is silence while the new media is being opened. | track/BaseAudioTrack.java:50-63; track/playback/PrimordialAudioTrackExecutor.java:91-101; player/DefaultAudioPlayer.java:88-93,144-157 | voice-diff: replacement by a URL that responds after 1 s |
| PLY-032 | Silence frames | lavaplayer does not make any when it has nothing to give: it is Koe that sends `F8 FF FE` (`40-voice.md`, section 4.2). End marker: never sent over the network. | track/playback/AllocatingAudioFrameBuffer.java:184-195 | voice-diff: last frames of a track |
| PLY-033 | Full buffer | The decoder waits for a free slot. A seek or a stop interrupts this wait. | track/playback/AllocatingAudioFrameBuffer.java:159-182 | voice-diff: 30 s pause, no read of the media |

### 5.4 Position and seeking

| ID | Function | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| PLY-035 | Position | Timestamp of the last frame **handed to voice**. No extrapolation: it advances in 20 ms steps, up to 400 ms ahead of the sound sent. During a requested seek that has not started: the target. | track/playback/LocalAudioTrackExecutor.java:174-178,447-455 | ws-diff: `playerUpdate` over 30 s |
| PLY-036 | Start position | Announced in `TrackStartEvent`, falls back to **0** as soon as decoding begins (observed), then is at least the target at the first frame. `position: 0` is not a seek. Negative: shown as is in `TrackStartEvent`, then brought back to 0 (deduced). Ignored on a non-seekable track. **Makes an OGG fail** (CNT-103). The position written in `encoded` also counts as a start position. | track/playback/PrimordialAudioTrackExecutor.java:46-54,108-111; track/playback/LocalAudioTrackExecutor.java:180-199; player/DefaultAudioPlayerManager.java:260-265 | ws-diff: start at 500, at -5, and through `encoded` |
| PLY-037 | Seek while paused | The target shows for a few milliseconds, then `position` **goes back to the old value** until resume (deduced). | track/playback/LocalAudioTrackExecutor.java:398-409,447-455 | ws-diff: pause, seek, `GET` of the player after 1 s |
| PLY-038 | "Seek ghosting" (default) | While the new position is being prepared, the old sound continues. `position` shows the target, goes back to the old value, then jumps to the new one at the first decoded frame, which empties the buffer at once. | track/playback/LocalAudioTrackExecutor.java:398-409; track/playback/AllocatingAudioFrameBuffer.java:168-181 | voice-diff: HTTP seek slowed by one second |
| PLY-039 | Without "ghosting" | `useSeekGhosting: false`: buffer emptied as soon as requested, silence until the new frame. | track/playback/LocalAudioTrackExecutor.java:186-198,398-405 | voice-diff: same test, option set to `false` |
| PLY-040 | Failing seek | `FAULT` "Something went wrong when seeking to a position.": `TrackExceptionEvent`, buffer emptied, `TrackEndEvent` at the next request (`finished`, or `loadFailed` if no frame had been produced). The sound is cut off. An impossible start position therefore makes the track fail, and in OGG any start position does (CNT-103). | track/playback/LocalAudioTrackExecutor.java:390-396; track/playback/AbstractAudioFrameBuffer.java:36-50 | ws-diff: Xing MP3 beyond the duration |
| PLY-041 | Bounds | Negative: 0. No maximum, `length` is not consulted. | track/playback/LocalAudioTrackExecutor.java:180-191 | ws-diff: -1 then 10 times the duration |
| PLY-042 | Beyond the end | WAV, MP4, FLAC, OGG, Matroska, constant bitrate MP3: `TrackEndEvent` `finished` as soon as the decoder detects the end, buffer discarded. MP3 with a Xing table: exception (CNT-088). Over HTTP, target less than 512 KiB after the end of the file: exception, cause `java.io.EOFException: Cannot skip any further.`. | track/playback/AbstractAudioFrameBuffer.java:36-50; tools/io/SeekableInputStream.java:60-102 | ws-diff: duration + 1 s, one file per format |
| PLY-043 | Seek when everything is decoded | **Never executed** (observed: `position` shows the target and no longer moves, no request). Concerns the last 5 seconds or so of a song and **any track shorter than 5 s**. The old sound goes to the end, then a normal end; `endTime` is no longer checked. Without "ghosting": immediate end. To be fixed on our side. | track/playback/LocalAudioTrackExecutor.java:169-172,254-271,291-311 | ws-diff: 3 s WAV, seek to 1000 |
| PLY-044 | Second seek during the first | **Lost**: if the source is still preparing the first one (an HTTP request), the second is recorded but interrupts nothing. `position` stays frozen on the second target while the sound plays the first, and `endTime` is no longer checked, until a third seek (deduced). To be fixed on our side. | track/playback/LocalAudioTrackExecutor.java:243-283,291-337,363-388 | voice-diff: two seeks 50 ms apart, slow server |
| PLY-045 | Seek during loading | Kept and executed before the first frame. Several requests: the last one wins. In OGG: failure (CNT-103). | track/playback/LocalAudioTrackExecutor.java:243-248,363-388 | voice-diff: two seeks before the media responds |
| PLY-046 | Non-seekable track | Ignored without error, 200 response, `position` unchanged. | track/playback/LocalAudioTrackExecutor.java:180-184; track/BaseAudioTrack.java:76-78 | ws-diff: seek on a radio |
| PLY-047 | `encoded` contains the position | The string in events and player state is re-encoded for each message with the **current** position. Replaying the one from a `TrackEndEvent` therefore starts at the end of the song (TRK-013). | player/DefaultAudioPlayerManager.java:221-239; LL:util/util.kt:44-76,137-141 | ws-diff: replay the `encoded` of the end |
| PLY-048 | Corrected `length` | For MP4 and Matroska only, the duration read from the file replaces `length` at the start of playback if it is not zero. `encoded` keeps the original duration (TRK-008). | track/BaseAudioTrack.java:132-141; container/mpeg/MpegAudioTrack.java:50; container/matroska/MatroskaAudioTrack.java:54; track/DelegatedAudioTrack.java:43-56 | ws-diff: MP4 `encoded` with a wrong duration |

### 5.5 Markers

Lavalink uses markers only for `endTime`, with a single marker at a time. It acts on `REACHED` and `BYPASSED`, and ignores the five other states.

| ID | Function | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| PLY-060 | Setting | A new marker replaces the previous ones (`OVERWRITTEN`); setting `null` removes them (`REMOVED`, never done by Lavalink); an add accumulates them. Position already equal or greater: `LATE`, marker dropped. An `endTime` already passed, or less than or equal to the start position, is therefore **ignored** and the track goes to the end. | track/TrackMarkerTracker.java:21-43 | ws-diff: `position` 5000 and `endTime` 3000 |
| PLY-061 | `REACHED` | When a frame whose timestamp is ≥ the marker is handed to voice. Not checked during a seek. | track/TrackMarkerTracker.java:93-99; track/playback/LocalAudioTrackExecutor.java:447-452 | ws-diff: `endTime` 2000 on a WAV |
| PLY-062 | `BYPASSED` | When a seek to a position ≥ the marker starts: the track ends with `finished`. | track/TrackMarkerTracker.java:106-112; track/playback/LocalAudioTrackExecutor.java:398-409 | ws-diff: `endTime` 5000, seek to 8000 |
| PLY-063 | `STOPPED`, `ENDED` | Stop during decoding, end of the decoding thread. No effect for `endTime`. | track/playback/LocalAudioTrackExecutor.java:135,316-328 | unit: marker beyond the end |
| PLY-064 | List of states | `REACHED`, `REMOVED`, `OVERWRITTEN`, `BYPASSED`, `STOPPED`, `LATE`, `ENDED`. Each marker is signaled only once. | track/TrackMarkerHandler.java:15-45; track/TrackMarkerTracker.java:80-86,114-118 | unit: one scenario per state |

Consequence of decoding ahead: the decoding thread finishes up to 5 s before the end of the sound, and it then removes the markers (`ENDED`) **if it stopped on an error**. An `endTime` located in the remaining frames is therefore no longer applied (deduced). On a normal end the thread stays alive until the last frame and the marker works.

### 5.6 Track and errors

| ID | Function | Exact behavior to reproduce | Source | Evidence |
|---|---|---|---|---|
| PLY-070 | `userData` | Attached to the track object, never written in `encoded`, copied on clone. Empty: `{}`. | track/BaseAudioTrack.java:143-168; LL:util/util.kt:57 | ws-diff: `userData` read back in each event |
| PLY-071 | Cloning | New track with the same information and the same `userData`, **without** position or marker. Used by plugins only. | track/BaseAudioTrack.java:143-148 | unit: clone of a track in progress |
| PLY-072 | Error wrapping | An error already worded by lavaplayer is never rewrapped. Otherwise: `FAULT` "Something broke when playing the track." on opening, `FAULT` "Something went wrong when decoding the track." during decoding, `FAULT` "Something went wrong when seeking to a position." during a seek. | tools/ExceptionTools.java:41-47; track/playback/LocalAudioTrackExecutor.java:121,279,394 | ws-diff: one error in each phase |
| PLY-073 | `TrackExceptionEvent` | `exception` = `message`, `severity` in lowercase, `cause` = `toString()` of the **root** cause, `causeStackTrace` = stack of that cause. Without a cause, the root is the error itself: `com.sedmelluq.discord.lavaplayer.tools.FriendlyException: {message}`. REST loading does not follow this rule (SRC-013). Observed: `java.lang.IllegalArgumentException: Volume > 5.0`. | LL:player/EventEmitter.kt:78-89; LL:util/util.kt:117-123,149-153 | ws-diff: error with and without a cause |
| PLY-074 | Log | `COMMON`: debug `Common failure for {}: {}`. `SUSPICIOUS`: warn `Suspicious exception for {}`. `FAULT`: error `Error in {}`. Context: `playback of {identifier}` at playback. | tools/ExceptionTools.java:109-122; track/playback/LocalAudioTrackExecutor.java:122 | unit: captured log |

---

## 6. Exceptions visible to the client

Texts to reproduce to the letter: clients, including the bot, look for words in `message` and `cause` (AJO-032). The display rule is at the top of this file; the texts specific to each site are in `30-sources.md`.

### 6.1 At load time

`message` is always "Something went wrong while looking up the track." and `severity` always `fault`. The text below is in `causeStackTrace`, line `Caused by: com.sedmelluq.discord.lavaplayer.tools.FriendlyException: {text}`. Its original severity is lost: it is only used for the log.

| Exact text | Original severity | Next cause | When | Rows |
|---|---|---|---|---|
| Unknown file format. | COMMON | none | no probe matches, or all failed | CNT-006, CNT-007, CNT-028 |
| No supported audio tracks present in the file. | COMMON | none | Matroska or WebM without Opus, Vorbis or AAC | CNT-034 |
| No supported audio format in the MP4 file. | COMMON | none | MP4 without an `mp4a` track in the header | CNT-048 |
| MP4 file uses an unsupported format. | COMMON | none | MP4 without fragments or tables | CNT-049 |
| The playlist file contains no links. | COMMON | none | M3U, PLS or text without a full link | PL-008, PL-012, PL-014 |
| That URL is not playable. | COMMON | `java.lang.IllegalStateException: Status code N` | status other than 200, 203, 206, 404 and the followed redirects | CNT-020, CNT-021 |
| Not a valid URL. | COMMON | `java.net.URISyntaxException: …` | address rejected by `java.net.URI` | CNT-020 |
| Connecting to the URL failed. | SUSPICIOUS | Java or Apache network error | unknown name, refused, timeout, TLS | CNT-020 |
| Could not read the file for detecting file type. | SUSPICIOUS | read error | dropped connection while reading the head | CNT-009 |
| The server is giving us garbage. | SUSPICIOUS | none | twelve junk lines before the status line | CNT-099 |

Only through plugins: "Cannot queue loading a track, queue is full." (SUSPICIOUS) and "Something went wrong when looking up the track" (FAULT, without a final period). See PLY-005. Present in the code but unreachable: "ICY protocol is not supported." (COMMON, CNT-099) and "Failed to open file for reading." (SUSPICIOUS, CNT-024).

### 6.2 At playback: `message`

| `message` | `severity` | When | Rows |
|---|---|---|---|
| Something broke when playing the track. | `fault` | failure before the playback loop: opening the media, headers, building the filters at startup | CNT-024, CNT-100, COD-035, PL-039, PLY-072 |
| Something went wrong when decoding the track. | `fault` | failure during decoding | CNT-033, CNT-058, CNT-059, CNT-063, CNT-073, CNT-076, CNT-089, PL-022, PL-036 |
| Something went wrong when seeking to a position. | `fault` | failure of a seek, start position included; any start position in OGG | PLY-040, CNT-088, CNT-103 |
| Unknown MP4 format. | `suspicious` | MP4 neither fragmented nor classic, content changed since loading, or a site's error response read as an MP4 | CNT-059 |
| The audio codec used in the track is not supported, options:\n`type\|codec`\n… | `suspicious` | MP4 without an `mp4a` track at playback | CNT-059 |
| Something went wrong when loading an MP4 format track. | `fault` | failure while choosing the MP4 track | CNT-059 |
| Stream broke when playing OGG track. | `suspicious` | input/output error while reading the Vorbis setup header or the headers of a following chain link | CNT-076 |
| Failed to get next part of the stream. | `suspicious` | failure on an HLS playlist | PL-035 |

Never sent, although present in the code: "The track was unexpectedly terminated." (PLY-025).

### 6.3 At playback: `cause`

`cause` is the Java text of the root cause: full class name, then `: ` and the message if there is one. Without a cause, it is `com.sedmelluq.discord.lavaplayer.tools.FriendlyException: {message}`. A failing filter gives `java.lang.IllegalArgumentException: …` (FLT-020).

| `cause` | Situation | Rows |
|---|---|---|
| `java.lang.RuntimeException: Not success status code: N` | the media address responds with something other than 200, 203 or 206 at playback | CNT-022, CNT-100 |
| `java.io.IOException: Invalid status code from segment data URL: N` | HLS segment rejected | PL-036 |
| `java.io.IOException: Unexpected response code N from HLS stream list` | HLS master playlist rejected | PL-035 |
| `java.io.IOException: Unexpected response code N from stream segments list` | segment list rejected | PL-035 |
| `java.lang.IllegalStateException: No streams listed in HLS stream list.` | master playlist without a variant | PL-037 |
| `java.lang.IllegalArgumentException: Unsupported parameters: X` | `encoded` with an unknown `m3u` container | PL-039 |
| `java.io.EOFException` | truncated WAV, MP3, Matroska or WebM | CNT-033, CNT-089, section 2.2 |
| `java.io.EOFException: Length to read: N actual: M` | truncated MP4 or M4A | CNT-059 |
| `java.io.EOFException: Bit stream needs more bytes` | FLAC cut in the middle of a frame | CNT-063 |
| `java.io.EOFException: Underlying stream ended before the end of a packet.` | OGG cut in the middle of a packet | section 2.5 |
| `java.io.EOFException: Cannot skip any further.` | seek beyond the end of the file | CNT-023, PLY-042 |
| `java.io.FileNotFoundException: {path} (…)` | local file gone since loading | CNT-024 |
| `java.lang.NullPointerException: …`, text generated by the JVM | start position on an OGG; MP4 fragment without an audio track or without a size | CNT-103, CNT-058 |
| `java.lang.IllegalStateException: Failed to create a decoder instance with sample rate X and channel count Y` | 44.1 kHz Opus in OGG, multichannel Opus | CNT-069, COD-001, COD-003 |
| `java.lang.IllegalStateException: Decoding failed with error N` | invalid Opus packet or MP3 frame | COD-002, COD-005 |
| `java.lang.IllegalStateException: Expected decoding to halt, got: N` | invalid first AAC frame | COD-010 |
| `java.lang.IllegalArgumentException: Cannot process a header larger than size 8` | AAC configuration too long in Matroska | COD-008 |
| `java.lang.IllegalStateException: No supported audio tracks in the file.` | Matroska whose content has changed | section 2.2 |
| `java.lang.IllegalStateException: Unexpected lacing count.` | invalid Vorbis headers in Matroska | CNT-045 |
| `java.lang.IllegalStateException: Unsupported track in OGG stream.` | OGG Speex, Theora or other; seek at the end of an OGG | CNT-066, CNT-072 |
| `java.lang.IllegalStateException: Cannot load the next track while the previous one has not been consumed.` | truncated OGG | CNT-073 |
| `java.lang.IllegalStateException: Stream is not positioned at a page header.` | OGG with junk bytes; seek at the end of an OGG | CNT-072, CNT-075 |
| `java.lang.IllegalStateException: Invalid value N for sample rate, should match value M in stream.` | FLAC whose frames contradict the header | CNT-063 |
| `java.lang.IllegalStateException: Mp3 frame not found.` | MP3 whose content has changed | CNT-079 |
| `java.lang.ArrayIndexOutOfBoundsException: Index N out of bounds for length M` | Xing MP3 seek beyond the end, Matroska index out of bounds | CNT-041, CNT-088 |

Network errors carry the texts of Java and Apache HttpClient.

- **With no deeper cause**, so visible in `cause`, texts read in the classes of the real `Lavalink.jar` (httpclient 4.5.14, httpcore 4.4.16): `org.apache.http.NoHttpResponseException: {host}:{port} failed to respond`; `org.apache.http.ConnectionClosedException: Premature end of Content-Length delimited message body (expected: N; received: M)` or `…: Premature end of chunk coded message body: closing chunk expected`; `org.apache.http.TruncatedChunkException: Truncated chunk (expected size: N; actual size: M)`; `org.apache.http.conn.ConnectionPoolTimeoutException: Timeout waiting for connection from pool` (but see PLY-025). The numbers have a thousands separator.
- **With a Java cause**: connection refused or too slow. `HttpHostConnectException` and `ConnectTimeoutException` ("Connect to {host}:{port} [{addresses}] failed: {Java text}") appear only at load time, in `causeStackTrace`; at playback, `cause` shows the Java error they contain, `java.net.ConnectException: …` or `java.net.SocketTimeoutException: …`.
- **Java texts**: the only certain ones are those lavaplayer compares before reconnecting, "Connection reset", "Read timed out" and "SSL peer shut down incorrectly" (tools/io/HttpClientTools.java:211-255). The others have to be recorded on the real server, one case per failure (same point as `30-sources.md`, section 17).

---

## 7. Compatibility pitfalls

From the most surprising to the most expected. **Keep**: a client can see it, we do the same. **Fix**: a lavaplayer defect, the advice is to depart from it. **Either way**: both are defensible. These are opinions; the decisions are at the end of the section.

1. **An ordinary radio M3U playlist becomes a silent HLS.** An `#EXTINF:` line followed by an address is enough. The track loads, starts, produces no sound and ends with `finished`, without an exception. **Fix**: follow the entry. PL-003, PL-004, PL-006.
2. **A seek no longer works once the whole file is decoded**, so in the last 5 seconds of a song and on any track shorter than 5 s. The response is 200 and `position` freezes on the target (observed); the old sound continues and `endTime` no longer acts. A second seek sent during the first is lost the same way, and a volume or filter change no longer has any effect (deduced). **Fix.** PLY-043, PLY-044, COD-044.
3. **An OGG file started with a start position fails**, in Opus, Vorbis or FLAC: `TrackExceptionEvent` then `loadFailed`, without a sound. Yet resuming a song where it had stopped is common. **Fix.** To be observed on the real server (deduced). CNT-103.
4. **An error during playback is announced up to 5 s before the end of the sound, then the end says `finished`.** `loadFailed` arrives only if no frame was produced. **Keep.** But the order exception then end is not guaranteed in the reference: **fix** by guaranteeing it (AJO-033). PLY-016 to PLY-018.
5. **`message` says nothing at load time, and `cause` contains Java class names** at playback (`java.lang.RuntimeException: Not success status code: 403`). Some clients look for words in them. **Keep** the texts of section 6 to the letter.
6. **Some network errors give no event.** Taken for an interruption, they stop decoding silently: `TrackStuckEvent` after 10 s, never an end (deduced). **Fix**: exception then end. PLY-025.
7. **Without a voice connection, nothing ends.** A failing track only sends `TrackExceptionEvent`; `TrackEndEvent` requires someone to read the frames, otherwise it is `cleanup` after 60 to 70 s. **Keep.** PLY-016, PLY-021, PLY-022.
8. **`position` goes backwards.** It falls back to 0 after a start at 500 ms, returns to the old value during a seek, and stays there if the player is paused. **Keep.** PLY-036 to PLY-038.
9. **`encoded` changes with each message**, because it contains the current position. Replaying the one from a `TrackEndEvent` starts at the end of the song. **Keep.** PLY-047.
10. **MP3 at 24 kHz or less (speech synthesis, old podcasts): duration doubled, seek lands at half the requested time.** 1152 samples per frame instead of 576. **Fix.** CNT-085, CNT-087.
11. **A fragmented MP4 without an index loses its first fragment**, and a file with a single fragment ends with no sound and no error (deduced). **Fix.** CNT-101.
12. **An OGG Opus encoded from a CD does not play**: the original sample rate, 44100, is used to open the decoder. A voice note at 16000 plays, but its duration is tripled. **Fix**: Opus is always decoded at 48000. CNT-069.
13. **`position: 0` sent during playback of a local MP3 without an ID3 tag ends the track** (byte −8). **Fix.** CNT-087.
14. **The volume follows a tangent**, not a straight line: 50 is −7.6 dB, 150 is +7.8 dB. From 400 on, an integer overflow turns the peaks into crackling. **Keep** the curve, **fix** the overflow. COD-039, COD-040.
15. **The volume acts at once, the filters up to 5 s later.** The volume redoes the buffer, with a one-second ramp; the filters do not touch it. **Keep** the ramp; **either way** for the filter delay. COD-034, COD-043, COD-046.
16. **Replacing a track leaves a silence**, although the lavaplayer code states the opposite. **Keep**: it is the simplest. PLY-031.
17. **HLS is reduced to the minimum.** First listed variant whatever its bitrate, start at the oldest segment, `#EXT-X-ENDLIST` ignored, playlist requested again before each segment, no redirects. `.aac`, MP3, fragmented MP4 or encrypted segments end with no sound and no error. **Fix** at least what is silent, with an exception. PL-018 to PL-038.
18. **OGG: the whole file is read through before the first sound**, then the seek lands to within a page. A truncated file ends in an exception, a chained stream resets `position` to 0. **Fix** both (decision 18). CNT-071 to CNT-074.
19. **Matroska: `TimecodeScale` is ignored**, the chosen track is the first Opus one, otherwise the **last** of the others, and tags placed at the end of the file are not read. A live WebM or a file of 2 to 4 GiB is rejected. **Fix** the time scale, **keep** the track choice. CNT-036 to CNT-042.
20. **Direct passthrough of Opus frames is strict** (six conditions), and its first frame carries timestamp 20 instead of 0. **Keep**, otherwise `position` differs by 20 ms. COD-021 to COD-025.
21. **PLS with eleven entries or more: the entry played is not `File1`**, but the first one of a Java hash table. **Either way.** PL-011.
22. **Multichannel: no mixing.** The first two channels are kept, the others dropped. In Vorbis 5.1, the right channel disappears. **Either way.** COD-026.
23. **The default resampling is a linear interpolation.** A finer algorithm is more expensive and makes a strict comparison fail. **Keep** for `LOW`. COD-028.
24. **The end of a track is cut off**: up to 128 ms depending on the format. Playing the whole end gives a few more frames. **Either way**, with a tolerance in the bench. COD-038.
25. **The samples do not fall in the same place depending on the format.** An MP3 with a LAME tag loses its priming in mpg123, an M4A keeps it, and AAC comes out with the delay of the fdk-aac limiter. A Rust library will make other choices: the bench must align the sounds before comparing them. **Either way**, within a few tens of milliseconds. COD-006, COD-007, CNT-053.
26. **ADTS is always a live stream**, even a local file. A TS is recognized only if the audio appears in the first five packets, and is often titled `Service01`. **Keep.** CNT-091, CNT-094, CNT-095.
27. **MP3 detection accepts almost anything** (a single valid header in the first 1000 bytes), and a MIME type with parameters is not used as a hint. **Keep.** CNT-003, CNT-077.
28. **Redirects: the title coming from a playlist is lost, 308 is rejected**, and a redirect that appears after loading makes playback fail. **Keep** the first two, **fix** the last one. CNT-021, CNT-100.
29. **Some old radios respond `ICY 200 OK`**: an ordinary Rust HTTP client sees an error there. **Keep** accepting it. CNT-099.
30. **WAV: 8-bit and floating point are rejected**, a block of odd size makes the file unreadable, and the announced duration is trusted without any check. **Keep** the rejections; **either way** for the odd block. CNT-026 to CNT-030.
31. **A missing duration does not mean a live stream.** FLAC and Matroska without a duration give `length` = 0 and `isStream` = `false`. **Keep.** CNT-039, CNT-061.
32. **`endTime: null` does not remove the limit**, and a limit already passed is ignored without error. **Keep.** PLY-023, PLY-060.
33. **Only one `TrackStuckEvent` per track**, even if it gets stuck ten times. **Keep.** PLY-019.
34. **A one-byte Opus packet, normal in DTX mode, ends an OGG track.** **Fix.** COD-002.
35. **Two different silences**: `FC FF FE` for a volume at 0, `F8 FF FE` for an absence of frames. **Keep.** COD-020.
36. **Nothing is bounded**: playlists, OGG seek table, comments, local M3U pointing to a radio, HLS waits. **Fix**, it is a project rule. PL-002, PL-006, PL-026, CNT-067, CNT-071.

### Decisions

Rule: we fix what cuts the sound or misleads the client, we keep the rest. All the **Keep** and all the **Fix** above are adopted. Details:

| Pitfall | Decision |
|---|---|
| 14 | Product computed in 64 bits then clamped to 16 bits. |
| 8 | `position` no longer goes backwards: a start or a seek shows the target, then the time of the sound sent. |
| 15 | A filter is heard as fast as the volume, in 400 ms at most: the 5 s reserve is taken before decoding (`../design.md`, section Tampons). PLY-001, PLY-002, COD-034 and COD-043 to 046 are replaced by this rule. The volume ramp is kept. |
| 17 | A segment that lavaplayer's HLS cannot read gives a clear exception. Actually reading it will wait until a real stream calls for it. |
| 18 | A format change in the middle of a track does not touch `position`, which continues instead of restarting from 0: OGG radio as chained streams, ADTS that changes sample rate (CNT-092), YouTube client change. This is what lavaplayer wanted for OGG (comment in `OggAudioTrack.java`), without achieving it. |
| 21 | The entry played is `File1`. |
| 22 | No mixing, but the true left and right channels, according to the order specific to each format. |
| 24 | The whole end is played. |
| 25 | The bench aligns the sounds, up to 100 ms, before comparing them. |
| 28 | A redirect that appears after loading is followed, with the same address check. |
| 30 | A WAV block of odd size is accepted. |

mpg123 (LGPL) and fdk-aac (Fraunhofer license) are not reused: the candidate decoders are in `docs/design.md`.

---

## 8. Native libraries

A single shared library, `connector`, called through JNI, contains everything. The four codecs and the resampler are statically linked into it; on Windows, mpg123 is a separate DLL. The FLAC decoder, the equalizer, the volume and all the containers are in Java.

### 8.1 List

Versions declared in `natives/build.gradle:11-16`. The C sources are not in the repository: they are downloaded at build time (lines 18 to 115).

| Name | Declared version | License | Role | Functions called |
|---|---|---|---|---|
| libopus | 1.3 | BSD, 3 clauses | Opus decoding and encoding | `opus_encoder_create`, `OPUS_SET_COMPLEXITY`, `opus_encode`, `opus_decoder_create`, `opus_decode` (natives/connector/opus.c) |
| mpg123 | 1.25.10 | **LGPL 2.1** | MP3 decoding | `mpg123_new(NULL)`, `mpg123_open_feed`, `mpg123_decode` (natives/connector/mpg123.c) |
| fdk-aac | 2.0.0 | Fraunhofer's own license, **with no patent rights** | AAC-LC, SBR, PS decoding | `aacDecoder_Open`, `ConfigRaw`, `Fill`, `DecodeFrame`, `GetStreamInfo` (natives/connector/fdk-aac.c) |
| libvorbis | 1.3.6 | BSD, 3 clauses | Vorbis decoding | `vorbis_synthesis_*` API (natives/connector/vorbis.c) |
| libogg | 1.3.3 | BSD, 3 clauses | structures that libvorbis needs; the OGG container is read in Java | none of its own |
| libsamplerate | 0.1.9 | BSD, 2 clauses | resampling | `src_new`, `src_process`, `src_reset` (natives/connector/samplerate.c) |
| connector, lavaplayer | 2.2.7 | Apache-2.0 | JNI binding; processor time measurement on Linux and Windows | — |

- **Licenses**: only lavaplayer's is in the repository (`LICENSE`). The others come from general knowledge of these projects, so they are NOT CHECKED here. They matter little as long as none of these libraries is reused; libopus will probably be, for encoding.
- **Build**: `-O3`, with no option that changes the result (`natives/build.gradle:182-183,222-223`; `natives/connector/CMakeLists.txt:21-31`).
- **Versions actually shipped**: version strings found in the binaries for `darwin` (libopus 1.3, libvorbis 1.3.6, libsamplerate 0.1.9) and `linux-x86` (libopus 1.3, libvorbis 1.3.6). **None** in `linux-x86-64`, `linux-aarch64`, `linux-musl-*` and `win-*`, so in those the images use: versions NOT CHECKED. All are identical, byte for byte, to those of the real `Lavalink.jar` 4.3.0.
- **Settings read in these binaries** (initialization constants, found in the four 64-bit Linux libraries and in the macOS one): mpg123, options `0x8040`, "gapless" included; libopus, bitrate `OPUS_AUTO`, that is 3000 + sample rate × channels; fdk-aac, limiter 15 ms and 50 ms, automatic mode, channel reordering enabled. The meaning of these constants comes from the libraries' documentation, not from the repository.
- **Comparing**: another version of libopus or another decoder does not produce the same bytes. Outside direct passthrough, compare the decoded sound with a tolerance, never the frames.

### 8.2 Unchecked points

| Point | Rows | How to settle |
|---|---|---|
| libopus: actual bitrate, expected at 99 kbit/s | COD-015 | `voice-diff`: average frame size, about 247 bytes |
| fdk-aac: limiter delay, dynamic range reduction, 5.1 channel order | COD-007, COD-026 | `pcm-diff`: saturated AAC, measuring the offset, then 5.1 with one frequency per channel |
| mpg123: number of samples removed at the start and at the end, effect after a seek | COD-006 | `pcm-diff`: LAME MP3, count the samples |
| Chained OGG Vorbis: reinitialization of the same decoder | CNT-074 | `voice-diff`: two concatenated Vorbis |
| libvorbis: effect of the wrongly typed return when a header is invalid | COD-004 | `ws-diff`: OGG Vorbis with a corrupted header |
| Versions of the 64-bit Linux and Windows binaries, licenses of the C libraries | 8.1 | the projects' websites |
| Java error texts (network, missing file, `NullPointerException`) | 6.3 | one case per failure on the real server |
| Order of PLS entries | PL-011 | simulated outside Java: `rest-diff` on a PLS with eleven entries |
| Volume: multipliers computed outside Java | COD-039 | `unit` vectors produced by the real class |
| Marked "deduced", the most important: OGG with a start position, first MP4 fragment lost, silent radio M3U, second seek lost, position during pause, truncated OGG, seek at the end of an OGG, MP3 at byte −8, silent interruption, damaged TS packet, `BYTERANGE`, volume without effect at the end of a track | CNT-103, CNT-101, PL-004, PLY-044, PLY-037, CNT-073, CNT-072, CNT-087, PLY-025, CNT-097, PL-028, COD-044 | the test indicated on each row |
