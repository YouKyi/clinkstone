FROM ghcr.io/lavalink-devs/lavalink:4.3.0@sha256:8fa81eeb4d7599536a4dfc2a4f1faab1b963280f63ae8c96805bc48672a85a8d AS reference
FROM eclipse-temurin:17-jdk@sha256:1d0ac6d98a063ae0e3971141faa815077dbf7a76aff7759fd1123d7256307ca9
WORKDIR /ref
COPY --from=reference /opt/Lavalink/Lavalink.jar .
RUN jar xf Lavalink.jar BOOT-INF/lib BOOT-INF/classes
ENV CLASSPATH=.:BOOT-INF/classes:BOOT-INF/lib/*
COPY Reference.java .
RUN javac -proc:none Reference.java
COPY scenarios /cases
