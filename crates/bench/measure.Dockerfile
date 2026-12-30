FROM rust:1.100.1-slim-trixie@sha256:ad7ede69a91f2774ba938f9beeb7971568f056854f269b7be7b27cfb4d72062e AS build
RUN apt-get update && apt-get install -y --no-install-recommends cmake make
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates crates
COPY docs/inventory/30-sources.md docs/inventory/
# Extracted files can be older than the artifacts of another run in the Cargo cache.
RUN --mount=type=cache,id=lvrs-bench-registry,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,id=lvrs-bench-target,target=/target,sharing=locked \
    find crates -name '*.rs' -exec touch {} + && \
    CARGO_TARGET_DIR=/target cargo --config 'target."cfg(unix)".runner = ["cp","-t","/tmp"]' \
        test --locked --release -j2 -p bench --test assembly && mv /tmp/assembly-* /tests \
    && /tests --list | grep -Fx 'measure::run: test'

FROM debian:trixie-slim
RUN apt-get update && apt-get install -y --no-install-recommends ffmpeg python3 iproute2 \
    && rm -rf /var/lib/apt/lists/*
COPY --from=build /tests /tests
COPY crates/sources/reference/site_scenarios.py /src/
COPY crates/bench/site.py /bench.py
WORKDIR /work
