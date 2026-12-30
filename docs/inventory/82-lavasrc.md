# 82 — LavaSrc 4.8.3

Reference for PLG-008, 010 and 013 in `.refs/plugins/src/LavaSrc` (Apache-2.0).
The classes are under `com/github/topi314/lavasrc`, in `main/src/main/java` or
`plugin/src/main/java`. P means `plugin/LavaSrcPlugin.java`, C the directory
`plugin/config`, M the `*SourceManager.java` of the row and T its `*AudioTrack.java`.
Paths without a verb are GETs. "source" evidence remains to be compared.
The [bench](../../crates/sources/reference/lavasrc/README.md) is `crates/sources/reference/lavasrc/check`.
"JAR" indicates the case or cases of `cases.py` compared with Lavalink 4.3.0 and the 4.8.3 JAR.
The Providers and Extensions cases call the classes of that same JAR directly. "Rust playback"
indicates a first block on the simulated site. The column only qualifies the named inputs.

## Native server, work package 11c

The [server profile](../../crates/bench/README.md#lavasrc) uses the local JARs and simulated sites, with no real account.

| ID | Case | Result and limits | Evidence |
|---|---|---|---|
| LS-140 | Initialization | Coordinates or manifest, version and order of the managers in `/v4/info`, activation by environment. Configuration alone registers no source. | `tools/bench lavasrc`, test `lavasrc_registration` |
| LS-141 | REST | One track from each of the nine sources without an external program, Spotify list, Deezer search and error, YouTube search. Comparison of encoded tracks, `pluginInfo`, GET and POST decodings. | `tools/bench lavasrc`, JAR |
| LS-142 | PATCH | Password required. Success 200 empty, errors 401, 403, 405, 415, 400 and 500. Check of the Spotify and VK calls after update. The body is excluded from Rust logs. | `tools/bench lavasrc`, JAR and Rust logs |
| LS-143 | Spotify | YouTube search by ISRC, same 401 Opus packets. The player and events keep the client's track and data. The JSON duration can become the provider's, the encoded duration stays the catalog's. | `tools/bench lavasrc`, JAR and Rust |
| LS-144 | Deezer | Without ISRC, SoundCloud search by title and artist. The Rust player keeps the track encoded by the JAR, including at the start and end of playback. The JAR does not delegate this title to a provider. | `tools/bench lavasrc`, Rust playback only, without decryption |
| LS-145 | yt-dlp | The JAR launches the witness program. Rust decodes its track and reports the missing program at startup, then on request. The shipped image cannot run it. | `tools/bench lavasrc`, second startup |

The Rust PATCH applies the changes together, limits account strings to 16 KiB and reserves the yt-dlp path and arguments for startup. The LavaSearch and LavaLyrics routes are not included.

## Common contract

| ID | Function | Reference behavior | Source | Evidence |
|---|---|---|---|---|
| LS-001 | Selection | Under `plugins.lavasrc.sources`, all booleans are false. Audio order spotify, appleMusic, deezer, yandexMusic, floweryTTS, vkMusic, tidal, qobuz, ytdlp, jiosaavn. YouTube is a search manager. | C/SourcesConfig, P.configure | JAR order |
| LS-002 | Lyrics | `lyrics-sources` disables spotify, deezer, youtube, yandexMusic, vkMusic, lrcLib. Yandex and VK enabled for lyrics only also register their audio source. | C/LyricsSourcesConfig, P | source |
| LS-003 | HTTP | 404 and 204 give null. Any other failure with missing content or wrong status, SUSPICIOUS `Server responded with an error.`, cause `java.lang.IllegalStateException: Response code from channel info is N`. | JAR 4.8.3, LavaSrcTools.fetchResponseAsJson | JAR dz-404, dz-error and dz-json |
| LS-004 | Track | After the name and before the position, five fields in the order `albumName, albumUrl, artistUrl, artistArtworkUrl, previewUrl`. For each, a presence byte then Java writeUTF if present. Finally an `isPreview` byte. Flowery adds nothing. | ExtendedAudioSourceManager.encodeTrack, flowerytts/M | JAR encoded |
| LS-005 | Old format | If only the eight position bytes remain, five null values and false. The position bytes stay intact. | ExtendedAudioSourceManager.decodeTrack | JAR legacy |
| LS-006 | Track pluginInfo | The six fields of LS-004 even if null. Spotify adds `isLocal` true for the identifier `local`. An ordinary track gives {}. | plugin/LavaSrcAudioPluginInfoModifier, SpotifyAudioTrack.isLocal | JAR pluginInfo |
| LS-007 | List pluginInfo | `type` is album, playlist, artist or recommendations. `url, artworkUrl, author, totalTracks` can be null. Selection -1. Simple lists have no extension. | same class, ExtendedAudioPlaylist | JAR playlists |
| LS-008 | Providers | Missing or empty `providers` gives `ytsearch:"%ISRC%"`, then `ytsearch:%QUERY%`. Ignore spsearch: and amsearch:. | C/LavaSrcConfig, mirror/DefaultMirroringAudioTrackResolver | JAR Providers |
| LS-009 | Substitution | Skip a template with %ISRC% if the code is missing or empty, otherwise remove its hyphens. Then replace each %QUERY% with title, space and author unless the author is exactly `unknown`. | same class | JAR Providers |
| LS-010 | Opening | Try in order, skip error, missing and empty list. Take the track or the first of the list even if the selection differs. COMMON failure `No mirror found for track`. If the resolver returns an empty list, `No tracks found in playlist or search result for track`. | mirror/MirroringAudioTrack.process, TrackNotFoundException | JAR Providers and unit saturated_providers |
| LS-011 | Preview | Prefixes spprev:, amprev:, dzprev:, jsprev: before identifier or search. Duration 30000 ms. Spotify, Apple and Deezer preview directly by previewUrl or COMMON `No preview url found`. | M and T, mirror/MirroringAudioTrack | JAR search, Rust playback |
| LS-012 | Proxy | yandexmusic, vkmusic and jiosaavn accept `proxy.url`, `username`, `password`. No proxy by default. | P, C/HttpProxyConfig, ProxyConfigurationService | source |
| LS-013 | PATCH /v4/lavasrc/config | Partial object, null and missing sources ignored. Spotify accepts spDc, the clientId and clientSecret pair, preferPartnerApi, preferV1SearchApi, customTokenEndpoint. AppleMusic accepts mediaAPIToken. | P.updateConfig, protocol/Config.kt | JAR patch-sp |
| LS-014 | PATCH accounts | deezer.arl and formats (FLAC, MP3_320, MP3_256, MP3_128, MP3_64, AAC_64), yandexMusic.accessToken, vkMusic.userToken, qobuz.userOauthToken and the appId and appSecret pair. Empty list, `Deezer track formats must not be empty`. | same sources, deezer/M.setFormats | JAR patch-vk and unit atomic_patch |
| LS-015 | PATCH yt-dlp | The JAR changes the three positive limits, path and the two argument lists. It also tries to convert searchLimit to an integer if null. The native one reserves the executable and arguments for the startup configuration. | P.updateConfig, work package 11b decision | JAR patch-dl and unit program_limits_and_patch |

## Catalogs with providers

| ID | Function | Reference behavior | Source | Evidence |
|---|---|---|---|---|
| LS-020 | spotify | http(s)://[www.]open.spotify.com/[region/][user/id/]track, album, artist or playlist followed by an alphanumeric identifier with - and _. HEAD on spotify.link or open.spotify.com/s, 307 Location to https://open.spotify.com/. | spotify/M.loadItem | JAR sp and sp-short |
| LS-021 | Tokens | Basic clientId and clientSecret, POST accounts.spotify.com/api/token, grant_type=client_credentials, duration expires_in. Otherwise anonymous web token or customTokenEndpoint, accessTokenExpirationTimestampMs. spDc for lyrics. Bearer on the APIs. | SpotifyTokenTracker, M.getJson | JAR sp, patch-sp and Rust concurrency unit |
| LS-022 | spsearch: | api.spotify.com/v1/search?q=…&type=track&limit=10, then artists?ids=… if resolveArtistsInSearch (true). Remove local ones. | spotify/M.getSearch | JAR sp-find and sp-prev |
| LS-023 | Track | tracks/id then artists/id. First artist or Unknown, first image, duration in ms, external_ids.isrc, preview_url. Missing identifier gives local. | spotify/M.getTrack, parseTrack | JAR sp |
| LS-024 | Album | albums/id, artists/id, then albums/id/tracks?limit=50&offset=… and tracks/?ids=… per page, while next exists, albumLoadLimit 6. | spotify/M.getAlbum | JAR sp-album |
| LS-025 | Playlist | playlists/id then /items?limit=100&offset=…, next, playlistLoadLimit 6. Skip episode, null and local unless localFiles (false). Prefix 37i9dQZ in v1, `Spotify generated playlists are no longer accessible via anonymous tokens.` | spotify/M.getPlaylist | JAR sp-list and sp-gen |
| LS-026 | Artist | artists/id then /top-tracks?market=… with countryCode US. Name followed by 's Top Tracks. | spotify/M.getArtist | JAR sp-artist |
| LS-027 | sprec: | recommendations?seed_tracks=…&limit=20&market=… or mix:album, artist, track or isrc followed by :id. ISRC by search then spclient.wg.spotify.com/inspiredby-mix/v2/seed_to_playlist/spotify:type:id?response-format=json and first list. | spotify/M.getRecommendations | JAR sp-rec without mix |
| LS-028 | Partner | preferPartnerApi and preferV1SearchApi false. POST api-partner.spotify.com/pathfinder/v1/query, searchDesktop unless v1 preference, getTrack, fetchPlaylist, getAlbum, queryArtistOverview, internalLinkRecommenderTrack. v1 fallback, missing ISRC through spclient. | SpotifyPartnerApiClient, SpotifyRequestPayload, M | JAR patch-sp, searchDesktop |
| LS-030 | applemusic | [www.]music.apple.com/[country/]album, playlist, artist or song, optional slug, id. Album?i=id becomes song. countryCode us. | applemusic/M.loadItem, C/AppleMusicConfig | JAR am |
| LS-031 | Token | mediaAPIToken, exp minus 5 s and first root_https_origin for Origin. Otherwise music.apple.com then module script /assets/index*.js. `Invalid token provided.`, `Invalid token provided must have 3 parts separated by '.'`. musicKitKey, teamID and keyID not used by P. | AppleMusicTokenManager, P | JAR am, configured token |
| LS-032 | amsearch: | api.music.apple.com/v1/catalog/country/search?term=…&limit=25&extend=artistUrl. Track songs/id?extend=artistUrl, artists?ids=… for the images. URL decoded, album before ?, artwork by width and height. The JAR reads previews[0].hlsUrl. The copy of the sources says url. | applemusic/M.getSearch, getSong, parseTrack | JAR am and am-prev |
| LS-033 | Lists | albums/id?extend=artistUrl or playlists/id then /tracks?limit=300&offset=… with extend=artistUrl for playlist. next and albumLoadLimit or playlistLoadLimit at 6. | applemusic/M.getAlbum, getPlaylist | JAR am-album and am-list |
| LS-034 | Artist | artists/id/view/top-songs then artists/id. URL of the first title and artist image. | applemusic/M.getArtist | JAR am-artist |
| LS-040 | tidal | http(s)://[www. or listen.]tidal.com/[browse/]album, playlist, track or mix then id. `Tidal token must be provided`, x-tidal-token and countryCode US. | tidal/M, C/TidalConfig | JAR td |
| LS-041 | tdsearch: | api.tidal.com/v1/search?query=…&offset=0&limit=6&countryCode=US, searchLimit limit. Empty, `No query provided for search`. tracks/id, artists joined by comma, ignore zero duration, image 1280. | tidal/M.getSearch, parseTrack | JAR td-find and td-empty |
| LS-042 | Lists | albums/id/tracks (120) or playlists/id/tracks (750) then record. mixes/id/items without extension. tdrec: follows tracks/id then mixes.TRACK_MIX. Empty, `No track ID provided for recommendations`. | tidal/M.getAlbumOrPlaylist, getMix, getRecommendations | JAR td-album, td-list and td-rec |
| LS-050 | deezer | [www.]deezer.com/[country/]track, album, playlist, artist then digits. deezer.page.link and link.deezer.com, GET 301 or 302, dest parameter takes priority, reject /404. | deezer/M.loadItem, resolveShareUrl | JAR dz and dz-short |
| LS-051 | dzsearch:, dzisrc: | api.deezer.com/2.0/search?q=…, /track/isrc:… or /track/id. Type track, even if not readable. cover_xl or md5_image. | deezer/M.parseTrack, getSearch, getTrackByISRC | JAR dz-find and dz-prev, public trial |
| LS-052 | Lists | /album/id or /playlist/id then /tracks?limit=10000, /artist/id then /top?limit=50. Shared artist image for album or artist. | deezer/M.getAlbum, getPlaylist, getArtist | JAR dz-album, dz-list and dz-artist |
| LS-053 | dzrec: | Session sid and dzr_uniq_id, token from deezer.getUserData, POST gw-light.php, song.getSmartRadio for artist=, song.getSearchTrackMix for track= or id alone. | DeezerTokenTracker, deezer/M.getRecommendations | JAR dz-rec, artist |
| LS-054 | Playback | JAR requires masterDecryptionKey (`Deezer master key must be set`), formats MP3_128 then MP3_64. The native one decrypts nothing and goes through LS-008. | deezer/T, work package 11b decision | Rust playback |
| LS-060 | jiosaavn | https://www.jiosaavn.com/album, featured, s/playlist, song, artist then slug and id. jssearch: calls api.php?__call=search.getResults, JSON, cc=in, includeMetaTags=1. | jiosaavn/M.loadItem, getSearch | JAR js and js-prev, public trial |
| LS-061 | Lists | webapi.get with token and type, songs[0] for song, list for album or playlist (n=10000), topSongs for artist (n_song=20). Images 500x500, removal of &amp; and &quot;. | jiosaavn/M.parseTrack, getArtist, getPlaylist | JAR js-album, js-list and js-artist |
| LS-062 | jsrec: | webradio.createEntityStation then webradio.getSong k=20, otherwise song.getDetails and search.artistOtherTopSongs. Author Saavn Editor. | jiosaavn/M.getRecommendations | JAR js-rec, station |
| LS-063 | Playback | The JAR requires decryption.secretKey, algorithm DES, transformation DES/ECB/PKCS5Padding. `JioSaavn is enabled, but JioSaavn secret key is not provided`. Native through LS-008. | C/JioSaavnConfig, work package 11b decision | Rust playback |

## Direct sources

| ID | Function | Reference behavior | Source | Evidence |
|---|---|---|---|---|
| LS-070 | yandexmusic | music.yandex.ru, com, kz or by, /artist, /track, /album/id[/track/id], /users/u/playlists/id or /playlists/uuid. `Yandex Music accessToken must be set`, OAuth on api.music.yandex.net. | yandexmusic/M.loadItem, getJson | JAR ym |
| LS-071 | ymsearch:, ymrec: | /search?text=…&type=track&page=0, /tracks/id/similar. `The yandex music track identifier must be a number`. /tracks/id, available only, durationMs, podcast by album name, image 400. | yandexmusic/M.getSearch, getRecommendations, parseTrack | JAR ym-find, ym-rec and ym-error |
| LS-072 | Lists | /albums/id/with-tracks, /artists/id/tracks then record, /playlist/uuid or /users/u/playlists/id and rich-tracks=true. page-size 50, 10, 100 times albumLoadLimit, artistLoadLimit, playlistLoadLimit (1). kind 3 is the favorites list. | yandexmusic/M.getAlbum, getArtist, getPlaylist | JAR ym-album, ym-artist, ym-list and ym-uuid |
| LS-073 | Playback | /tracks/id/download-info, MP3 at the highest bitrate then XML downloadInfoUrl and signed address. `No download URL found for track id`, `No download Mp3 item URL found for track id`, `No downloadInfo found for track id`. | yandexmusic/T.getDownloadURL | Rust playback, URL and XML |
| LS-080 | vkmusic | [www.]vk.com or ru, audioowner_id, artist/domain, music/playlist or album/owner_id[_key], audiosN?q=…&z=audio_playlist…. `Vk Music user token must be set`. api.vk.com/method/audio.*, version 5.199. | vkmusic/M.loadItem, getJson | JAR vk |
| LS-081 | vksearch:, vkrec: | search with sort=2, getRecommendations, count=recommendationLoadLimit (1). getById with audios=owner_id. Ignore missing URL. | vkmusic/M.getSearch, getRecommendations, parseTrack | JAR vk-find and vk-rec |
| LS-082 | Lists | get then getPlaylistById, type 1 album, count=50 × playlistLoadLimit. getAudiosByArtist then getArtistById, count=20 × artistLoadLimit. Limits 1. | vkmusic/M.getPlaylist, getArtist | JAR vk-list and vk-artist |
| LS-083 | Playback | getById again, first MP3 url. `Empty response for track id`, `No download url found for track id`. | vkmusic/T.getMp3TrackUri | JAR Playback, play-vk |
| LS-090 | qobuz | http(s)://[www., play. or open.]qobuz.com/[xx-xx/]album, playlist, track or artist, optional slug and id. x-app-id, x-user-auth-token. `User Oauth token cannot be null or empty.` | qobuz/M, QobuzTokenTracker | JAR qb |
| LS-091 | qbsearch:, qbisrc: | www.qobuz.com/api.json/0.2/catalog/search?query=…&limit=15&type=tracks. ISRC takes the first. track/get?track_id=…. qbrec: then POST dynamic/suggest, limit 50. | qobuz/M.getSearch, getTrackByISRC, getRecommendations | JAR qb-find, qb-rec and qb-isrc |
| LS-092 | Lists | album/get limit 500, playlist/get limit 1000 extra=tracks, offset=0. artist/page, top_tracks. | qobuz/M.getAlbum, getPlaylist, getArtist | JAR qb-list, qb-album and qb-artist |
| LS-093 | Playback | track/getFileUrl, format_id=5, intent=stream, request_ts and request_sig with appSecret. `Failed to get track media URI` or `Premium account required to play the whole track` if sample. | qobuz/T.getTrackMediaURI | JAR Playback, play-qb excluding signature and timestamp |
| LS-100 | flowery-tts | ftts://, decoded authority, maximum 2048 UTF-16 units. `Character limit per request exceeded`. Author flowery-tts, unknown length, URI null, full identifier. | flowerytts/M.loadItem | JAR tts and tts-null |
| LS-101 | Playback | `Default voice must be set`. api.flowery.pw/v1/tts?text=… then voice, translate false, silence 0 (0 to 10000), speed 1.0 (0.5 to 10), audio_format mp3. Track parameters take priority. ogg_opus, ogg_vorbis, wav, flac, aac or `Invalid audio format`. | flowerytts/M, T.process, C/FloweryTTSConfig | JAR Playback, play-tts and public trial |
| LS-110 | ytdlp | youtube source. http(s)://[www., m., music.]youtube.com/ or [www.]youtu.be/. ytsearch: becomes ytsearchN: with searchLimit 10. path given by the operator. | ytdlp/M.loadItem, C/YtdlpConfig | JAR dl and dl-find |
| LS-111 | Loading | customLoadArgs otherwise -q --no-warnings --flat-playlist --skip-download -J. --playlist-items 1:N if list=, playlistLoadLimit 1000 or mixPlaylistLoadLimit 25 for list=RD. | ytdlp/M.getItem | JAR dl-list and program unit |
| LS-112 | Result | video uses webpage_url, playlist keeps ie_key YouTube and url. youtube:search gives a search. Integer duration × 1000, is_live, thumbnail. | ytdlp/M.parseVideo, parsePlaylist | JAR dl, dl-list and dl-find |
| LS-113 | Playback | customPlaybackArgs otherwise -q --no-warnings -f bestaudio -J then URI. WebM or MP4. `YouTube WebM streams are currently not supported.` when live. Failure `Failed to retrieve item, error: …`, output masked in native. | ytdlp/T, M.getProcessJsonOutput | JAR Playback, play-dl and program unit |
| LS-114 | Ranges | If the URL does not contain rn=, add range=start-end to the GET request. End equal to the smaller of start + 11862014 and the known size. Inclusive range. | ytdlp/YoutubePersistentHttpStream | JAR Playback, first range. Rust play-ranges, junction and rewind |

## Work package 11a interfaces

| ID | Function | Reference behavior | Source | Evidence |
|---|---|---|---|---|
| LS-120 | Extended search | Spotify search by types, Apple search/suggestions, Deezer search/autocomplete, Yandex search, VK searchAlbums, searchArtists, searchPlaylists. JioSaavn returns null. | P.configure(SearchManager), M.loadSearch | JAR Extensions, type track |
| LS-121 | YouTube | ytsearch: and ytmsearch:, countryCode US, language en. `Youtube LavaSearch requires the new Youtube Source plugin to be enabled.` | youtube/YoutubeSourceManager.kt, P | JAR Extensions, texts |
| LS-122 | Lyrics | Spotify color-lyrics/v2/track, Deezer GET song.getLyrics with sng_id and api_version=1.0, Yandex tracks/id/lyrics, VK audio.getLyrics and YouTube Music. | JAR 4.8.3, M.loadLyrics, LavaSrcLyricsRegistrar | JAR Extensions except Yandex |
| LS-123 | LRCLIB | lrclib.net/api/search with track_name and artist_name. First result, plainLyrics and syncedLyrics. | lrclib/LrcLibLyricsManager | JAR Extensions |
| LS-124 | YouTube text | GET suggestqueries-clients6.youtube.com/complete/search with client=youtube, q, gl and hl. Keep alphanumeric suggestions, spaces and underscores. | youtube/YoutubeSourceManager.requestYoutubeAutoComplete | JAR Extensions |
| LS-125 | YouTube Music | POST music.youtube.com/youtubei/v1/music/get_search_suggestions?prettyPrint=false, client WEB_REMIX 1.20230102.01.00. Concatenate the runs. The first thumbnail illustrates the track of duration -1 or the empty album, artist or playlist list. | youtube/innertube/client.kt and requests.kt, YoutubeSourceManager | JAR Extensions for the texts |
| LS-126 | Lyrics search | For Spotify and Deezer, the source identifier, otherwise ISRC search, otherwise title and author, first result. Deezer uses LyricFind and the durations, Spotify providerDisplayName or MusixMatch and the start times. | spotify/M and deezer/M.loadLyrics, getLyrics | JAR Extensions, direct identifier |
| LS-127 | YouTube Music lyrics | YouTube video or search for the ISRC, failing that title - author. POST search, next then browse, client ANDROID_MUSIC 7.11.50. The region is in hl for search. Description and footer, or timedLyricsData. | youtube/innertube/client.kt, JAR 4.8.3 | JAR Extensions, ISRC and plain text |
| LS-128 | VK lyrics | For a VK track, audio.getLyrics with audio_id. The JAR's guard returns null even when response.lyrics exists. | vkmusic/M.loadLyrics | JAR Extensions |
| LS-129 | Yandex lyrics | For a Yandex track, GET tracks/id/lyrics with format=LRC, timeStamp and sign. downloadUrl link, major.name, timestamp to the hundredth and duration up to the next line or the end of the track. | yandexmusic/M.findLyrics, parseLyrics | source, LRC parsing in unit test without private signature |
| LS-130 | LRCLIB times | [minutes:seconds] in truncated milliseconds, text trimmed of surrounding blanks, duration null. Ignore lines without a time prefix. | lrclib/LrcLibLyricsManager.searchLyrics | JAR Extensions |

## Work package 11b choices

- The absence of an extension in an old message is preserved on re-encoding. For yt-dlp, the
  `youtube` source inserts six null bytes. The `Sources` decoder restores these bytes and the position
  without changing the common YouTube codec.
- The provider is chosen at opening, under the same stop as playback. Results
  likely to start a mirror search again are ignored, including indirect loops.
  The playback search queue is separate from that of REST loads.
- The Deezer and JioSaavn decryption keys are ignored with a warning. Full
  tracks go through the providers. Yandex follows this path if the MP3 response delivers
  no URL in the clear. Signed stream URLs are not part of the durable metadata.
- The yt-dlp executable and arguments belong to the startup configuration. The three
  limits remain modifiable by PATCH. A process error masks output and arguments.
- The partial parity cases, the required identifiers and the public trials are detailed
  [in the report](../../crates/sources/reference/lavasrc/README.md).
