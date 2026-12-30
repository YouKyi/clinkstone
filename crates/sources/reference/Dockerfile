FROM ghcr.io/lavalink-devs/lavalink:4.3.0@sha256:8fa81eeb4d7599536a4dfc2a4f1faab1b963280f63ae8c96805bc48672a85a8d AS reference
FROM debian:trixie-slim
RUN apt-get update && apt-get install -y --no-install-recommends openjdk-21-jdk-headless ffmpeg python3 openssl && rm -rf /var/lib/apt/lists/*
COPY --from=reference /opt/java/openjdk /jre
COPY --from=reference /opt/Lavalink/Lavalink.jar /ref/Lavalink.jar
WORKDIR /ref
RUN jar xf Lavalink.jar BOOT-INF/lib BOOT-INF/classes && test -f BOOT-INF/lib/lavaplayer-2.2.7.jar
ENV CLASSPATH=/work:/ref/BOOT-INF/classes:/ref/BOOT-INF/lib/*
WORKDIR /work
