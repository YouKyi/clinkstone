package org.lvrs.bridge;

import com.sedmelluq.discord.lavaplayer.format.StandardAudioDataFormats;
import com.sedmelluq.discord.lavaplayer.track.playback.MutableAudioFrame;
import dev.arbjerg.lavalink.api.IPlayer;
import dev.arbjerg.lavalink.api.ISocketServer;
import java.io.IOException;
import java.nio.ByteBuffer;
import java.nio.charset.StandardCharsets;
import java.security.MessageDigest;
import java.util.Map;
import java.util.concurrent.*;
import org.springframework.beans.factory.DisposableBean;
import org.springframework.beans.factory.ObjectProvider;
import org.springframework.core.env.Environment;
import org.springframework.http.HttpStatus;
import org.springframework.http.server.ServerHttpRequest;
import org.springframework.http.server.ServerHttpResponse;
import org.springframework.stereotype.Component;
import org.springframework.web.socket.*;
import org.springframework.web.socket.config.annotation.WebSocketConfigurer;
import org.springframework.web.socket.config.annotation.WebSocketHandlerRegistry;
import org.springframework.web.socket.handler.AbstractWebSocketHandler;
import org.springframework.web.socket.handler.ConcurrentWebSocketSessionDecorator;
import org.springframework.web.socket.server.HandshakeInterceptor;

@Component
public final class Bridge extends AbstractWebSocketHandler
        implements WebSocketConfigurer, HandshakeInterceptor, DisposableBean {
    private static final int LIMIT = 4096;
    private static final int FRAME = 0x81, EMPTY = 0x82, GONE = 0x83;
    private final ObjectProvider<ISocketServer> server;
    private final byte[] password;
    private final Map<String, Link> links = new ConcurrentHashMap<>();
    private final ScheduledExecutorService deadlines = Executors.newSingleThreadScheduledExecutor();
    // provide() can call a blocking listener. No channel waits behind another.
    private final ThreadPoolExecutor workers = new ThreadPoolExecutor(0, LIMIT, 30,
            TimeUnit.SECONDS, new SynchronousQueue<>(), task -> {
                Thread thread = new Thread(task, "bridge-pull");
                thread.setDaemon(true);
                return thread;
            });

    public Bridge(ObjectProvider<ISocketServer> server, Environment environment) {
        this.server = server;
        this.password = environment.getRequiredProperty("lavalink.server.password")
                .getBytes(StandardCharsets.UTF_8);
        // The decorator only checks the timeout at the next concurrent send.
        deadlines.scheduleWithFixedDelay(() -> {
            for (Link link : links.values()) {
                if (link.socket.getTimeSinceSendStarted() >= 10_000 ||
                        link.socket.getBufferSize() >= 1 << 20) link.abort();
            }
        }, 1, 1, TimeUnit.SECONDS);
    }

    @Override public void destroy() {
        deadlines.shutdownNow();
        workers.shutdownNow();
    }

    @Override public void registerWebSocketHandlers(WebSocketHandlerRegistry registry) {
        registry.addHandler(this, "/bridge/v1/frames").addInterceptors(this);
    }

    @Override public boolean beforeHandshake(ServerHttpRequest request, ServerHttpResponse response,
            WebSocketHandler handler, Map<String, Object> attributes) {
        String header = request.getHeaders().getFirst("Authorization");
        if (header != null && password.length != 0 &&
                MessageDigest.isEqual(password, header.getBytes(StandardCharsets.UTF_8))) return true;
        response.setStatusCode(HttpStatus.UNAUTHORIZED);
        return false;
    }

    @Override public void afterHandshake(ServerHttpRequest request, ServerHttpResponse response,
            WebSocketHandler handler, Exception error) {}

    private static final class Channel {
        final IPlayer player;
        boolean busy;
        final MutableAudioFrame frame = new MutableAudioFrame(ByteBuffer.allocate(
                StandardAudioDataFormats.DISCORD_OPUS.maximumChunkSize()));

        Channel(IPlayer player) {
            this.player = player;
        }
    }

    private final class Link {
        final ConcurrentHashMap<Integer, Channel> channels = new ConcurrentHashMap<>();
        final ConcurrentWebSocketSessionDecorator socket;

        Link(WebSocketSession socket) {
            this.socket = new ConcurrentWebSocketSessionDecorator(socket, 10_000, 1 << 20);
        }

        void abort() {
            channels.clear();
            try { socket.getDelegate().close(CloseStatus.POLICY_VIOLATION); }
            catch (IOException | RuntimeException ignored) {}
        }

        void send(int type, int id, MutableAudioFrame frame) throws IOException {
            int length = frame == null ? 0 : frame.getDataLength();
            byte[] data = new byte[5 + length];
            ByteBuffer.wrap(data).put((byte) type).putInt(id);
            if (frame != null) frame.getData(data, 5);
            socket.sendMessage(new BinaryMessage(data));
        }

        void pull(int id, Channel channel, int count) {
            try {
                IPlayer player = channel.player;
                var context = player.getSocketContext();
                if (server.getObject().getSessions().get(context.getSessionId()) != context ||
                        context.getPlayers().get(player.getGuildId()) != player) {
                    if (channels.remove(id, channel)) send(GONE, id, null);
                    return;
                }
                for (int i = 0; i < count && channels.get(id) == channel; i++) {
                    boolean ready;
                    try {
                        ready = player.getAudioPlayer().provide(channel.frame);
                    } catch (RuntimeException error) {
                        ready = false;
                    }
                    // The other end can ask again as soon as the last byte is sent.
                    boolean last = !ready || i + 1 == count;
                    synchronized (channel) {
                        send(ready ? FRAME : EMPTY, id, ready ? channel.frame : null);
                        if (last) channel.busy = false;
                    }
                    if (last) return;
                }
            } catch (IOException | RuntimeException error) {
                abort();
            }
        }
    }

    @Override public void afterConnectionEstablished(WebSocketSession socket) throws IOException {
        if (links.size() >= 16) {
            socket.close(CloseStatus.POLICY_VIOLATION);
            return;
        }
        socket.setBinaryMessageSizeLimit(256);
        socket.setTextMessageSizeLimit(256);
        links.put(socket.getId(), new Link(socket));
    }

    @Override public void afterConnectionClosed(WebSocketSession socket, CloseStatus status) {
        Link link = links.remove(socket.getId());
        if (link != null) link.channels.clear();
    }

    @Override protected void handleTextMessage(WebSocketSession socket, TextMessage message)
            throws IOException {
        socket.close(CloseStatus.PROTOCOL_ERROR);
    }

    @Override protected void handleBinaryMessage(WebSocketSession socket, BinaryMessage message)
            throws IOException {
        Link link = links.get(socket.getId());
        if (link == null) return;
        ByteBuffer data = message.getPayload();
        if (data.remaining() > 256) {
            socket.close(CloseStatus.TOO_BIG_TO_PROCESS);
            return;
        }
        if (data.remaining() >= 5) {
            int type = data.get();
            int id = data.getInt();
            Channel channel = link.channels.get(id);
            if (type == 1 && data.remaining() > 8 && channel == null) {
                long guild = data.getLong();
                String sid = StandardCharsets.US_ASCII.decode(data).toString();
                if (sid.indexOf('\ufffd') >= 0) {
                    socket.close(CloseStatus.PROTOCOL_ERROR);
                    return;
                }
                var session = server.getObject().getSessions().get(sid);
                IPlayer player = session == null ? null : session.getPlayers().get(guild);
                if (player == null) link.send(GONE, id, null);
                else if (link.channels.size() >= LIMIT) socket.close(CloseStatus.POLICY_VIOLATION);
                else link.channels.put(id, new Channel(player));
                return;
            }
            if (type == 2 && data.remaining() == 1) {
                int count = Byte.toUnsignedInt(data.get());
                if (count != 0) {
                    if (channel == null) link.send(GONE, id, null);
                    else synchronized (channel) {
                        if (channel.busy) socket.close(CloseStatus.PROTOCOL_ERROR);
                        else try {
                            channel.busy = true;
                            workers.execute(() -> link.pull(id, channel, count));
                        } catch (RejectedExecutionException error) {
                            socket.close(CloseStatus.POLICY_VIOLATION);
                        }
                    }
                    return;
                }
            }
            if (type == 3 && !data.hasRemaining()) {
                link.channels.remove(id);
                return;
            }
        }
        socket.close(CloseStatus.PROTOCOL_ERROR);
    }
}
