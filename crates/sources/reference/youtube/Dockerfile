FROM lvrs-ref-bot:4.3.0 AS bot
FROM debian:trixie-slim
RUN apt-get update && apt-get install -y --no-install-recommends ffmpeg python3 openssl time openjdk-21-jdk-headless && rm -rf /var/lib/apt/lists/*
COPY --from=bot /opt/java/openjdk /jre
COPY --from=bot /opt/Lavalink /ref
WORKDIR /ref
RUN jar xf Lavalink.jar BOOT-INF/lib && test -f BOOT-INF/lib/lavaplayer-2.2.7.jar
# The temporary directory of the public bench is mounted without execution.
RUN arch=$(uname -m | tr '_' '-') && jar xf BOOT-INF/lib/lavaplayer-natives-2.2.7.jar "natives/linux-$arch/libconnector.so" \
    && mv "natives/linux-$arch/libconnector.so" /ref/libconnector.so
ENV CLASSPATH=/work:/ref/BOOT-INF/lib/*:/ref/plugins/*
WORKDIR /work
