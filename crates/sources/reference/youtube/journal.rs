use crate::http::journal::Journal;

impl Journal {
    pub fn check(&self) {
        let log = self.0.lock().expect("journal");
        for private in [
            "visitor-fake",
            "pot-fake",
            "access-fake",
            "refresh-fake",
            "per-track",
            "device-fake",
            "example.invalid",
            "rr.googlevideo.com",
        ] {
            assert!(!log.contains(private), "private data in an event");
        }
        for expected in [
            "WARN dev.lavalink.youtube.plugin.ClientProvider Failed to resolve unknown into a Client",
            "WARN dev.lavalink.youtube.plugin.YoutubePluginLoader No YouTube client can play direct URLs.",
            "WARN dev.lavalink.youtube.plugin.YoutubePluginLoader Ignoring plugins.youtube.remoteCipher.url",
            "tv.clientId and tv.clientSecret in oauth.json",
            "vr.clientId and vr.clientSecret in oauth.json",
            "WARN dev.lavalink.youtube.clients.Android ANDROID is broken",
            "INFO dev.lavalink.youtube.plugin.YoutubePluginLoader YouTube source initialised with clients: TVHTML5_SIMPLY, MWEB, WEB, ANDROID_VR, WEB_EMBEDDED_PLAYER, IOS, ANDROID_MUSIC, ANDROID",
            "INFO dev.lavalink.youtube.http.YoutubeAccessTokenTracker Updating YouTube visitor id succeeded, new one is <redacted>",
            "INFO dev.lavalink.youtube.http.YoutubeOauth2Handler OAUTH INTEGRATION (TV): To give youtube-source access to your account, go to https://www.youtube.com/activate and enter code user-fake",
            "INFO dev.lavalink.youtube.http.YoutubeOauth2Handler OAUTH INTEGRATION (TV): Token retrieved successfully.",
            "INFO dev.lavalink.youtube.http.YoutubeOauth2Handler YouTube access token refreshed successfully",
            "ERROR dev.lavalink.youtube.http.YoutubeOauth2Handler OAUTH INTEGRATION (VR): The device token has expired.",
            "ERROR dev.lavalink.youtube.http.YoutubeOauth2Handler OAUTH INTEGRATION (VR): Account linking was denied.",
            "ERROR dev.lavalink.youtube.http.YoutubeOauth2Handler Unhandled OAuth2 error: <redacted>",
        ] {
            assert!(log.contains(expected), "event missing {expected}");
        }
        assert_eq!(
            log.matches("!!! DO NOT AUTHORISE WITH YOUR MAIN ACCOUNT, USE A BURNER !!!")
                .count(),
            8
        );
    }
}
