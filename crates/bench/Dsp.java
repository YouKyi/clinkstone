import java.io.DataOutputStream;
import java.lang.reflect.Proxy;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.*;
import com.sedmelluq.discord.lavaplayer.filter.*;
import com.sedmelluq.discord.lavaplayer.format.StandardAudioDataFormats;
import dev.arbjerg.lavalink.api.AudioFilterExtension;
import kotlinx.serialization.json.*;
import lavalink.server.player.filters.*;
import org.springframework.context.annotation.AnnotationConfigApplicationContext;

// The same public entry point as the server. Only the PCM leaves the bench.
public class Dsp {
    public static void main(String[] args) throws Exception {
        try (var ctx = new AnnotationConfigApplicationContext("me.devoxin.lavadspx.plugin")) {
            var extensions = new ArrayList<>(ctx.getBeansOfType(AudioFilterExtension.class).values());
            var names = List.of("low-pass", "high-pass", "echo", "normalization");
            extensions.sort(Comparator.comparingInt(e -> names.indexOf(e.getName())));
            if (!extensions.stream().map(AudioFilterExtension::getName).toList().equals(names))
                throw new IllegalStateException("Missing extensions");
            var config = Map.of(
                "low-pass", "{\"cutoffFrequency\":700,\"boostFactor\":1.1}",
                "high-pass", "{\"cutoffFrequency\":500,\"boostFactor\":0.9}",
                "normalization", "{\"maxAmplitude\":0.25,\"adaptive\":true}",
                "echo", "{\"echoLength\":0.03,\"decay\":0.5}");
            for (int mask : new int[]{1,2,4,8,15,31}) {
                var chain = new FilterChain(null,null,null,null,null,null,null,null,null,
                    mask==31 ? new LowPassConfig(4) : null);
                Map<String,JsonElement> values = new HashMap<>();
                for (int i=0; i<4; i++) if ((mask & (1<<i))!=0)
                    values.put(names.get(i), Json.Default.parseToJsonElement(config.get(names.get(i))));
                chain.parsePluginConfigs(values, extensions);
                try (var out = new DataOutputStream(Files.newOutputStream(Path.of("pcm-"+mask)))) {
                    UniversalPcmAudioFilter sink = (UniversalPcmAudioFilter)Proxy.newProxyInstance(
                        Dsp.class.getClassLoader(), new Class[]{UniversalPcmAudioFilter.class}, (proxy,m,a)-> {
                            if (m.getName().equals("process")) {
                                float[][] data=(float[][])a[0];
                                for(int j=(int)a[1]; j<(int)a[1]+(int)a[2]; j++)
                                    for(float[] channel:data) out.writeFloat(channel[j]);
                            }
                            return null;
                        });
                    var inputs=chain.buildChain(null, StandardAudioDataFormats.DISCORD_PCM_S16_LE, sink);
                    var head=(FloatPcmAudioFilter)inputs.get(0);
                    for(int block=0;block<10;block++){
                        float[][] data=new float[2][960];
                        for(int i=0;i<960;i++){
                            int j=block*960+i;
                            data[0][i]=j==0 ? 0.8f : 0;
                            data[1][i]=((j*37)%199-99)/128f;
                        }
                        head.process(data,0,960);
                    }
                }
            }
        }
    }
}
