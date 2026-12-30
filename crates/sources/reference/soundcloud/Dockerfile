COPY --from=lvrs-ref-bot:4.3.0 /opt/java/openjdk /bot-jre
COPY --from=lvrs-ref-bot:4.3.0 /opt/Lavalink/Lavalink.jar /bot/Lavalink.jar
RUN cd /bot && jar xf Lavalink.jar BOOT-INF/lib BOOT-INF/classes
