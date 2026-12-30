import com.sedmelluq.discord.lavaplayer.container.common.OpusPacketRouter;
import com.sedmelluq.discord.lavaplayer.filter.*;
import com.sedmelluq.discord.lavaplayer.filter.volume.PcmVolumeProcessor;
import com.sedmelluq.discord.lavaplayer.format.*;
import com.sedmelluq.discord.lavaplayer.format.transcoder.*;
import com.sedmelluq.discord.lavaplayer.player.*;
import com.sedmelluq.discord.lavaplayer.player.event.AudioEventAdapter;
import com.sedmelluq.discord.lavaplayer.tools.FriendlyException;
import com.sedmelluq.discord.lavaplayer.track.*;
import com.sedmelluq.discord.lavaplayer.track.playback.*;
import java.io.*;
import java.nio.*;
import java.nio.file.*;
import java.util.*;
import java.util.concurrent.*;
import java.util.concurrent.locks.LockSupport;
import javax.sound.sampled.*;
import lavalink.server.player.filters.*;

import static com.sedmelluq.discord.lavaplayer.format.StandardAudioDataFormats.*;
import static java.nio.ByteOrder.*;

// The commands drive the real lavaplayer queues. The feed barrier
// stops the source between two blocks, without suspending the voice thread.
public class Reference extends AudioEventAdapter {
    static final DefaultAudioPlayerManager manager = new DefaultAudioPlayerManager();
    static final DefaultAudioPlayerManager pcmManager = new DefaultAudioPlayerManager();
    static long cpuMicros() throws IOException {
        for (String line : Files.readAllLines(Path.of("/sys/fs/cgroup/cpu.stat"))) {
            if (line.startsWith("usage_usec ")) return Long.parseLong(line.split(" ")[1]);
        }
        throw new IOException("usage_usec");
    }
    static final Map<String,short[][]> waves = new HashMap<>();
    static final Map<String,byte[][]> packets = new HashMap<>();
    static final Path dir = Path.of("/out");
    static final long SECOND = 1_000_000_000L;

    static void wave(String name, int rate, boolean tone) throws Exception {
        int n = rate / 50;
        short[][] data = new short[400][2*n];
        ByteBuffer bytes = ByteBuffer.allocate(data.length*n*4).order(LITTLE_ENDIAN);
        Random noise = new Random(712);
        for (int i=0; i<data.length; ++i) {
            for (int j=0; j<n; ++j) {
                double t = (double)(i*n+j)/rate;
                double x = Math.sin(2*Math.PI*440*t), y = Math.sin(2*Math.PI*660*t);
                data[i][2*j] = (short)(11000*x + (tone ? 0 : noise.nextInt(801)-400));
                data[i][2*j+1] = (short)(9500*y + (tone ? 0 : noise.nextInt(801)-400));
                bytes.putShort(data[i][2*j]).putShort(data[i][2*j+1]);
            }
        }
        try (AudioInputStream input = new AudioInputStream(new ByteArrayInputStream(bytes.array()),
                new AudioFormat(rate, 16, 2, true, false), data.length*n)) {
            AudioSystem.write(input, AudioFileFormat.Type.WAVE, dir.resolve(name+".wav").toFile());
        }
        waves.put(name,data);
    }

    static void packets(String name,int samples) throws Exception {
        var enc = new OpusAudioDataFormat(2,48000,samples).createEncoder(manager.getConfiguration());
        ShortBuffer buf = ByteBuffer.allocateDirect(samples*4).order(nativeOrder()).asShortBuffer();
        byte[][] data = new byte[48000/samples][];
        try (DataOutputStream out = new DataOutputStream(Files.newOutputStream(dir.resolve(name+".bin")))) {
            for (int i=0;i<data.length;i++) {
                buf.clear().put(waves.get("wav")[i*samples/960],(i*samples%960)*2,samples*2).flip();
                data[i]=enc.encode(buf);
                out.writeShort(data[i].length);
                out.write(data[i]);
            }
        } finally {enc.close();}
        packets.put(name,data);
    }

    static void volumes() throws Exception {
        var processor = new PcmVolumeProcessor(100);
        var field = PcmVolumeProcessor.class.getDeclaredField("integerMultiplier");
        field.setAccessible(true);
        try (PrintWriter out = new PrintWriter(Files.newBufferedWriter(dir.resolve("volumes")))) {
            for (int v=0;v<=1000;v++) {
                processor.applyVolume(100,v,ShortBuffer.allocate(1));
                out.println(v==100 ? 10000 : field.getInt(processor));
            }
        }
    }

    static FilterChain filters(String key) {
        boolean all=key.equals("all"), order=key.equals("order");
        FilterChain chain = new FilterChain(
            switch(key) {
                case "all","volume" -> new VolumeConfig(0.7f);
                case "near" -> new VolumeConfig(1.01f);
                case "neutral","one" -> new VolumeConfig(1f);
                case "invalid" -> new VolumeConfig(6f);
                case "negative" -> new VolumeConfig(-0.2f);
                case "depth" -> new VolumeConfig(0.5f);
                default -> null;
            },
            all || key.equals("eq") ? new EqualizerConfig(List.of(new Band(0,0.12f), new Band(4,-0.1f), new Band(8,0.23f),new Band(11,-0.2f),new Band(14,0.3f))) : null,
            all || key.equals("karaoke") ? new KaraokeConfig(0.65f,0.8f,220f,100f) : null,
            switch(key) {
                case "all","tempo" -> new TimescaleConfig(1.25,1,1);
                case "pitch" -> new TimescaleConfig(1,1.2,1);
                case "rate" -> new TimescaleConfig(1,1,0.8);
                case "bad-speed" -> new TimescaleConfig(0,1,1);
                case "bad-rate" -> new TimescaleConfig(1,1,0);
                case "bad-pitch" -> new TimescaleConfig(1,0,1);
                default -> null;
            },
            switch(key) {
                case "all","tremolo" -> new TremoloConfig(2,0.5f);
                case "bad-hz" -> new TremoloConfig(0,0.5f);
                case "bad-depth" -> new TremoloConfig(2,1.1f);
                default -> null;
            },
            switch(key) {
                case "all","vibrato" -> new VibratoConfig(2,0.5f);
                case "depth","idle" -> new VibratoConfig(2,0);
                case "bad-vibrato" -> new VibratoConfig(15,0.5f);
                default -> null;
            },
            all || key.equals("distortion") ? new DistortionConfig(0.2f,1.1f,0,1,0.15f,1,-0.03f,1.5f) : null,
            all || order || key.equals("rotation") ? new RotationConfig(-1.5) : null,
            all || order || key.equals("mix") ? new ChannelMixConfig(0.75f,0.25f,0.3f,0.7f) : null,
            all || key.equals("lowpass") || key.equals("one") ? new LowPassConfig(4) : null);
        return chain.isEnabled() ? chain : null;
    }

    class Source extends BaseAudioTrack {
        final Semaphore permits = new Semaphore(0);
        final CountDownLatch sought = new CountDownLatch(1);
        int index;
        Source(String id) {super(new AudioTrackInfo(id,"",count*20L,id,false,null,null,null));}

        @Override public void process(LocalAudioTrackExecutor executor) throws Exception {
            if (source.equals("fail")) throw new EOFException();
            var ctx = executor.getProcessingContext();
            var compressed = packets.get(source);
            var samples = waves.getOrDefault(source,waves.get("wav"));
            var route = compressed==null ? null : new OpusPacketRouter(ctx,48000,2);
            var pcm = route==null ? AudioPipelineFactory.create(ctx,new PcmFormat(2,samples[0].length*25)) : null;
            try {
                executor.executeProcessingLoop(() -> {
                    while (true) {
                        if (!permits.tryAcquire(12,TimeUnit.SECONDS)) throw new IOException("feed");
                        if (index==count) {
                            if (source.equals("broken")) throw new EOFException();
                            return;
                        }
                        if (route!=null) route.process(ByteBuffer.wrap(compressed[index%compressed.length]));
                        else {
                            short[] data=samples[index%samples.length];
                            pcm.process(data,0,data.length);
                        }
                        index++;
                    }
                }, ms -> {
                    index=(int)(ms/20);
                    if (route!=null) route.seekPerformed(ms,ms); else pcm.seekPerformed(ms,ms);
                    sought.countDown();
                });
            } finally {if (pcm!=null) pcm.close(); else route.close();}
        }
    }

    final String name,source;
    final int count;
    final DefaultAudioPlayer player;
    final boolean bench,raw;
    final List<String> events = new CopyOnWriteArrayList<>();
    final StringBuilder positions = new StringBuilder();
    final ByteArrayOutputStream audio = new ByteArrayOutputStream();
    final CountDownLatch error = new CountDownLatch(1);
    boolean marker;
    int frames;
    Source track;
    final AudioChunkDecoder decoder;
    final ByteBuffer decoded = ByteBuffer.allocateDirect(3840).order(LITTLE_ENDIAN);
    final byte[] chunk = new byte[3840];

    Reference(String[] row,boolean raw,boolean bench) {
        this.name=row[0]; source=row[1]; count=Integer.parseInt(row[2]);
        this.raw=raw; this.bench=bench;
        // The configuration is shared by all players of the same manager.
        var players=raw ? pcmManager : manager;
        players.setTrackStuckThreshold(name.equals("stuck") ? 100 : 10000);
        var cfg=players.getConfiguration();
        cfg.setOutputFormat(raw ? DISCORD_PCM_S16_LE : DISCORD_OPUS);
        cfg.setOpusEncodingQuality(name.equals("quality0") ? 0 : 10);
        cfg.setFilterHotSwapEnabled(true);
        cfg.setResamplingQuality(switch(name) {
            case "high" -> AudioConfiguration.ResamplingQuality.HIGH;
            case "medium" -> AudioConfiguration.ResamplingQuality.MEDIUM;
            default -> AudioConfiguration.ResamplingQuality.LOW;
        });
        player=(DefaultAudioPlayer)players.createPlayer();
        player.setFrameBufferDuration(400);
        player.setFilterFactory(filters(row[3]));
        player.setVolume(Integer.parseInt(row[4]));
        player.addListener(this);
        decoder=bench || raw ? null : DISCORD_OPUS.createDecoder();
    }

    public void onTrackStart(AudioPlayer p, AudioTrack t) {events.add("start "+t.getIdentifier()+" "+t.getPosition());}
    public void onTrackStuck(AudioPlayer p, AudioTrack t,long ms) {events.add("stuck "+ms);}
    public void onTrackEnd(AudioPlayer p, AudioTrack t, AudioTrackEndReason why) {
        events.add("end "+t.getIdentifier()+" "+(marker?"FINISHED":why)+" "+t.getPosition());
    }
    public void onTrackException(AudioPlayer p, AudioTrack t, FriendlyException e) {
        Throwable cause=e;
        while (cause.getCause()!=null) cause=cause.getCause();
        events.add("error "+e.severity+" "+e.getMessage()+" "+cause);
        error.countDown();
    }

    void take(int amount) throws Exception {
        long limit=System.nanoTime()+12*SECOND;
        while (amount>0 && player.getPlayingTrack()!=null) {
            if (System.nanoTime()>limit) throw new IOException(name+" stalled "+events);
            AudioFrame frame=player.provide();
            if (frame==null) {LockSupport.parkNanos(100000); continue;}
            if (!bench) {
                positions.append(frame.getTimecode()).append(' ');
                byte[] bytes=frame.getData();
                if (raw) audio.write(bytes);
                else {
                    if (source.equals("opus") && player.getVolume()==100 &&
                            !Arrays.equals(bytes,packets.get(source)[(int)(frame.getTimecode()/20)-1]))
                        throw new AssertionError("passthrough "+name);
                    decoder.decode(bytes,decoded.clear().asShortBuffer());
                    decoded.clear();
                    decoded.get(chunk); audio.write(chunk);
                }
            }
            frames++;
            amount--;
        }
    }

    long run(String[] row) throws Exception {
        long cpu=cpuMicros();
        track=new Source("a");
        player.playTrack(track);
        try {
            for (String command : Arrays.copyOfRange(row,5,row.length)) {
                String[] parts=command.split(":");
                int n=parts.length<2 || parts[0].equals("filter") ? 0 : Integer.parseInt(parts[1]);
                switch (parts[0]) {
                    case "feed" -> track.permits.release(n);
                    case "take" -> take(n);
                    case "drain" -> {track.permits.release(count+1);take(Integer.MAX_VALUE);}
                    case "stop" -> player.stopTrack();
                    case "replace" -> {track=new Source("b");player.playTrack(track);}
                    case "pause" -> {
                        player.setPaused(true);
                        if(player.provide()!=null) throw new AssertionError("pause");
                    }
                    case "resume" -> player.setPaused(false);
                    case "cleanup" -> {
                        var last=DefaultAudioPlayer.class.getDeclaredField("lastRequestTime");
                        last.setAccessible(true);
                        last.setLong(player,System.currentTimeMillis()-61000);
                        player.checkCleanup(60000);
                    }
                    case "stall" -> {
                        Thread.sleep(150);
                        if(player.provide()!=null) throw new AssertionError("stall");
                    }
                    case "error" -> {if(!error.await(4,TimeUnit.SECONDS)) throw new IOException(name+" exception");}
                    case "filter" -> player.setFilterFactory(filters(parts[1]));
                    case "seek" -> {
                        track.setPosition(n);
                        if(!track.sought.await(4,TimeUnit.SECONDS)) throw new IOException(name+" seek");
                    }
                    case "end" -> track.setMarker(new TrackMarker(n,state -> {
                        if(state==TrackMarkerHandler.MarkerState.REACHED || state==TrackMarkerHandler.MarkerState.BYPASSED) {
                            marker=true;
                            player.stopTrack();
                        }
                    }));
                    default -> throw new IllegalArgumentException(command);
                }
            }
            long used=cpuMicros()-cpu;
            if(bench && (frames==0 || error.getCount()==0)) throw new AssertionError(events);
            if(!bench) {
                String prefix=name+(raw?".pcm":".opus");
                try (var file = Files.newOutputStream(dir.resolve(prefix))) {audio.writeTo(file);}
                Files.writeString(dir.resolve(prefix+".events"),String.join("\n",events)+"\n");
                Files.writeString(dir.resolve(prefix+".positions"),positions+"\n");
            }
            return used;
        } finally {
            if (decoder!=null) decoder.close();
            player.destroy();
        }
    }

    static void scenarios(boolean raw) throws Exception {
        for(String line:Files.readAllLines(Path.of("/cases"))) {
            if(line.isBlank() || line.startsWith("#")) continue;
            String[] row=line.split(" +");
            if (raw && (packets.containsKey(row[1]) || row[4].equals("0"))) continue;
            new Reference(row,raw,false).run(row);
        }
    }

    static void cpu() throws Exception {
        for(String test:List.of("direct opus 3000 - 100 drain","recode short 6000 - 100 drain","all opus 3000 all 100 drain")) {
            String[] row=test.split(" ");
            new Reference(row,false,true).run(row);
            long total=0;
            int repeat=row[0].equals("direct")?20:3;
            for(int i=0;i<repeat;i++) total+=new Reference(row,false,true).run(row);
            System.out.printf(Locale.ROOT,"Java %s %.2f ms CPU/min%n",row[0],total/(1000.*repeat));
        }
    }

    public static void main(String[] args) throws Exception {
        try {
            wave("wav",48000,false);
            packets("opus",960); packets("short",480);
            if (args[0].equals("cpu")) {
                cpu();
                return;
            }
            wave("tone",48000,true); wave("wav441",44100,false);
            volumes();
            var executor=Executors.newSingleThreadExecutor();
            try {
                var pcm=executor.submit(() -> {scenarios(true); return null;});
                scenarios(false);
                pcm.get(180,TimeUnit.SECONDS);
            } finally {executor.shutdownNow();}
        } finally {
            manager.shutdown();
            pcmManager.shutdown();
        }
    }
}
