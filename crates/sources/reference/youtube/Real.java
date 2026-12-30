import com.sedmelluq.discord.lavaplayer.player.*;
import com.sedmelluq.discord.lavaplayer.tools.FriendlyException;
import com.sedmelluq.discord.lavaplayer.track.*;
import com.sedmelluq.discord.lavaplayer.track.playback.*;
import dev.lavalink.youtube.YoutubeAudioSourceManager;
import dev.lavalink.youtube.clients.*;
import dev.lavalink.youtube.clients.skeleton.Client;
import java.nio.file.*;
import java.util.concurrent.TimeUnit;
import java.util.regex.Pattern;
import org.apache.http.HttpResponseInterceptor;
import org.apache.http.client.config.RequestConfig;
import org.apache.http.protocol.HttpCoreContext;

// The input format is observed on the HTTP response. The player output is always Opus.
public final class Real implements TrackStateListener {
    static final Pattern TAG = Pattern.compile("[?&]itag=(\\d{1,5})(?:&|$)");
    volatile int itag, status, denied;
    public void onTrackException(AudioTrack track, FriendlyException error) {}
    public void onTrackStuck(AudioTrack track, long ms) {}

    static Client client(String name) {
        return switch (name) {
            case "ANDROID_VR" -> new AndroidVr();
            case "IOS" -> new Ios();
            case "ANDROID" -> new Android();
            case "ANDROID_MUSIC" -> new AndroidMusic();
            case "TVHTML5_SIMPLY" -> new TvHtml5Simply();
            case "MWEB" -> new MWeb();
            case "WEBEMBEDDED" -> new WebEmbedded();
            case "WEB" -> new Web();
            case "TV" -> new Tv();
            case "MUSIC" -> new Music();
            default -> throw new IllegalArgumentException();
        };
    }

    void observe(YoutubeAudioSourceManager source) {
        var http = source.getHttpInterfaceManager();
        http.configureRequests(c -> RequestConfig.copy(c).setConnectTimeout(3000).setSocketTimeout(3000).build());
        http.configureBuilder(builder -> builder.addInterceptorLast((HttpResponseInterceptor) (res,ctx) -> {
            var c = HttpCoreContext.adapt(ctx);
            var host = c.getTargetHost();
            if (host == null || !host.getHostName().endsWith(".googlevideo.com")) return;
            var match = TAG.matcher(c.getRequest().getRequestLine().getUri());
            itag = match.find() ? Integer.parseInt(match.group(1)) : 0;
            status = res.getStatusLine().getStatusCode();
            if (status == 403) denied++;
        }));
    }

    String play(DefaultAudioPlayerManager manager, String id) throws Exception {
        itag = status = denied = 0;
        int n = 0;
        long first = 0;
        try {
            var item = manager.loadItemSync(new AudioReference(id,null));
            if (item instanceof InternalAudioTrack track) {
                var exec = new LocalAudioTrackExecutor(track,new AudioConfiguration(),new AudioPlayerOptions(),false,5000);
                var worker = new Thread(() -> exec.execute(this));
                long begin = System.nanoTime();
                worker.start();
                try {
                    while (n < 500) {
                        var frame = exec.provide(8,TimeUnit.SECONDS);
                        if (frame == null || frame.isTerminator()) break;
                        if (++n == 1) first = (System.nanoTime()-begin)/1000;
                    }
                } finally {
                    exec.stop();
                    worker.join(3000);
                    if (worker.isAlive()) throw new IllegalStateException();
                }
            }
        } catch (FriendlyException ignored) {
            // Site messages can contain a signed address.
        }
        return itag+" "+status+" "+n+" "+first+" "+denied;
    }

    static void report(int i, String s) throws Exception {
        var tmp = Path.of("/output/java.tmp");
        Files.writeString(tmp,s);
        Files.move(tmp,Path.of("/output/java."+i));
    }

    public static void main(String[] args) throws Exception {
        // A reference whose native library does not load would give a false success.
        var aac = new com.sedmelluq.discord.lavaplayer.natives.aac.AacDecoder();
        aac.configure(2,44100,2);
        aac.close();
        new com.sedmelluq.discord.lavaplayer.natives.opus.OpusEncoder(48000,2,10).close();
        int step = 0;
        while (!Files.exists(Path.of("rust.0"))) Thread.sleep(5);
        report(0,"ready");
        for (String line : Files.readAllLines(Path.of("cases"))) {
            var cols = line.split(" ");
            Client[] clients = java.util.Arrays.stream(cols[0].split(",")).map(Real::client).toArray(Client[]::new);
            var manager = new DefaultAudioPlayerManager();
            var source = new YoutubeAudioSourceManager(clients);
            var probe = new Real();
            probe.observe(source);
            manager.registerSourceManager(source);
            try {
                for (int i=1;i<cols.length;i++) {
                    var barrier = Path.of("go."+(++step));
                    while (!Files.exists(barrier)) Thread.sleep(5);
                    report(step,probe.play(manager,cols[i]));
                }
            } finally {
                manager.shutdown();
            }
        }
        System.exit(0);
    }
}
