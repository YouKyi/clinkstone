# Player and filters

## Assembly

- The server validates the configuration and builds `Player::new(Config)`.
  The player limits the queue to 1–3,000 frames, Opus complexity to 0–10
  and the stuck threshold to a positive or zero value. The application
  installs the `tracing` collector.
- Register listeners with `listen` before `play`. They are called
  in order, off the pacing thread. They must stay short. `Start`
  precedes the opening of a track requested by `play`. The server can
  attach its data to the `Arc<TrackInfo>` kept in the events.
  `Playing::duration` accounts for the media correction.
- `Track::new` takes a single-use opening. It runs on
  the track thread and returns a `Box<dyn media::Reader>` or a
  `TrackError`. The source bounds the timeouts for reading, opening and
  seeking. A stop detaches the track immediately and ignores late
  results. The player accepts up to 64 KiB per Opus packet and 1,048,576
  PCM values per block. It rereads `format()` after each block. The media
  places the front left and right channels first.
- `Track::new(…).with_guard(object)` ties the object to the current or
  next track. The player drops it at the end, on stop, on replacement,
  on cancellation or on its destruction, even if the thread is still waiting.
  Its destructor can run under the pacing lock and must
  signal the stop without waiting or allocating.
- `set_next(Some(track))` reserves the next one. Its thread waits on a
  condition distinct from the filling. Opening starts when at most
  10 s of source remain, right at the request if this threshold is past, at the
  latest at end of decoding or on error. Samples are counted
  before `timescale`, from the point returned by `Reader::seek`.
  A backward seek keeps an already opened track. The next track prepares
  one frame apart, up to three if it is re-encoded without a chaining
  effect. Its events follow the end of the first track.
  A stop, a replacement, cleanup or
  `set_next(None)` cancels the next track. With no current track, it starts.
- On the API side, use `Filters::bands` and `Filters::is_finite` when reading
  the settings. Effect bounds are checked when the chain is
  built. Future plugin filters precede `lowPass`.

## Pacing

Call `provide` every 20 ms with a buffer of `MAX_PACKET` bytes.
The result gives the written size and the position in ms. `None` indicates
that no frame was provided. A buffer that is too small consumes nothing.
The queue holds 20 frames by default. The first consumption after the
end of decoding can announce `Finished` early. Keep calling
`provide` to play the remaining frames, even if `status().track` is empty.

The producer wakes up in batches. The pacing tries the state lock
once then eight times with `spin_loop`. In case of prolonged contention,
it can serve a copy of the head of the queue, only once. The
monitoring thread is woken to confirm the removal and process the
markers. A command or a state query that gets ahead of it
confirms the removal itself. Any modification that invalidates the
head must go through `Shared::control`. If the lock stays held without a usable
copy, `try_provide` returns `Poll::Pending`. The pacing can then
serve the other voices before retrying. `Poll::Ready(None)` indicates
a request completed without a frame. `provide` returns `None` in both cases.

## Verification in Docker

- `tools/cargo test -p player` runs the local tests.
- `crates/player/check` compares the player with the pinned official image.
  The lines of `reference/scenarios` give the name, the media, the
  number of blocks, the filters, the volume, then the commands.
  `feed:N` releases N blocks, `take:N` requests N frames, `drain` plays the rest.
  Pacing is logical. The Java then Rust CPU measurements are isolated,
  in release, at one CPU and 768 MiB, per minute of input after warm-up.
- `crates/player/check cadence` uses a single thread at real 20 ms and
  64 players that re-encode, on one then two Docker cores.
  `PLAYER_COUNT=128 crates/player/check cadence` pushes the load.
  Each additional read of the media proves that the previous packet
  is queued or has been consumed. The bench counts proven
  misses, empty queues and undetermined contentions separately. After the
  real measurement, it holds the lock during one request per player
  to reproduce a preemption deterministically.

Excluding time stretching, the tolerance is 2 PCM steps. Passthrough requires
the original bytes. After encoding, the signal-to-error ratio must
reach 24 dB (maximum RMS difference of 6.31% for Opus
quantization), the level stays within 1 dB and silence is exact. For
[WSOLA](https://sps.ewi.tudelft.nl/Education/courses/ee4c03/assignments/audio_lpc/roelands93icassp.pdf),
the bench checks duration within 0.1%, pitch within 0.05 semitone, level
within 1 dB and the largest step within 1.5 times that of the JAR. Common positions
must coincide. The full flush of SINC and WSOLA can add
frames at the end of a track (decision 24).
