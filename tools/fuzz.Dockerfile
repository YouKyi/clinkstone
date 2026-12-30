# Fuzzing-only image. The same rustc as production, hence the same libraries,
# with clang to instrument libopus and libsamplerate.
ARG BASE
FROM $BASE
RUN apt-get update && apt-get install -y --no-install-recommends clang libclang-rt-dev llvm g++ \
    && rm -rf /var/lib/apt/lists/*
RUN cargo install cargo-fuzz --version 0.13.2 --locked --root /usr/local \
    && rm -rf /usr/local/cargo/registry
