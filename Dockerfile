FROM --platform=$BUILDPLATFORM rust:1.100.1-slim-trixie@sha256:ad7ede69a91f2774ba938f9beeb7971568f056854f269b7be7b27cfb4d72062e AS tools
COPY tools/image-tools /tmp/
RUN apt-get update && apt-get install -y --no-install-recommends curl xz-utils git \
    && rm -rf /var/lib/apt/lists/* && sh /tmp/image-tools
WORKDIR /src

FROM tools AS audit-plugins
COPY deny.toml /tmp/deny.toml
COPY plugins/Cargo.toml plugins/Cargo.lock ./
COPY plugins/sdk sdk
COPY plugins/example-source example-source
COPY plugins/fixtures fixtures
COPY plugins/audiomack audiomack
COPY plugins/audius audius
# The server's exceptions for DAVE do not apply to guest modules.
RUN --mount=type=cache,id=lvrs-registry,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,id=lvrs-advisories,target=/root/.cargo/advisory-dbs,sharing=locked \
    sed '/^ignore = \[/,/^\]$/d' /tmp/deny.toml > deny.toml && \
    cargo deny --workspace --locked check --hide-inclusion-graph

FROM tools AS audit
COPY Cargo.toml Cargo.lock deny.toml ./
COPY crates crates
RUN --mount=type=cache,id=lvrs-registry,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,id=lvrs-advisories,target=/root/.cargo/advisory-dbs,sharing=locked \
    cargo deny --workspace --locked check --hide-inclusion-graph

FROM tools AS cross
ARG TARGETARCH
ARG TARGETVARIANT
RUN case "$TARGETARCH/$TARGETVARIANT" in \
        amd64/) deb=amd64; arch=x86_64; abi=gnu ;; \
        arm64/*) deb=arm64; arch=aarch64; abi=gnu ;; \
        arm/v7) deb=armhf; arch=arm; abi=gnueabihf ;; \
        *) exit 1 ;; \
    esac && \
    if [ "$deb" != "$(dpkg --print-architecture)" ]; then dpkg --add-architecture "$deb"; fi && \
    apt-get update && apt-get install -y --no-install-recommends cmake make "musl-dev:$deb" "g++-$(echo "$arch" | tr _ -)-linux-$abi" && \
    rm -rf /var/lib/apt/lists/* && \
    target="${arch}-unknown-linux-musl${abi#gnu}" && \
    if [ "$arch" = arm ]; then target=armv7-unknown-linux-musleabihf; fi && \
    rustup target add "$target" && \
    printf 'export TARGET_CC=%s TARGET_CXX=%s TARGET_AR=%s TARGET=%s\n' \
        "$arch-linux-musl${abi#gnu}-gcc" "$arch-linux-$abi-g++" "$arch-linux-$abi-ar" "$target" > /toolchain

FROM cross AS compile
COPY --from=audit /src/ .
COPY tools/image-licenses /tmp/
ARG SOURCE_DATE_EPOCH=0
# Set to "he-aac" to decode AAC+ radios in full. Patents remain active in the United States until the end of 2027.
ARG LVRS_FEATURES=
ENV CARGO_PROFILE_RELEASE_STRIP=symbols CARGO_PROFILE_RELEASE_PANIC=unwind
# Sources extracted from an archive can be older than the Cargo cache.
RUN --mount=type=cache,id=lvrs-registry,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,id=lvrs-target,target=/target,sharing=locked \
    . /toolchain && export CARGO_TARGET_DIR=/target && \
    test -z "${RUSTC_BOOTSTRAP+x}" && rustc -Vv | grep -Fx 'release: 1.100.1' && \
    export "CARGO_TARGET_$(echo "$TARGET" | tr 'a-z-' 'A-Z_')_LINKER=rust-lld" && \
    find crates -type f -exec touch {} + && \
    cargo auditable build --locked --release --jobs 2 --target "$TARGET" -p clinkstone \
        --no-default-features --features "$LVRS_FEATURES" && \
    cargo tree --locked --offline --target "$TARGET" -p clinkstone --prefix none --format '{p} {f}' \
        --no-default-features --features "$LVRS_FEATURES" | grep '^ruaac ' > /tmp/aac && \
    { [ -n "$LVRS_FEATURES" ] || ! grep he-aac /tmp/aac; } && \
    install -Dm755 "/target/$TARGET/release/clinkstone" /out/usr/local/bin/clinkstone && \
    readelf -S /out/usr/local/bin/clinkstone | grep -F .dep-v0 && \
    sh /tmp/image-licenses && mkdir -p /out/opt/Lavalink/plugins

FROM compile AS distribution
WORKDIR /out/opt/Lavalink
COPY LICENSE NOTICE ./
COPY licenses licenses
COPY tools/licenses licenses
COPY --chmod=0444 tools/application.yml ./

FROM distribution AS package
COPY tools/clinkstone.service ./
# Context timestamps and local permissions are not part of the delivery.
RUN set -eu; arch=$TARGETARCH; if [ "$arch" = arm ]; then arch=armv7; fi; \
    name="clinkstone-linux-$arch.tar.gz"; \
    mkdir /archives && cp /out/usr/local/bin/clinkstone . && \
    tar --sort=name --format=gnu --mtime=@0 --owner=0 --group=0 --mode=u=rwX,go=rX \
        -cf /tmp/release.tar . && cd /archives && \
    gzip -n -c /tmp/release.tar > "$name" && sha256sum "$name" > "$name.sha256"

FROM scratch AS archive
COPY --from=package /archives/ /

FROM scratch AS base
COPY --from=distribution /out/opt/ /opt/
WORKDIR /opt/Lavalink
USER 322:322
EXPOSE 2333
HEALTHCHECK --interval=30s --timeout=5s --start-period=5s --retries=3 CMD ["clinkstone","healthcheck"]
ENTRYPOINT ["clinkstone"]

# Same host and same bridge as the bench, without a JDK in the delivered image.
FROM ghcr.io/lavalink-devs/lavalink:4.3.0@sha256:8fa81eeb4d7599536a4dfc2a4f1faab1b963280f63ae8c96805bc48672a85a8d AS host
FROM eclipse-temurin:17-jdk-jammy@sha256:163b4478e9f04b27dfa6e0c598fe27727b7bf79b75acd2638cff9d264c258735 AS jre
WORKDIR /build
COPY --from=host /opt/Lavalink/Lavalink.jar .
RUN jar xf Lavalink.jar BOOT-INF/lib
COPY plugin-bridge/src src
COPY plugin-bridge/lavalink-plugins classes/lavalink-plugins
RUN javac --release 17 -encoding UTF-8 -proc:none -cp 'BOOT-INF/lib/*' -d classes src/*.java && \
    mkdir -p /out/opt/host && mv Lavalink.jar /out/opt/host/ && \
    jar --create --date=2000-01-01T00:00:00Z --file /out/opt/host/bridge.jar -C classes .
RUN jlink --add-modules java.se,jdk.unsupported,jdk.crypto.ec,jdk.management,jdk.zipfs,jdk.naming.dns,jdk.charsets \
        --strip-debug --no-header-files --no-man-pages --compress=2 --output /out/opt/jre && \
    /out/opt/jre/bin/java -Xshare:dump && \
    cd / && mkdir -p /out/tmp && chmod 1777 /out/tmp && \
    cp -L --parents lib/*-linux-gnu/libc.so.6 lib/*-linux-gnu/libm.so.6 lib/*-linux-gnu/libdl.so.2 \
        lib/*-linux-gnu/libpthread.so.0 lib/*-linux-gnu/librt.so.1 lib/*-linux-gnu/libgcc_s.so.1 \
        lib/*-linux-gnu/libstdc++.so.6 lib/*-linux-gnu/libz.so.1 \
        $(ldd /out/opt/jre/bin/java | awk '$1 ~ /^\/.*ld-linux/{print $1}') \
        usr/share/doc/libc6/copyright usr/share/doc/libgcc-s1/copyright \
        usr/share/doc/libstdc++6/copyright usr/share/doc/zlib1g/copyright /out/

FROM compile AS launcher
RUN --mount=type=cache,id=lvrs-registry,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,id=lvrs-target,target=/target,sharing=locked \
    . /toolchain && export CARGO_TARGET_DIR=/target && \
    export "CARGO_TARGET_$(echo "$TARGET" | tr 'a-z-' 'A-Z_')_LINKER=rust-lld" && \
    cargo auditable build --locked --release --jobs 2 --target "$TARGET" -p clinkstone \
        --no-default-features --features "java $LVRS_FEATURES" && \
    install -Dm755 "/target/$TARGET/release/clinkstone" /launcher

FROM base AS java
COPY --from=jre /out/ /
COPY --from=launcher /launcher /usr/local/bin/clinkstone

FROM base
COPY --from=distribution /out/usr/ /usr/
