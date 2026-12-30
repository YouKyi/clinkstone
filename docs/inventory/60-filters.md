# 60 — Filters

The ten filters of Lavalink 4.3.0: chain, settings, formulas, errors.

**Source**: `L/` = `.refs/lavalink/LavalinkServer/src/main/java/lavalink/server/player/`, `D/` = `.refs/lavadsp/src/main/java/com/github/natanbc/lavadsp/`, `P/` = `.refs/lavaplayer/main/src/main/java/com/sedmelluq/discord/lavaplayer/`. "Observed" = recorded on the official image on December 26, 2026.

Audio is processed at 48 kHz, stereo, as `float` between -1 and 1. `x` is the input sample, `y` the output. Each channel has its own state.

## 1. Chain

| ID | Function | Exact behavior | Source | Evidence |
|---|---|---|---|---|
| FLT-001 | Activation | The chain exists only if **at least one** filter present changes something ("Active if" column, section 2). Otherwise it is removed and an Opus track passes through without re-encoding. | `L/LavalinkPlayer.kt`, `L/filters/FilterChain.kt` | `voice-diff` (packets identical to the source) |
| FLT-002 | Filters present but neutral | As soon as the chain exists, **all** filters present are built, even those that change nothing. So their errors count: `{"vibrato":{"depth":0},"volume":0.5}` makes the track fail, `{"vibrato":{"depth":0}}` alone does not. | `L/filters/FilterChain.kt`, observed | `ws-diff` |
| FLT-003 | Processing order | Audio goes through the plugin filters (last registered first), then `lowPass`, `channelMix`, `rotation`, `distortion`, `vibrato`, `tremolo`, `timescale`, `karaoke`, `equalizer`, `volume`. The reverse of the JSON order. | `L/filters/FilterChain.kt` `buildChain` | `pcm-diff` (two filters that do not commute) |
| FLT-004 | Position in playback | Decoding, channel count, resampling, **filters**, conversion to 16 bits, player volume, Opus. | `P/filter/AudioPipelineFactory.java` | `pcm-diff` |
| FLT-005 | Conversion to 16 bits | `y = truncate(x * 32768)`, clamped between -32768 and 32767. | `P/filter/FinalPcmAudioFilter.java` | `pcm-diff` |
| FLT-006 | Change during playback | The new chain takes effect at the next decoded block, without cutting the track. The old one is flushed (`flush`) first. Frames already buffered are not redone: the effect is heard after they are played, up to 5 s later (COD-034). | `P/filter/UserProvidedAudioFilters.java` | `voice-diff` (delay before the effect) |
| FLT-007 | Working block | `lowPass`, `vibrato` and `distortion` process in blocks of 4096 samples. Beyond that, the reference rereads the **start** of the block: the audio repeats. Ours reads what follows. | `D/ConverterPcmAudioFilter.java` | accepted difference, `unit` |
| FLT-008 | Position with `timescale` | `state.position` follows the time of the **output**: at speed 2, 10 s listened count as 10 s, not 20. | `P/filter/FinalPcmAudioFilter.java` | `voice-diff` |

## 2. Settings

Bounds are checked only at **construction**, so at playback: the `PATCH` responds 200.

| ID | Filter | Fields and default values | Active if | Error at playback | Evidence |
|---|---|---|---|---|---|
| FLT-010 | `volume` | number | ≠ 1 | `Volume < 0.0`, `Volume > 5.0` | `ws-diff` |
| FLT-011 | `equalizer` | `[{"band":0-14,"gain":n}]` | one band ≠ 0 | none, a gain of 9 passes. Band outside 0 to 14: 500 on `PATCH` (JOU-014). | `rest-diff` |
| FLT-012 | `karaoke` | `level` 1, `monoLevel` 1, `filterBand` 220, `filterWidth` 100 | always | none | `pcm-diff` |
| FLT-013 | `timescale` | `speed` 1, `pitch` 1, `rate` 1 | a field ≠ 1 | `speed <= 0`, `pitch <= 0`, `rate <= 0`. No maximum: `rate` 1000 passes. | `ws-diff` |
| FLT-014 | `tremolo` | `frequency` 2, `depth` 0.5 | `depth` ≠ 0 | `Frequency <= 0`, `Depth <= 0`, `Depth > 1` | `ws-diff` |
| FLT-015 | `vibrato` | `frequency` 2, `depth` 0.5 | `depth` ≠ 0 | `Frequency <= 0`, `Frequency > max (14.0)`, `Depth <= 0`, `Depth > 1` | `ws-diff` |
| FLT-016 | `distortion` | `sinOffset` 0, `sinScale` 1, `cosOffset` 0, `cosScale` 1, `tanOffset` 0, `tanScale` 1, `offset` 0, `scale` 1 | a field ≠ default | none | `pcm-diff` |
| FLT-017 | `rotation` | `rotationHz` 0 | ≠ 0 | none | `pcm-diff` |
| FLT-018 | `channelMix` | `leftToLeft` 1, `leftToRight` 0, `rightToLeft` 0, `rightToRight` 1 | a field ≠ default | none | `pcm-diff` |
| FLT-019 | `lowPass` | `smoothing` 20 | > 1 | none, even 0 | `pcm-diff` |
| FLT-020 | Error shape | `TrackExceptionEvent`: `message` "Something broke when playing the track.", `severity` `fault`, `cause` `java.lang.IllegalArgumentException: <text>`. Then `TrackEndEvent` `loadFailed` when the buffer has been read. | — | observed | `ws-diff` |
| FLT-021 | Infinite or null values | `NaN` and infinity do not exist in JSON. `1e999` becomes infinity when read: ours rejects it with 400. | — | — | `unit` |

## 3. Formulas

| ID | Filter | Computation | Source | Evidence |
|---|---|---|---|---|
| FLT-030 | `volume` | For `v` ≤ 1.5: `m = tan(v * 0.79) * 10000`, otherwise `m = 24612 * (v * 100) / 150`. `y = clamp(x * m / 10000)`. If `v` is within 0.02 of 1, the audio passes unchanged (observed at 1 and at 1.01). The filter still counts as active if `v` ≠ 1 (FLT-010). | `D/util/VectorSupport.java` | `pcm-diff` |
| FLT-031 | Player volume | A **similar but distinct** computation, on the 16-bit integers: `20-media-and-player.md`. | `P/natives` or Java depending on the path | `pcm-diff` |
| FLT-032 | `equalizer` | 15 band-pass filters in parallel. For each band: `b[n] = α(x[n] - x[n-2]) + γ·b[n-1] - β·b[n-2]`. `y = clamp(4 · (x/4 + Σ gain·b))`. α, β, γ table: `P/filter/equalizer/Equalizer.java`, to copy as is. | same file | `pcm-diff` |
| FLT-033 | `karaoke` | `C = exp(-2π·width/fs)`, `B = -4C/(1+C) · cos(2π·band/fs)`, `A = √(1 - B²/4C) · (1 - C)`. `s = A·(g+d)/2 - B·s1 - C·s2`, `o = s · monoLevel · level`. `g' = g - d·level + o`, `d' = d - g·level + o`. Output not clamped. | `D/karaoke/KaraokeConverter.java` | `pcm-diff` |
| FLT-034 | `tremolo` | `y = x · ((1 - p/2) + p/2 · sin φ)`, `φ += 2π·f/fs`, starting phase 0. Phase in `float` never wrapped back to 2π: it drifts over a long track. Ours wraps it back. | `D/tremolo/TremoloPcmAudioFilter.java`, `D/util/VectorSupport.java` | `pcm-diff` |
| FLT-035 | `vibrato` | Delay = `(sin φ + 1)/2 · p · 96 + 3` samples, circular buffer of 192, 4-point Hermite interpolation. Maximum frequency 14 Hz. | `D/vibrato/VibratoConverter.java` | `pcm-diff` |
| FLT-036 | `distortion` | `y = clamp(offset + scale · (sinOffset + sin(x·sinScale)) · (cosOffset + cos(x·cosScale)) · (tanOffset + tan(x·tanScale)))`. | `D/distortion/DistortionConverter.java` | `pcm-diff` |
| FLT-037 | `rotation` | `g' = g · (1 + sin φ)/2`, `d' = d · (1 - sin φ)/2`, `φ += 2π·f/fs`. Negative `f` accepted. | `D/util/VectorSupport.java` | `pcm-diff` |
| FLT-038 | `channelMix` | `g' = clamp(ll·g + rl·d)`, `d' = clamp(lr·g + rr·d)`. | `D/util/VectorSupport.java` | `pcm-diff` |
| FLT-039 | `lowPass` | `v += (x - v)/smoothing`, `y = v`. First sample: `v = x`. A seek resets it. | `D/lowpass/LowPassConverter.java` | `pcm-diff` |
| FLT-040 | `timescale` | SoundTouch 2.0.0, one instance per channel. `speed` changes the tempo, `pitch` the pitch, `rate` both. | `.refs/lavadsp/natives/timescale/` | `measurement` |

## 4. Decisions

| Topic | Decision |
|---|---|
| Timescale | SoundTouch is under LGPL. We write our own overlap-add (WSOLA) from the public description of the method, **without reading or translating** its code. Compared by measurement, not sample by sample: duration within 0.1%, pitch within 5 cents of a semitone, no click, level within 1 dB. |
| `timescale` with two channels | The reference stretches each channel separately, which can shift them apart. Ours picks a single overlap for both. |
| `timescale` bounds | The reference has none. A `speed` of 1e-9 would produce endless output: ours bounds the output **per block** and processes the rest in the next block, without rejecting the value. |
| `pcm-diff` comparison | Same 48 kHz stereo WAV input, same settings. Maximum allowed difference: 2 steps of 16 bits per sample, except `timescale`. |
