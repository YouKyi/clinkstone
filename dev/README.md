# Development stack

The server built from your sources, a fake Discord voice server and a dashboard. Docker is enough: no Discord account, no Rust, no Node.js.

```sh
tools/dev up      # the first time, it compiles everything
tools/dev tone    # one minute of test notes, without Internet
```

Open <http://127.0.0.1:8088> and press **Listen**: you hear what the server sends to the voice channel.

| Command                      | Effect                                                                                                                                                  |
| ---------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `tools/dev restart`          | rebuilds your sources and restarts the server only                                                                                                      |
| `tools/dev plugin audiomack` | builds one [native plugin](../docs/native-plugins.md), checks it and loads it alone in the server. Add a link or a search to try it before it is loaded |
| `tools/dev up --lavalink`    | adds the real Lavalink 4.3.0, driven and measured next to yours                                                                                         |
| `tools/dev up --discord`     | uses a real test bot instead of the fake Discord                                                                                                        |
| `tools/dev follow`           | follows the raw logs                                                                                                                                    |
| `tools/dev test`             | checks the code of the dashboard                                                                                                                        |
| `tools/dev down`             | removes the containers, the logs and the certificates                                                                                                   |

## Drive it

The same commands work after `tools/dev` and in the dashboard with ⌘K or Ctrl+K. `tools/dev help` lists them all.

```sh
tools/dev play clair de lune
tools/dev radio fip
tools/dev seek 60
tools/dev filter nightcore
tools/dev status 30               # players, measures of the last 30 seconds, events
tools/dev logs warn youtube       # last lines from this level, with this text
tools/dev api GET /v4/stats
tools/dev api PATCH '{player}' '{"volume": 50}'
tools/dev on both                 # with --lavalink, the music goes on where it was
tools/dev compare '{player}'      # what differs between the two answers
```

## Read it

| View     | Content                                                                                 |
| -------- | --------------------------------------------------------------------------------------- |
| Overview | player, events, packets per second, worst gap between two packets, processor and memory |
| API      | any request, and the differences with the real Lavalink                                 |
| Logs     | both servers, filtered by level, server and text                                        |
| Metrics  | everything the servers give to Prometheus                                               |

- 50 packets per second is perfect sound: one packet carries 20 ms.
- The gap is measured on arrival. A witness that only sleeps shows the pauses of your computer: when it jumps with the server, the computer was busy and the server is not at fault.
- The processor and memory figures leave out the separate process that reads protected YouTube addresses.
- These figures help you while you work. To publish a measure, use [the benches](../crates/bench/README.md).

## With a coding agent

The skill [clinkstone-dev](../.agents/skills/clinkstone-dev/SKILL.md) teaches an agent to rebuild, play, measure and compare with these same commands.

## With a real Discord

1. Create a test bot, invite it on **one** server of yours: it refuses to run on several.
2. Write its token in `dev/.env`, after `DISCORD_TOKEN=`. Git ignores this file.
3. Run `tools/dev up --discord` and enter a voice channel: the bot follows you.

To play from another machine, start a Clinkstone there with the password of `dev/.env` and add its address to this file, for example `LVRS_DEV_REMOTE=cloud=10.0.0.2:2333`. The dashboard then offers it next to the others. The password travels in clear: use a VPN. Its logs stay on that machine.

The arrival gaps and the **Listen** button need the fake Discord. End-to-end encryption (DAVE) only runs with the real one.

## How it is made

- `compose.yml`: a private network, limits on processor and memory, ports on `127.0.0.1` only. The ports and the password of the servers are in `dev/.env`.
- `dashboard/voice.mjs`: the fake Discord. `dashboard/main.mjs`: commands and measures. `dashboard/page/`: the page. There is no dependency and no build step: edit the page and reload, or run `docker restart lvrs-dev-dashboard-1` for the rest.
- `application.yml`: settings shared by both servers. Run `tools/dev restart` after a change.
- `config/application.yml`: your own settings, added to the previous ones for your server only. Git ignores this folder: put here the key a plugin needs, under `plugins.<name>`.
