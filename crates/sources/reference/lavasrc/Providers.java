import com.github.topi314.lavasrc.mirror.DefaultMirroringAudioTrackResolver;
import com.github.topi314.lavasrc.spotify.SpotifyAudioTrack;
import com.sedmelluq.discord.lavaplayer.track.*;
import java.util.ArrayList;
import java.util.List;
import java.nio.file.*;

public final class Providers extends SpotifyAudioTrack {
    static final List<String> queries = new ArrayList<>();
    Providers(String author, String isrc) {
        super(new AudioTrackInfo("X",author,45,"1",false,null,null,isrc),null);
    }

    @Override public AudioItem loadItem(String id) {
        queries.add(id);
        if (id.startsWith("bad:")) throw new IllegalStateException("test");
        if (id.startsWith("empty:")) return new BasicAudioPlaylist("test",List.of(),null,true);
        return id.startsWith("find:") ? this : AudioReference.NO_TRACK;
    }

    public static void main(String[] args) throws Exception {
        var track = new Providers("A","US-123");
        var unknown = new Providers("unknown",null);
        var defaults = new DefaultMirroringAudioTrackResolver(null);
        var custom = new DefaultMirroringAudioTrackResolver(new String[]{"spsearch:%QUERY%",
            "amsearch:%QUERY%","bad:%ISRC%","empty:%QUERY%","find:%QUERY%","unused:%QUERY%"});
        for (var t : List.of(track,unknown)) {
            if (defaults.apply(t) != AudioReference.NO_TRACK || custom.apply(t) != t)
                throw new AssertionError();
        }
        Files.write(Path.of("providers.txt"),queries);
    }
}
