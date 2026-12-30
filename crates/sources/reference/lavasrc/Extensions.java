import com.github.topi314.lavasrc.applemusic.AppleMusicSourceManager;
import com.github.topi314.lavasrc.deezer.DeezerAudioSourceManager;
import com.github.topi314.lavasrc.lrclib.LrcLibLyricsManager;
import com.github.topi314.lavasrc.spotify.SpotifySourceManager;
import com.github.topi314.lavasrc.vkmusic.VkMusicSourceManager;
import com.github.topi314.lavasrc.yandexmusic.YandexMusicSourceManager;
import com.github.topi314.lavasrc.youtube.YoutubeSearchManager;
import com.github.topi314.lavasearch.result.AudioSearchResult;
import com.github.topi314.lavalyrics.lyrics.AudioLyrics;
import java.util.ArrayList;
import java.util.Set;
import java.nio.file.*;

public final class Extensions {
    static final ArrayList<String> results = new ArrayList<>();
    static void search(AudioSearchResult v) {
        for (var t : v.getTracks()) results.add(t.getIdentifier());
        for (var t : v.getTexts()) results.add(t.getText());
    }
    static void lyrics(AudioLyrics v) {
        if (v==null) {
            results.add("absent");
            return;
        }
        results.add(v.getSourceName());
        results.add(v.getProvider());
        results.add(String.valueOf(v.getText()));
        if (v.getLines()==null) return;
        for (var l : v.getLines()) {
            results.add(l.getTimestamp().toMillis()+" "+(l.getDuration()==null?"null":l.getDuration().toMillis())+" "+l.getLine());
        }
    }
    public static void main(String[] args) throws Exception {
        var yt=new YoutubeSearchManager(()->null,"US","en");
        var lr=new LrcLibLyricsManager();
        var dz=new DeezerAudioSourceManager("unused","fixture");
        var sp=new SpotifySourceManager((String[]) null,"fixture","fixture","US",x->null);
        var ym=new YandexMusicSourceManager("fixture");
        var vk=new VkMusicSourceManager("fixture");
        var am=new AppleMusicSourceManager(null,Files.readString(Path.of("fixture-apple")),"us",x->null);
        var only=Set.of(AudioSearchResult.Type.TRACK);
        search(yt.loadSearch("ytsearch:x",Set.of()));
        search(yt.loadSearch("ytmsearch:x",Set.of()));
        search(sp.loadSearch("spsearch:x",only));
        search(am.loadSearch("amsearch:x",only));
        var deezer=dz.loadSearch("dzsearch:x",only);
        search(deezer);
        search(ym.loadSearch("ymsearch:x",only));
        var vkResult=vk.loadSearch("vksearch:x",only);
        search(vkResult);
        lyrics(lr.loadLyrics(new Providers("A","US-123")));
        lyrics(dz.getLyrics("1"));
        sp.setSpDc("fixture");
        sp.setCustomTokenEndpoint("https://audio.test/token");
        lyrics(sp.getLyrics("1"));
        lyrics(vk.loadLyrics(vkResult.getTracks().get(0)));
        lyrics(yt.loadLyrics(deezer.getTracks().get(0)));
        Files.write(Path.of("extras.txt"),results);
        yt.shutdown();
        lr.shutdown();
        dz.shutdown();
        sp.shutdown();
        am.shutdown();
        ym.shutdown();
        vk.shutdown();
    }
}
