# Fuzzing the parsers

One target per format or protocol coming from the network. `fuzz/` has its own workspace and goes neither into the image nor into the binary. The containers have no network. libopus and libsamplerate also go through AddressSanitizer.

```sh
tools/fuzz build            # all targets, then tools/fuzz build mp3 for a single one
tools/fuzz seeds            # requires target/media/bench/input, produced by crates/media/check
tools/fuzz run 120          # two targets at a time, two minutes at most each
tools/fuzz measure mp3      # time and memory of the worst input of the corpus
```

An input is a defect if it panics, touches forbidden memory, requests more than 100 MB at once or costs more than one second of compute. It is then found in `target/fuzz/artifacts/` and is replayed like this, `NAME` being the target:

```sh
tools/fuzz replay NAME target/fuzz/artifacts/NAME-crash-…
```

The defect is fixed at its root, with an ordinary test in the crate concerned. Private entry points are opened by `cfg(fuzzing)`, which only `cargo-fuzz` sets.

The build uses the production rustc with `RUSTC_BOOTSTRAP=1`, without nightly.
