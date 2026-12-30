# Build image, pinned by digest (version and digest change together).
FROM rust:1.100.1-slim-trixie@sha256:ad7ede69a91f2774ba938f9beeb7971568f056854f269b7be7b27cfb4d72062e
RUN rustup component add clippy rustfmt && rustup target add wasm32-unknown-unknown
# opusic-sys compiles libopus for the target architecture.
RUN apt-get update && apt-get install -y --no-install-recommends cmake make \
    && rm -rf /var/lib/apt/lists/*
