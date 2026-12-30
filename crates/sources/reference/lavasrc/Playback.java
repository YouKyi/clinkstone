import com.github.topi314.lavasrc.applemusic.AppleMusicSourceManager;
import com.github.topi314.lavasrc.deezer.DeezerAudioSourceManager;
import com.github.topi314.lavasrc.flowerytts.FloweryTTSSourceManager;
import com.github.topi314.lavasrc.qobuz.QobuzAudioSourceManager;
import com.github.topi314.lavasrc.spotify.SpotifySourceManager;
import com.github.topi314.lavasrc.tidal.TidalSourceManager;
import com.github.topi314.lavasrc.vkmusic.VkMusicSourceManager;
import com.github.topi314.lavasrc.ytdlp.YtdlpAudioSourceManager;
import com.sedmelluq.discord.lavaplayer.format.Pcm16AudioDataFormat;
import com.sedmelluq.discord.lavaplayer.player.*;
import com.sedmelluq.discord.lavaplayer.tools.FriendlyException;
import com.sedmelluq.discord.lavaplayer.tools.io.MessageInput;
import com.sedmelluq.discord.lavaplayer.track.*;
import com.sedmelluq.discord.lavaplayer.track.playback.*;
import java.util.Base64;
import java.nio.file.*;
import java.io.ByteArrayInputStream;

// The Lavaplayer executor plays the REST tracks on the bench signals, without Discord voice.
public final class Playback implements TrackStateListener {
    FriendlyException error;
    public void onTrackException(AudioTrack track, FriendlyException e) { error=e; }
    public void onTrackStuck(AudioTrack track,long delay) { throw new AssertionError("playback stuck"); }

    void play(DefaultAudioPlayerManager manager,String name,String encoded) throws Exception {
        Files.writeString(Path.of("active"),"play-"+name);
        var input=new MessageInput(new ByteArrayInputStream(Base64.getDecoder().decode(encoded)));
        var track=(InternalAudioTrack)manager.decodeTrack(input).decodedTrack;
        var config=new AudioConfiguration();
        config.setOutputFormat(new Pcm16AudioDataFormat(2,48000,960,false));
        var executor=new LocalAudioTrackExecutor(track,config,new AudioPlayerOptions(),false,10000){
            @Override public void waitOnEnd(){}
        };
        executor.execute(this);
        Thread.interrupted();
        if (error!=null) throw new AssertionError(name,error);
        var frame=executor.provide();
        if (frame==null || frame.isTerminator()) throw new AssertionError(name);
    }

    public static void main(String[] args) throws Exception {
        var m=new DefaultAudioPlayerManager();
        try {
            m.registerSourceManager(new FloweryTTSSourceManager("Alice"));
            m.registerSourceManager(new YtdlpAudioSourceManager("/src/fixture-dlp",3,null,null));
            m.registerSourceManager(new VkMusicSourceManager("fixture2"));
            m.registerSourceManager(new QobuzAudioSourceManager("fixture","fixture","fixture"));
            m.registerSourceManager(new SpotifySourceManager((String[]) null,"fixture","fixture","US",m));
            m.registerSourceManager(new AppleMusicSourceManager(null,Files.readString(Path.of("fixture-apple")),"US",x->m));
            m.registerSourceManager(new TidalSourceManager((String[]) null,"US",x->m,"fixture"));
            m.registerSourceManager(new DeezerAudioSourceManager("unused","fixture"));
            for (var row : Files.readAllLines(Path.of("play.tsv"))) {
                var parts=row.split("\t");
                new Playback().play(m,parts[0],parts[1]);
            }
        } finally {
            m.shutdown();
        }
    }
}
