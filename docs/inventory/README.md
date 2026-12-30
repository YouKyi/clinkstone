# Inventory

Everything Lavalink 4.3.0 does with our additions, one row per behavior. A row is done when its evidence passes.

| File | Content |
|---|---|
| `10-server.md` | API, sessions, events, configuration, metrics |
| `20-media-and-player.md` | containers, codecs, playlists, player |
| `30-sources.md` | sources, encoded track format, network, IP address rotation |
| `40-voice.md` | voice gateway, UDP, DAVE |
| `50-youtube.md` | YouTube plugin |
| `60-filters.md` | audio filters |
| `70-additions.md` | our additions and what a bot expects |
| `80-plugins.md` | plugin API |
| [`81-known-plugins.md`](81-known-plugins.md) | LavaSearch, LavaLyrics, SponsorBlock and LavaDSPX |

Columns: **ID**, **Function**, **Exact behavior**, **Source** (file in `.refs/`, or "observed"), **Evidence**.

| Evidence | What it compares |
|---|---|
| `rest-diff` | the HTTP response of both servers |
| `ws-diff` | the WebSocket messages of both servers |
| `voice-diff` | what the fake Discord receives from both servers |
| `pcm-diff` | the sound decoded by both |
| `replay` | the result for the same recorded site responses |
| `unit` | a computation, with values taken from the reference |
| `live` | a trial on the real service, run by hand |

When the code and the observed server contradict each other, the observation wins.

## Reading the codes

Identifiers such as `YT-250` or `DAVE-018` designate a row of these tables. The code and tests reuse them. Gaps in the numbering are removed rows. "Work package 20" designates a [build step](../design.md#work-packages) of the project.

`.refs/` is a local directory, not published. It contains the sources of the cited projects, at the versions stated at the top of each file.
