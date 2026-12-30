import com.sedmelluq.discord.lavaplayer.format.Pcm16AudioDataFormat;
import com.sedmelluq.discord.lavaplayer.player.*;
import com.sedmelluq.discord.lavaplayer.source.AudioSourceManager;
import com.sedmelluq.discord.lavaplayer.source.bandcamp.*;
import com.sedmelluq.discord.lavaplayer.source.twitch.*;
import com.sedmelluq.discord.lavaplayer.source.vimeo.*;
import com.sedmelluq.discord.lavaplayer.source.nico.*;
import com.sedmelluq.discord.lavaplayer.tools.FriendlyException;
import com.sedmelluq.discord.lavaplayer.track.*;
import com.sedmelluq.discord.lavaplayer.track.playback.*;
import java.io.*;
import java.net.URI;
import java.nio.file.*;
import java.util.*;

public final class Reference implements TrackStateListener {
    String error = "-";
    public void onTrackException(AudioTrack track, FriendlyException e) {
        var causes = new StringJoiner("\t").setEmptyValue("-");
        for (Throwable cause=e.getCause(); cause!=null; cause=cause.getCause()) causes.add(cause.toString());
        error=e.severity+"\t"+e.getMessage()+"\t"+causes;
    }
    public void onTrackStuck(AudioTrack track,long delay) { throw new AssertionError("playback stuck"); }

    void play(AudioSourceManager source, String name, String id, int ms) throws Exception {
        String uri=source.getSourceName().equals("niconico") ? "https://www.nicovideo.jp/watch/"+id : id;
        var info = new AudioTrackInfo(name,"a",3000,id,source.getSourceName().equals("twitch"),uri);
        var track = (InternalAudioTrack)source.decodeTrack(info,null);
        var config = new AudioConfiguration();
        config.setOutputFormat(new Pcm16AudioDataFormat(2,48000,960,false));
        var exec = new LocalAudioTrackExecutor(track,config,new AudioPlayerOptions(),false,12000) {
            @Override public void waitOnEnd() {}
        };
        if (ms>0) exec.setPosition(ms);
        exec.execute(this);
        Thread.interrupted();
        try (var pcm = Files.newOutputStream(Path.of(name + ".pcm"))) {
            AudioFrame frame;
            while((frame = exec.provide()) != null && !frame.isTerminator()) pcm.write(frame.getData());
        }
    }

    static void heartbeat(NicoAudioSourceManager source) throws Exception {
        Files.writeString(Path.of("active"), "heartbeat");
        String url="https://api.dmc.nico/api/sessions/local?_format=json&_method=PUT";
        try (var http=source.getHttpInterface();
             var stream=new HeartbeatingHttpStream(http,URI.create("https://audio.test/long.mp4"),null,
                                                   url,250,"{\"counter\":0}")) {
            if (stream.read()<0) throw new EOFException();
            Thread.sleep(800);
            stream.seek(750000);
            if (stream.read()<0) throw new EOFException();
            Thread.sleep(800);
        }
    }

    public static void main(String[] args) throws Exception {
        Files.writeString(Path.of("active"),"play-keys");
        var nico = new NicoAudioSourceManager();
        var sources = new HashMap<String,AudioSourceManager>();
        for (var m : List.of(new BandcampAudioSourceManager(),new TwitchStreamAudioSourceManager(),
                             new VimeoAudioSourceManager(),nico)) sources.put(m.getSourceName(),m);
        try (var out = new PrintWriter("played.tsv")) {
            for (var line: Files.readAllLines(Path.of("/work/play.tsv"))) {
                String[] f = line.split("\t");
                Files.writeString(Path.of("active"), "play-" + f[0]);
                var reference = new Reference();
                reference.play(sources.get(f[1]), f[0], f[2], Integer.parseInt(f[3]));
                out.println(f[0] + "\t" + reference.error);
            }
            heartbeat(nico);
        } finally {sources.values().forEach(AudioSourceManager::shutdown);}
        // Nico's static scheduler never stops.
        System.exit(0);
    }
}
