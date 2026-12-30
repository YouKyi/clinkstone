# Final measurements against Lavalink 4.3.0

On December 29, 2026, on an x86-64 server shared with other services (Xeon Gold 6154, 12 cores). Image of December 29 and official image pinned by digest. One core and 768 MiB per server, two cores for the voice client, one for the fake site. Common slice of 3.5 cores and 6 GiB, weight 20. Java with `-Xmx384m`.

`tools/measure --allow-host-containers --prepared --phase full --side reference --side rust`, in a copy that places the server on core 8 and adapts the noise tolerance to 12 cores. A trial is redone if foreign activity exceeds 6% of the server's core or three cores on the machine. 15 s of measurement per case, after warm-up.

**Three runs for Java, two for Rust.** The third Rust run did not start, for lack of quiet during warm-up. Median, range in brackets. The deficit counts the 20 ms frames missing at each run, out of 50 per second per voice. No packet lost. The only silences, 185 frames in AAC at the third Java run.

| Case                          |          Java CPU % | Java MiB |     Java deficit |          Rust CPU % | Rust MiB | Rust deficit |
| ----------------------------- | ------------------: | -------: | ---------------: | ------------------: | -------: | -----------: |
| Idle                          |    0.16 [0.13–2.33] |    236.8 |                – |    0.00 [0.00–0.01] |      2.1 |            – |
| 1 Opus voice                  |    2.72 [2.33–3.37] |    255.9 |            0/0/0 |    0.80 [0.79–0.82] |      3.3 |          0/0 |
| 25 Opus voices                | 16.88 [14.06–16.99] |    274.2 |            0/0/0 |    4.63 [4.55–4.70] |     32.6 |          0/0 |
| 25 Opus voices and 20 loads/s | 23.22 [23.03–35.63] |    329.8 |            0/0/0 |    7.06 [6.90–7.21] |     32.6 |          0/0 |
| 25 voices with volume         | 58.11 [56.31–86.84] |    294.4 |         0/2917/0 | 37.09 [36.76–37.43] |     35.4 |          0/0 |
| 25 MP3 voices                 | 54.32 [51.69–54.42] |    296.4 |            0/0/0 | 35.07 [34.61–35.53] |     37.3 |          0/0 |
| 25 AAC voices                 | 73.57 [68.75–78.67] |    303.1 |          0/0/225 | 32.14 [31.49–32.80] |     38.7 |          0/0 |
| 25 voices, three filters      | 86.07 [82.44–87.55] |    325.1 |      125/375/352 | 47.89 [47.34–48.45] |     35.2 |          0/0 |
| 100 Opus voices               | 44.26 [38.37–45.81] |    387.3 |            0/0/0 | 16.17 [15.94–16.41] |    130.7 |          0/0 |
| 300 Opus voices               | 94.06 [93.77–95.63] |    556.1 | 12074/8651/11598 | 47.02 [46.37–47.66] |    393.5 |          0/0 |

At idle, all trials are kept (13 for Java, 9 for Rust), because an idle core almost always exceeds the noise threshold. CPU comes from the server's control group, without foreign activity.

| Delay (median, ms)     |  Java | Rust |
| ---------------------- | ----: | ---: |
| First sound            |  43.6 | 34.3 |
| First sound in WAV     |  60.4 | 25.6 |
| Chaining by the client | 120.0 | 20.1 |
| Seek in the track      | 439.8 | 39.9 |
| Resume after pause     |   8.1 |  1.5 |

| API (calls per second, median) | Java | Rust |
| ------------------------------ | ---: | ---: |
| Decoding, new connections      |  244 | 1889 |
| Decoding, kept connections     |  734 | 3014 |
| Loading, new connections       |  268 |  677 |
| Loading, kept connections      |  516 |  716 |
| Volume, new connections        | 1598 | 2373 |
| Volume, kept connections       | 2954 | 4348 |

Startup, container creation excluded: 17.8, 17.4, 17.1 s for Java, 0.35, 0.35, 0.39 s for Rust.

## Number of MP3 voices on one core

| Run | MP3 voices | Java CPU % | Java deficit | Rust CPU % | Rust deficit |
| --- | ---------: | ---------: | -----------: | ---------: | -----------: |
| 1   |         10 |      23.42 |            0 |          – |            – |
| 1   |         15 |      37.07 |            0 |          – |            – |
| 1   |         20 |      42.56 |            0 |          – |            – |
| 1   |         25 |      49.82 |           27 |      33.94 |            0 |
| 1   |         40 |          – |            – |      53.50 |            0 |
| 1   |         55 |          – |            – |      73.69 |            0 |
| 1   |         60 |          – |            – |      78.85 |            0 |
| 1   |         65 |          – |            – |      96.53 |         3610 |
| 1   |         70 |          – |            – |      92.43 |           86 |
| 2   |         25 |          – |            – |      33.49 |            0 |
| 2   |         40 |          – |            – |      54.03 |            0 |
| 2   |         55 |          – |            – |      73.15 |            0 |
| 2   |         70 |          – |            – |      91.69 |            0 |

Rust holds 60 voices at the first run and 70 at the second. Java loses 27 frames from 25 voices at the first run, with no loss at 20. In the previous series, it held 25 voices three times out of three. The second run stopped before Java, when the safeguard detected a processor wait of 33% in the other services.

## Limits

- The AAC and filter thresholds, and the other MP3 runs, were not measured. Campaign stopped deliberately, the machine being busy.
- At the second run with volume, Java rises to 86.84% and loses 2,917 frames, versus 0 at the other two. Cause unknown, maybe the neighboring load.
- For the measurements above, voice and sites simulated on internal networks. The real trial is described below.
- An earlier trial, on another machine and with older code, gave Java the advantage on the number of MP3 voices. It does not show up here. The difference is not attributed.

## First trial on a real Discord

On December 29, 2026 around 19:30 UTC, same machine and same image, with `discord.js` 14.29.0, Shoukaku 4.3.0 and a test bot. A single voice channel, one listener, a few minutes.

- YouTube titles started in 1,115 ms and 429 ms, search included.
- Playback, volume at 40 then 100, seek to 1:00, bass boost, speed 1.25, back to no filter, pause and resume: sound judged perfect by ear.
- Over the last recorded minute: 2,993 frames sent, 7 nulled, deficit 0. The 7 nulled frames (140 ms) are not attributed. The pause, done just before the end, is probably not in this record.
- Announced voice latency of 15 ms. No error in the server log.

A radio by its name (`radiosearch:`) then ran for 45 minutes in the same channel. Container memory from 3.5 to 3.8 MiB between the 14th and 45th minute, 2.6% of a core, no error in the log, no restart. Kept connections to the station's various addresses were piling up, ten at the end. They are now closed after 30 s unused: three connections after 10 minutes during the next trial. Shortly after the 45th minute, playback stopped with reason `cleanup`. Lavalink 4.3.0 does the same when the bot is left alone in the channel (DAVE-049). A second trial, by leaving the channel, confirmed it.

Two deliberate differences were then tried on FIP, the same evening:

- **Empty channel.** Bot alone for 2 min 11 s: the position advances, no packet is sent, no `cleanup`, and the sound comes back with the listener.
- **Paused radio.** Resumed after a 4 min 32 s pause, bot alone in the channel: the radio restarts without error or end event, and the listener reported nothing abnormal.

Still to be seen for real: playback of several hours, several channels at once, a channel change, a Discord outage and SoundCloud by ear.

[Protocol](../measurements.md#protocol) and [raw data](final/).
