FROM ghcr.io/lavalink-devs/lavalink:4.3.0@sha256:8fa81eeb4d7599536a4dfc2a4f1faab1b963280f63ae8c96805bc48672a85a8d AS host
FROM eclipse-temurin:17-jdk-jammy@sha256:163b4478e9f04b27dfa6e0c598fe27727b7bf79b75acd2638cff9d264c258735 AS build
WORKDIR /build
COPY --from=host /opt/Lavalink/Lavalink.jar .
RUN jar xf Lavalink.jar BOOT-INF/lib
COPY src src
COPY lavalink-plugins classes/lavalink-plugins
RUN javac --release 17 -encoding UTF-8 -proc:none -cp 'BOOT-INF/lib/*' -d classes src/*.java && \
    jar --create --date=2000-01-01T00:00:00Z --file bridge.jar -C classes .

FROM build AS fixture
COPY test test
RUN mkdir -p test-classes/lavalink-plugins && \
    printf 'name=fixture\npath=org.lvrs.fixture\nversion=1\n' > test-classes/lavalink-plugins/fixture.properties && \
    javac --release 17 -encoding UTF-8 -proc:none -cp 'BOOT-INF/lib/*' -d test-classes test/*.java && \
    jar --create --date=2000-01-01T00:00:00Z --file fixture.jar -C test-classes .

FROM scratch AS bench
COPY --from=fixture /build/fixture.jar /fixture.jar
COPY --from=build /build/bridge.jar /clinkstone-bridge.jar

FROM scratch
COPY --from=build /build/bridge.jar /clinkstone-bridge.jar
