import com.sedmelluq.discord.lavaplayer.format.Pcm16AudioDataFormat;
import com.sedmelluq.discord.lavaplayer.player.*;
import com.sedmelluq.discord.lavaplayer.source.soundcloud.*;
import com.sedmelluq.discord.lavaplayer.tools.FriendlyException;
import com.sedmelluq.discord.lavaplayer.track.*;
import com.sedmelluq.discord.lavaplayer.track.playback.*;
import java.io.*;
import java.nio.file.*;

public final class Reference implements TrackStateListener {
    String error = "-";
    public void onTrackException(AudioTrack track, FriendlyException e) {
        var causes = new java.util.StringJoiner("\t").setEmptyValue("-");
        for (Throwable cause=e.getCause(); cause!=null; cause=cause.getCause()) causes.add(cause.toString());
        error = e.severity + "\t" + e.getMessage() + "\t" + causes;
    }
    public void onTrackStuck(AudioTrack track,long delay) { throw new AssertionError("playback stuck"); }

    void play(SoundCloudAudioSourceManager source, String name, String prefix, int ms, String path) throws Exception {
        String id = prefix.equals("old") ? "12345" : prefix + ":https://api-v2.soundcloud.com/media/" + path;
        var info = new AudioTrackInfo(name, "a", 3000, id, false, "https://soundcloud.com/a/legacy");
        var track = new SoundCloudAudioTrack(info, source);
        var config = new AudioConfiguration();
        config.setOutputFormat(new Pcm16AudioDataFormat(2, 48000, 960, false));
        var exec = new LocalAudioTrackExecutor(track,config,new AudioPlayerOptions(),false,12000) {
            @Override public void waitOnEnd() {}
        };
        if (ms > 0) exec.setPosition(ms);
        exec.execute(this);
        Thread.interrupted();
        try (var pcm = Files.newOutputStream(Path.of(name + ".pcm"))) {
            AudioFrame frame;
            while((frame = exec.provide()) != null && !frame.isTerminator()) pcm.write(frame.getData());
        }
    }

    // The JAR computes the delay from lastUpdate. Only that instant is changed.
    static void refresh(SoundCloudAudioSourceManager source, String name) throws Exception {
        Files.writeString(Path.of("active"), name);
        String id = "U:https://api-v2.soundcloud.com/media/" + name;
        var info = new AudioTrackInfo(name, "a", 3000, id, false, "https://soundcloud.com/a/test");
        try (var http = source.getHttpInterface()) {
            var track = new SoundCloudM3uAudioTrack(info, http, source.getFormatHandler().getM3uInfo(id));
            var create = track.getClass().getDeclaredMethod("createSegmentTracker");
            create.setAccessible(true);
            try (var tracker = (AutoCloseable) create.invoke(track)) {
                var last = tracker.getClass().getDeclaredField("lastUpdate");
                var next = tracker.getClass().getDeclaredMethod("getNextStream");
                var chain = tracker.getClass().getDeclaredMethod("createChainedStream");
                next.setAccessible(true);
                last.setAccessible(true);
                chain.setAccessible(true);
                for (int i = 0; i < 3; i++) {
                    if (i == 1) last.setLong(tracker, System.currentTimeMillis() - 601000);
                    try (var stream = (InputStream) next.invoke(tracker)) {
                        if (stream.readNBytes(65536).length == 0) throw new EOFException(name);
                    }
                }
                // The modified image reads the new init address again after a seek.
                try (var stream = (InputStream) chain.invoke(tracker)) { stream.read(); }
            }
        }
    }

    public static void main(String[] args) throws Exception {
        var source = SoundCloudAudioSourceManager.createDefault();
        try (var out = new PrintWriter("played.tsv")) {
            for (var line: Files.readAllLines(Path.of("/work/play.tsv"))) {
                String[] f = line.split("\t");
                Files.writeString(Path.of("active"), "play-" + f[0]);
                var reference = new Reference();
                reference.play(source, f[0], f[1], Integer.parseInt(f[2]), f[3]);
                out.println(f[0] + "\t" + reference.error);
            }
            for (var name: new String[]{"refresh","changed","shorter","renewfail"}) refresh(source, name);
        } finally {source.shutdown();}
        var three = SoundCloudAudioSourceManager.createDefault();
        try {
            Files.writeString(Path.of("active"), "three");
            three.loadTrack("https://soundcloud.com/a/test");
        } finally { three.shutdown(); }
        var retry = SoundCloudAudioSourceManager.createDefault();
        try {
            Files.writeString(Path.of("active"), "no-client");
            for (int i=0; i<2; i++) retry.loadTrack("https://soundcloud.com/a/test");
        } finally { retry.shutdown(); }
    }
}
