import com.sedmelluq.discord.lavaplayer.player.*;
import com.sedmelluq.discord.lavaplayer.tools.FriendlyException;
import com.sedmelluq.discord.lavaplayer.track.*;
import com.sedmelluq.discord.lavaplayer.track.playback.*;
import dev.lavalink.youtube.YoutubeAudioSourceManager;
import dev.lavalink.youtube.clients.AndroidVr;
import dev.lavalink.youtube.clients.Ios;
import java.io.*;
import java.nio.file.*;
import java.util.concurrent.TimeUnit;

// The plugin processes the track directly, without a Discord gateway.
public final class Timing implements TrackStateListener {
    volatile String error;
    public void onTrackException(AudioTrack track,FriendlyException e) {error=e.getMessage();}
    public void onTrackStuck(AudioTrack track,long delay) {error="timeout";}
    void play(DefaultAudioPlayerManager manager,String prefix,int iteration,PrintWriter log) throws Exception {
        Files.writeString(Path.of("active"),"java/"+prefix+(iteration<0 ? "" : iteration));
        var track=(InternalAudioTrack)manager.loadItemSync(new AudioReference("0123456789A",null));
        var exec=new LocalAudioTrackExecutor(track,new AudioConfiguration(),new AudioPlayerOptions(),false,10000);
        if(prefix.equals("seek"))exec.setPosition(4000);
        var first=0L;
        var count=0;
        var bytes=new ByteArrayOutputStream();
        var out=new DataOutputStream(bytes);
        var wall=java.time.Instant.now();
        long start=System.nanoTime();
        var thread=new Thread(()->exec.execute(this));
        thread.start();
        while(count<600){
            var frame=exec.provide(10,TimeUnit.SECONDS);
            if(frame==null || frame.isTerminator())break;
            if(count==0)first=System.nanoTime()-start;
            out.writeInt(frame.getDataLength());
            out.write(frame.getData(),0,frame.getDataLength());
            count++;
        }
        thread.join(10000);
        if(thread.isAlive())throw new AssertionError("end timeout");
        if(iteration<0) {
            log.println(prefix+" "+count+" "+(error==null?"ok":error.split("\\n")[0]));
            return;
        }
        if(error!=null || count==0)throw new AssertionError(error);
        var reference=Path.of("java.opus");
        if(iteration==0 && prefix.equals("timing"))Files.write(reference,bytes.toByteArray());
        else if(!java.util.Arrays.equals(Files.readAllBytes(reference),bytes.toByteArray()))throw new AssertionError("packets");
        log.println(first+"\t"+count+"\t"+(wall.getEpochSecond()*1_000_000_000L+wall.getNano()));
    }
    static DefaultAudioPlayerManager manager() {
        var manager=new DefaultAudioPlayerManager();
        manager.registerSourceManager(new YoutubeAudioSourceManager(new AndroidVr()));
        return manager;
    }
    public static void main(String[] args)throws Exception{
        var shared=manager();
        try(var log=new PrintWriter("java.time")){
            for(int i=0;i<6;i++)new Timing().play(shared,"timing",i,log);
        }finally{shared.shutdown();}
        try(var log=new PrintWriter("java-cold.time")){
            for(int i=0;i<6;i++){
                var single=manager();
                try{new Timing().play(single,"cold",i,log);}finally{single.shutdown();}
            }
        }
        var pair=new DefaultAudioPlayerManager();
        pair.registerSourceManager(new YoutubeAudioSourceManager(new AndroidVr(),new Ios()));
        try(var log=new PrintWriter("java.failures")){
            for(var name:new String[]{"refused","seek","expired","unavailable","cut","original","descriptive","live","live-rn"})
                new Timing().play(pair,name,-1,log);
        }finally{pair.shutdown();}
    }
}
