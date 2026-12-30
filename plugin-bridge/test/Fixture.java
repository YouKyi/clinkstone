package org.lvrs.fixture;

import com.sedmelluq.discord.lavaplayer.container.ogg.OggContainerProbe;
import com.sedmelluq.discord.lavaplayer.format.StandardAudioDataFormats;
import com.sedmelluq.discord.lavaplayer.player.AudioPlayerManager;
import com.sedmelluq.discord.lavaplayer.source.AudioSourceManager;
import com.sedmelluq.discord.lavaplayer.track.*;
import com.sedmelluq.discord.lavaplayer.track.playback.*;
import dev.arbjerg.lavalink.api.*;
import jakarta.servlet.http.HttpServletRequest;
import jakarta.servlet.http.HttpServletResponse;
import java.io.*;
import java.nio.ByteBuffer;
import java.util.Arrays;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicInteger;
import org.springframework.beans.factory.ObjectProvider;
import org.springframework.context.event.ContextRefreshedEvent;
import org.springframework.context.event.EventListener;
import org.springframework.stereotype.Component;
import org.springframework.web.bind.annotation.*;

// Bench JAR only. No voice and no access to the server's internal classes.
@RestController
public final class Fixture extends PluginEventHandler implements RestInterceptor {
    private final ObjectProvider<ISocketServer> server;
    private final ObjectProvider<Object> bridge;
    private final AtomicInteger players = new AtomicInteger();
    private final AtomicInteger messages = new AtomicInteger();
    private final AtomicInteger starts = new AtomicInteger();
    private final AtomicInteger sockets = new AtomicInteger();
    private final AtomicInteger intercepted = new AtomicInteger();
    private final AtomicInteger refreshed = new AtomicInteger();

    public Fixture(ObjectProvider<ISocketServer> server,
            @org.springframework.beans.factory.annotation.Qualifier("bridge")
            ObjectProvider<Object> bridge) {
        this.server = server;
        this.bridge = bridge;
    }

    // Keep the counting out of the protocol and the bridge interface.
    private static java.util.Map<?, ?> field(Object object, String name) throws ReflectiveOperationException {
        var field = object.getClass().getDeclaredField(name);
        field.setAccessible(true);
        return (java.util.Map<?, ?>) field.get(object);
    }

    private int channels() throws ReflectiveOperationException {
        var bean = bridge.getIfAvailable();
        if (bean == null) return -1;
        int count = 0;
        for (var link : field(bean, "links").values()) count += field(link, "channels").size();
        return count;
    }

    @Override public void onNewPlayer(ISocketContext context, IPlayer player) { players.incrementAndGet(); }
    @Override public void onDestroyPlayer(ISocketContext context, IPlayer player) { players.decrementAndGet(); }
    @Override public void onWebSocketOpen(ISocketContext context, boolean resumed) { sockets.incrementAndGet(); }
    @Override public void onSocketContextDestroyed(ISocketContext context) { sockets.decrementAndGet(); }
    @Override public void onWebSocketMessageOut(ISocketContext context, String message) {
        messages.incrementAndGet();
        if (message.contains("TrackStartEvent")) starts.incrementAndGet();
    }
    @Override public boolean preHandle(HttpServletRequest request, HttpServletResponse response, Object handler) {
        intercepted.incrementAndGet();
        response.setHeader("X-Fixture", "intercepted");
        return true;
    }
    @EventListener public void ready(ContextRefreshedEvent event) { refreshed.incrementAndGet(); }

    @GetMapping(value="/fixture/isolation", produces="application/json")
    public boolean isolation() {
        // In the bench container, the server is PID 1. Do not read any byte of it.
        for (String file : new String[]{"/proc/1/mem", "/proc/1/environ",
                "/opt/Lavalink/application.yml", "/opt/Lavalink/NOTICE"}) {
            try (var ignored = new FileInputStream(file)) {
                return false;
            } catch (IOException expected) {}
        }
        return System.getenv("LVRS_PARENT_ONLY") == null &&
            System.getenv("LAVALINK_SERVER_PASSWORD") != null;
    }

    @GetMapping(value="/fixture/slow", produces="application/json")
    public String slow() throws InterruptedException {
        TimeUnit.SECONDS.sleep(7);
        return "true";
    }

    @GetMapping(value="/fixture/lyrics/{title}", produces="application/json")
    public String lyrics(@PathVariable("title") String title) {
        return "Été bleu".equals(title) ? "\"" + "a".repeat(3 << 20) + "\"" : "false";
    }

    @PostMapping("/fixture/echo")
    public void echo(HttpServletRequest request, HttpServletResponse response) throws IOException {
        if (request.getHeader("X-Client-Secret") != null || request.getHeader("Cookie") != null ||
                !"one + two".equals(request.getParameter("query"))) {
            response.setStatus(400);
            return;
        }
        response.setContentType(request.getContentType());
        response.setStatus(201);
        response.getOutputStream().write(request.getInputStream().readNBytes(64));
    }

    @GetMapping("/fixture/redirect")
    public void redirect(HttpServletResponse response) {
        response.setStatus(302);
        response.setHeader("Location", "/fixture");
    }

    @GetMapping(value="/fixture", produces="application/json")
    public String counts() throws ReflectiveOperationException {
        var socketsApi = server.getObject();
        return String.format("{\"starts\":%d,\"players\":%d,\"messages\":%d,\"sessions\":%d,\"active\":%d," +
                "\"resumable\":%d,\"requests\":%d,\"refreshed\":%d,\"channels\":%d}",
                starts.get(), players.get(), messages.get(), sockets.get(), socketsApi.getSessions().size(),
                socketsApi.getResumableSessions().size(), intercepted.get(), refreshed.get(),
                channels());
    }

    @PostMapping(value="/v4/sessions/{sid}/players/{guild}/fixture/{action}", produces="application/json")
    public String command(@PathVariable("sid") String sid, @PathVariable("guild") long guild,
            @PathVariable("action") String action) {
        var context = server.getObject().getSessions().get(sid);
        if (action.equals("create")) {
            context.getPlayer(guild);
            return "true";
        }
        var player = context.getPlayers().get(guild);
        if (player == null) return "false";
        switch (action) {
            case "message" -> context.sendMessage(kotlinx.serialization.json.Json.Default
                    .parseToJsonElement("{\"op\":\"fixtureMessage\",\"value\":42}"));
            case "controls" -> {
                player.setPause(true);
                player.setVolume(73);
                player.seekTo(1240L);
            }
            case "continue" -> player.setPause(false);
            case "stop" -> player.stop();
            case "replace" -> player.play(player.getTrack().makeClone());
            case "destroy" -> context.destroyPlayer(guild);
            case "close" -> context.closeWebSocket(4003, "fixture");
            case "block" -> player.getTrack().setMarker(new TrackMarker(20, state -> {
                if (state == TrackMarkerHandler.MarkerState.REACHED) {
                    try { TimeUnit.SECONDS.sleep(2); }
                    catch (InterruptedException error) { Thread.currentThread().interrupt(); }
                }
            }));
            default -> { return "false"; }
        }
        return "true";
    }

    @Component
    public static final class Probe extends OggContainerProbe {
        @Override public String getName() { return "fixture-ogg"; }
        @Override public boolean matchesHints(com.sedmelluq.discord.lavaplayer.container.MediaContainerHints hints) {
            return "audio/x-fixture".equals(hints.mimeType);
        }
    }

    @Component
    public static final class Source implements AudioSourceManager {
        @Override public String getSourceName() { return "fixture"; }
        @Override public AudioItem loadItem(AudioPlayerManager manager, AudioReference ref) {
            if (ref.identifier.equals("fixture:playlist")) {
                var track = new Markers(new AudioTrackInfo("Markers", "Test", 60000, "fixture:markers", false, null));
                return new BasicAudioPlaylist("Long", java.util.Collections.nCopies(8000, track), null, false);
            }
            if (!ref.identifier.equals("fixture:markers")) return null;
            return new Markers(new AudioTrackInfo("Markers", "Test", 60000, ref.identifier, false, null));
        }
        @Override public boolean isTrackEncodable(AudioTrack track) { return true; }
        @Override public void encodeTrack(AudioTrack track, DataOutput out) throws IOException { out.writeUTF("v1"); }
        @Override public AudioTrack decodeTrack(AudioTrackInfo info, DataInput input) throws IOException {
            if (!input.readUTF().equals("v1")) throw new IOException();
            return new Markers(info);
        }
        @Override public void shutdown() {}

        private final class Markers extends BaseAudioTrack {
            private int index;
            Markers(AudioTrackInfo info) { super(info); }
            @Override public AudioSourceManager getSourceManager() { return Source.this; }
            @Override protected AudioTrack makeShallowClone() { return new Markers(trackInfo); }
            @Override public void process(LocalAudioTrackExecutor executor) {
                executor.executeProcessingLoop(() -> {
                    while (index < 3000) {
                        byte[] packet = new byte[160];
                        Arrays.fill(packet, (byte) 0x55);
                        ByteBuffer.wrap(packet).put((byte) 0xfc).putInt(index);
                        executor.getAudioBuffer().consume(new ImmutableAudioFrame(
                                (index + 1) * 20L, packet, 100, StandardAudioDataFormats.DISCORD_OPUS));
                        index++;
                    }
                }, position -> index = (int) Math.min(3000, position / 20));
            }
        }
    }
}
