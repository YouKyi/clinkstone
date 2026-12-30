import com.sedmelluq.discord.lavaplayer.container.*;
import com.sedmelluq.discord.lavaplayer.filter.UniversalPcmAudioFilter;
import com.sedmelluq.discord.lavaplayer.format.*;
import com.sedmelluq.discord.lavaplayer.player.*;
import com.sedmelluq.discord.lavaplayer.source.local.LocalSeekableInputStream;
import com.sedmelluq.discord.lavaplayer.tools.FriendlyException;
import com.sedmelluq.discord.lavaplayer.track.*;
import com.sedmelluq.discord.lavaplayer.track.playback.*;
import com.sun.net.httpserver.HttpServer;
import java.io.*;
import java.net.*;
import java.nio.ShortBuffer;
import java.nio.file.*;
import java.util.List;

// The output has the rate and channel count of the generated signal. The filter receives
// the samples before the split into frames. Opus goes through the real buffer without a filter.
public final class Reference implements UniversalPcmAudioFilter, TrackStateListener {
    final DataOutputStream out;
    long provided = -1;
    String error = "-";
    LocalAudioTrackExecutor running;
    int beforeSeek;
    int target;

    Reference(DataOutputStream out) { this.out = out; }

    void sample(float value) {
        if (running != null) {
            if (--beforeSeek == 0) running.setPosition(target);
            return;
        }
        try { out.writeFloat(value); }
        catch (IOException e) { throw new UncheckedIOException(e); }
    }

    public void process(ShortBuffer b) {
        while (b.hasRemaining()) sample(b.get() / 32768f);
    }
    public void process(short[] b, int offset, int count) {
        process(ShortBuffer.wrap(b, offset, count));
    }
    public void process(short[][] b, int offset, int count) {
        for (int i = offset; i < offset + count; i++)
            for (short[] ch : b) sample(ch[i] / 32768f);
    }
    public void process(float[][] b, int offset, int count) throws InterruptedException {
        for (int i = offset; i < offset + count; i++)
            for (float[] ch : b) sample(ch[i]);
        // This filter replaces the blocking buffer that normally responds to the interrupt.
        if (Thread.interrupted()) throw new InterruptedException();
    }
    public void seekPerformed(long requested, long actual) {
        if (running != null && requested == target) running = null;
        provided = actual;
    }
    public void flush() {}
    public void close() {}
    public void onTrackStuck(AudioTrack t, long delay) { throw new AssertionError("stuck"); }
    public void onTrackException(AudioTrack t, FriendlyException e) {
        Throwable root = e;
        while (root.getCause() != null) root = root.getCause();
        error = e.severity.name() + "\t" + e.getMessage() + "\t" + root;
    }

    static String probe(MediaContainerDescriptor d) {
        return d == null ? "-" : d.probe.getName() + (d.parameters == null ? "" : "|" + d.parameters);
    }
    static String field(String s) { return s == null ? "-" : s; }

    String run(String name, int rate, int channels, int seek, String mode) throws Exception {
        File file = new File("input", name);
        File original = mode.startsWith("replace=") ? new File("input", mode.substring(8)) : file;
        String id = mode.equals("radio") ? "http://127.0.0.1:18431/radio.m3u" : name;
        var ref = new AudioReference(id, null);
        var hints = MediaContainerHints.from(null, name.substring(name.lastIndexOf('.') + 1));
        try (var stream = new LocalSeekableInputStream(original);
             var content = new LocalSeekableInputStream(file)) {
            var r = new MediaContainerDetection(MediaContainerRegistry.DEFAULT_REGISTRY, ref, stream, hints).detectContainer();
            if (!r.isContainerDetected()) return "COMMON\tUnknown file format.";
            if (!r.isSupportedFile()) return "COMMON\t" + r.getUnsupportedReason();
            if (r.isReference()) {
                var a = r.getReference();
                return String.join("\t", "ref", a.identifier, field(a.title), probe(a.containerDescriptor));
            }
            var d = r.getContainerDescriptor();
            var t = r.getTrackInfo();
            String info = String.join("\t", "track", probe(d), t.title, t.author, Long.toString(t.length),
                Boolean.toString(t.isStream), field(t.isrc), t.identifier, t.uri, field(t.artworkUrl));
            if (mode.equals("probe")) return info;
            var track = (InternalAudioTrack)d.createTrack(t, content);
            var config = new AudioConfiguration();
            var options = new AudioPlayerOptions();
            if (mode.equals("opus")) {
                config.setOutputFormat(new OpusAudioDataFormat(channels, rate, rate / 50));
            } else {
                config.setOutputFormat(new Pcm16AudioDataFormat(channels, rate, rate / 50, false));
                options.filterFactory.set((trackInfo, format, sink) -> List.of(this));
            }
            // The signals last less than 10 s. The buffer is drained as soon as decoding ends.
            var exec = new LocalAudioTrackExecutor(track, config, options, false, 15000) {
                @Override public void waitOnEnd() {}
            };
            if (seek > 0 && mode.equals("late")) {
                running = exec;
                beforeSeek = rate * channels * 7 / 2;
                target = seek;
            } else if (seek > 0) exec.setPosition(seek);
            exec.execute(this);
            Thread.interrupted();
            if (running != null && error.equals("-")) throw new AssertionError("seek not executed");
            AudioFrame frame;
            while ((frame = exec.provide()) != null && !frame.isTerminator()) {
                if (provided < 0 && seek > 0) provided = frame.getTimecode() - 20;
                out.writeInt(frame.getDataLength());
                out.write(frame.getData());
            }
            return info + "\n" + provided + "\t" + error;
        }
    }

    public static void main(String[] args) throws Exception {
        // The container runs without an external network. Only the PL-004 canary uses HTTP.
        var http = HttpServer.create(new InetSocketAddress("127.0.0.1", 18431), 2);
        for (String file : List.of("radio.m3u", "cbr.mp3")) {
            byte[] data = Files.readAllBytes(Path.of("input", file));
            http.createContext("/" + file, x -> {
                x.sendResponseHeaders(200, data.length);
                try (var body = x.getResponseBody()) { body.write(data); }
            });
        }
        http.start();
        try {
            for (String line : Files.readAllLines(Path.of("cases"))) {
                String[] c = line.split(" ");
                String path = "java/" + c[0] + "." + c[3];
                try (var out = new DataOutputStream(new BufferedOutputStream(new FileOutputStream(path + ".raw")))) {
                    String result = new Reference(out).run(c[0], Integer.parseInt(c[1]), Integer.parseInt(c[2]),
                        Integer.parseInt(c[3]), c[4]);
                    Files.writeString(Path.of(path + ".txt"), result + "\n");
                    System.out.println(c[0] + " " + c[3] + " " + result.replace('\n',' ') + " bytes=" + out.size());
                }
            }
        } finally { http.stop(0); }
    }
}
