import com.sedmelluq.discord.lavaplayer.format.Pcm16AudioDataFormat;
import com.sedmelluq.discord.lavaplayer.player.*;
import com.sedmelluq.discord.lavaplayer.source.http.HttpAudioSourceManager;
import com.sedmelluq.discord.lavaplayer.source.local.LocalAudioSourceManager;
import com.sedmelluq.discord.lavaplayer.tools.FriendlyException;
import com.sedmelluq.discord.lavaplayer.tools.io.MessageInput;
import com.sedmelluq.discord.lavaplayer.track.*;
import com.sedmelluq.discord.lavaplayer.track.playback.*;
import com.sedmelluq.lava.extensions.youtuberotator.planner.*;
import com.sedmelluq.lava.extensions.youtuberotator.tools.ip.*;
import org.apache.http.HttpHost;
import org.apache.http.client.methods.HttpGet;
import org.apache.http.client.protocol.HttpClientContext;
import java.io.*;
import java.util.*;
import java.net.*;
import java.nio.file.*;

// The tracks come from the 4.3.0 REST. Its own executor plays them without a voice connection.
public final class Reference implements TrackStateListener {
    String error;
    public void onTrackException(AudioTrack track, FriendlyException e) {
        var causes=new StringJoiner("\t");
        for(Throwable cause=e.getCause(); cause!=null; cause=cause.getCause()) causes.add(cause.toString());
        error=e.severity+"\t"+e.getMessage()+"\t"+causes.setEmptyValue("-");
    }
    public void onTrackStuck(AudioTrack track,long delay){throw new AssertionError("playback stuck");}
    String play(DefaultAudioPlayerManager manager,String encoded,String name) throws Exception {
        var input=new MessageInput(new ByteArrayInputStream(Base64.getDecoder().decode(encoded)));
        var track=(InternalAudioTrack)manager.decodeTrack(input).decodedTrack;
        var probeBytes=new ByteArrayOutputStream();
        track.getSourceManager().encodeTrack(track,new DataOutputStream(probeBytes));
        var probe=new DataInputStream(new ByteArrayInputStream(probeBytes.toByteArray())).readUTF();
        var config=new AudioConfiguration();
        config.setOutputFormat(new Pcm16AudioDataFormat(2,48000,960,false));
        var executor=new LocalAudioTrackExecutor(track,config,new AudioPlayerOptions(),false,10000){
            @Override public void waitOnEnd(){}
        };
        executor.execute(this);
        Thread.interrupted();
        int frames=0;
        AudioFrame frame;
        var pcm=new ByteArrayOutputStream();
        while((frame=executor.provide())!=null&&!frame.isTerminator()) {
            pcm.write(frame.getData(),0,frame.getDataLength());
            frames++;
        }
        Files.write(Path.of("java-"+name.replace('/','_')+".pcm"),pcm.toByteArray());
        return probe+"\t"+(error!=null?error:(frames>0?"audio":"empty"));
    }
    static long index(AbstractRoutePlanner p) {
        if(p instanceof NanoIpRoutePlanner nano) return nano.getCurrentAddress();
        if(p instanceof RotatingNanoIpRoutePlanner rotating) return rotating.getAddressIndexInBlock();
        return 0;
    }
    static void routes() throws Exception {
        try(var out=new PrintWriter("routes.tsv")){
            var f=RotatingIpRoutePlanner.class.getDeclaredField("random");
            f.setAccessible(true);
            ((Random)f.get(null)).setSeed(27182);
            var steps=new Random(27182);
            for (int i=0;i<12;i++) out.println("step\t"+steps.nextInt(10));
            var random=Ipv4Block.class.getDeclaredField("random");
            random.setAccessible(true);
            ((Random)random.get(null)).setSeed(31415);
            var offsets=new Random(31415);
            for (int i=0;i<12;i++) out.println("offset\t"+(offsets.nextInt() & 255));
            for(var p:List.of(
                new RotatingIpRoutePlanner(List.of(new Ipv4Block("10.0.0.5/24"))),
                new BalancingIpRoutePlanner(List.of(new Ipv4Block("10.0.0.7/24"))),
                new NanoIpRoutePlanner(List.of(new Ipv6Block("2001:db8::/64")),true),
                new RotatingNanoIpRoutePlanner(List.of(new Ipv6Block("2001:db8::/62"))),
                new RotatingIpRoutePlanner(List.of(new Ipv4Block("10.0.0.5/25"))),
                new NanoIpRoutePlanner(List.of(new Ipv6Block("2001:db8::/48")),true)
            )){
                var host=new HttpHost(p.getIpBlock().getType()==Inet6Address.class?"::1":"127.0.0.1",80);
                for(int i=0;i<12;i++){
                    var context=HttpClientContext.create();
                    try {
                        long before=index(p);
                        var local=p.determineRoute(host,new HttpGet("/"),context).getLocalAddress();
                        if (local instanceof Inet6Address) {
                            long n=java.nio.ByteBuffer.wrap(local.getAddress()).getLong(8);
                            if (n<before || n>index(p)) throw new AssertionError("nanoseconds");
                        }
                        out.println(p.getClass().getSimpleName()+"\t"+local);
                        if(p instanceof RotatingIpRoutePlanner || p instanceof RotatingNanoIpRoutePlanner)
                            p.markAddressFailing(context);
                    }catch(RuntimeException e){
                        out.println("error\t"+e.getMessage());
                        break;
                    }
                }
            }
        }
    }
    public static void main(String[] args) throws Exception {
        routes();
        var sample=com.sedmelluq.discord.lavaplayer.tools.JsonBrowser.parse("{/*x*/n:1e10,b:true,v:[12.9]} trailing");
        if (!"1.0E10".equals(sample.get("n").text()) || !sample.get("b").asBoolean(false)
            || sample.get("v").index(0).asLong(0)!=12 || sample.get("x").text()!=null)
            throw new AssertionError("JsonBrowser");
        var manager=new DefaultAudioPlayerManager();
        manager.registerSourceManager(new LocalAudioSourceManager());
        manager.registerSourceManager(new HttpAudioSourceManager());
        try(var out=new PrintWriter("played.tsv")){
            for(String line:Files.readAllLines(Path.of("encoded.tsv"))){
                var fields=line.split("\t");
                Files.writeString(Path.of("active"),"java/"+fields[0]);
                out.println(fields[0]+"\t"+new Reference().play(manager,fields[1],fields[0]));
                out.flush();
            }
        }finally{manager.shutdown();}
    }
}
