FROM ghcr.io/lavalink-devs/lavalink:4.3.0@sha256:8fa81eeb4d7599536a4dfc2a4f1faab1b963280f63ae8c96805bc48672a85a8d AS reference
FROM debian:trixie-slim
# fdkaac is only used to make the HE test signals.
RUN sed -i 's/^Components: main$/Components: main contrib non-free/' /etc/apt/sources.list.d/debian.sources \
 && apt-get update && apt-get install -y --no-install-recommends \
    openjdk-21-jdk-headless ffmpeg python3-numpy fdkaac flac lame \
 && rm -rf /var/lib/apt/lists/*
WORKDIR /ref
COPY --from=reference /opt/Lavalink/Lavalink.jar .
RUN jar xf Lavalink.jar BOOT-INF/lib && test -f BOOT-INF/lib/lavaplayer-2.2.7.jar && rm Lavalink.jar
