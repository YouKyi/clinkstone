// Dashboard of the development stack. It drives the servers like a bot would, measures them every second and serves the page.
import { createServer } from "node:http"
import { closeSync, openSync, readFileSync, readSync, fstatSync } from "node:fs"
import { networkInterfaces } from "node:os"
import { Worker } from "node:worker_threads"
import { Discord } from "./discord.mjs"
import { differences, Lavalink, masked, parseMetrics } from "./lavalink.mjs"
import { Call, gateway } from "./voice.mjs"

const KEEP = 900 // seconds of history
const SOURCES = { yt: "ytsearch:", sc: "scsearch:", radio: "radiosearch:" }
const FILTERS = {
    none: {},
    bass: { equalizer: [0.2, 0.15, 0.1, 0.05].map((gain, band) => ({ band, gain })) },
    nightcore: { timescale: { speed: 1.2, pitch: 1.2, rate: 1 } },
    "8d": { rotation: { rotationHz: 0.2 } },
    karaoke: { karaoke: { level: 1, monoLevel: 1, filterBand: 220, filterWidth: 100 } }
}
const HELP = [
    ["play <title or link>", "Plays the first result, from YouTube unless it is a link"],
    ["sc <title>", "Same, from SoundCloud"],
    ["radio <name>", "Same, from the web radios"],
    ["tone", "Plays one minute of test notes, without Internet"],
    ["pause", "Pauses"],
    ["resume", "Resumes"],
    ["stop", "Stops the track"],
    ["seek <seconds>", "Moves in the track"],
    ["volume <0-1000>", "Sets the volume, 100 is neutral"],
    [`filter <${Object.keys(FILTERS).join("|")}>`, "Applies one filter"],
    ["on <server|both>", "Chooses the server that receives the commands, the music follows"],
    ["api <METHOD> <path> [json]", "Sends a raw request, {player} stands for the path of the player"],
    ["compare <path>", "Sends the same GET to both servers and lists what differs"],
    ["status [seconds]", "Players, measures of the last seconds (60) and last events"],
    ["logs [level] [server] [text]", "Last 50 log lines from this level, with this text"],
    ["metrics [text]", "Prometheus metrics whose name contains this text"],
    ["help", "Shows this list"]
]

const password = process.env.LAVALINK_SERVER_PASSWORD
const discordToken = process.env.DISCORD_TOKEN
// A server of this stack is only a name. One that runs elsewhere is name=host:port.
const nodes = new Map(
    process.env.SERVERS.trim()
        .split(/\s+/)
        .map((item) => {
            const [name, host = `${name}:2333`] = item.split("=")
            return [name, new Lavalink(name, host, password)]
        })
)
const calls = new Map()
const state = Object.fromEntries([...nodes.keys()].map((name) => [name, { online: false }]))
const points = [],
    logs = [],
    events = [],
    pages = new Set()
let target = "clinkstone",
    guild = "444444444444444444",
    filter = "none",
    voice = null,
    discord = null,
    number = 0

const sleep = (ms) => new Promise((done) => setTimeout(done, ms))
const keep = (list, item, max) => {
    list.push(item)
    if (list.length > max) list.shift()
}
const push = (type, data) => {
    const text = `event: ${type}\ndata: ${JSON.stringify(data)}\n\n`
    for (const page of pages)
        if (page.writableLength > 1 << 22) page.destroy()
        else page.write(text)
}
const note = (server, title, detail = "", tone = "") => {
    const event = { id: ++number, t: Date.now(), server, title, detail, tone }
    keep(events, event, 200)
    push("event", event)
}

// ---------- players

const chosen = () => (target === "both" ? [...nodes.values()] : [nodes.get(target)])
class Refused extends Error {}
const refuse = (text) => {
    throw new Refused(text)
}

async function patch(node, body) {
    // Just after a restart, the server is ready before the dashboard is connected to it.
    for (let i = 0; i < 25 && !node.session; i++) await sleep(200)
    if (!node.session) refuse(`${node.name} is not connected yet.`)
    const r = await node.rest("PATCH", node.player(guild), body)
    if (r.status !== 200) refuse(`${node.name}: ${r.status} ${r.body?.message ?? ""}`)
    return r.body
}
/** A server joins the voice channel at its first command, and again after a restart. */
async function join(node) {
    if (discordToken) {
        if (!voice) refuse("The bot is not in a voice channel yet.")
    }
    const { token, endpoint, sessionId, channelId } = voice ?? {
        token: node.name,
        endpoint: "voice.test:8443",
        sessionId: "dev",
        channelId: "333333333333333333"
    }
    const key = `${node.session} ${token} ${sessionId}`
    if (node.joined === key) return
    await patch(node, { voice: { token, endpoint, sessionId, channelId } })
    node.joined = key
}
async function search(source, query) {
    // A plugin of plugins/ has its own search prefix.
    const identifier =
        /^(https?:\/\/|\/|[a-z0-9_-]+search:)/.test(query) || !SOURCES[source] ? query : SOURCES[source] + query
    const [node] = chosen()
    const r = await node.rest("GET", `/v4/loadtracks?identifier=${encodeURIComponent(identifier)}`)
    if (r.status !== 200) refuse(`${node.name}: ${r.status} ${r.body?.message ?? ""}`)
    const { loadType, data } = r.body
    if (loadType === "error") refuse(data.message + (data.reason ? ` Reason: ${data.reason}.` : ""))
    return { track: [data], search: data, playlist: data?.tracks }[loadType] ?? []
}
let moving = false
/** The music goes on where it was, with its volume, filters and pause. A server that is down must not prevent leaving it. */
async function move(q) {
    const old = chosen(),
        [from] = old
    const player = from.joined ? (await from.rest("GET", from.player(guild)).catch(() => null))?.body : null
    target = q
    const now = chosen()
    for (const node of old)
        if (!now.includes(node) && node.joined) {
            await node.rest("DELETE", node.player(guild)).catch(() => {})
            node.joined = null
        }
    if (discord) {
        voice = null
        discord.rejoin()
    }
    if (!player?.state) return `Commands go to ${q}.`
    const {
        track,
        volume,
        paused,
        filters,
        state: { position }
    } = player
    const body = {
        volume,
        paused,
        filters,
        ...(track && { track: { encoded: track.encoded } }),
        ...(track?.info.isSeekable && { position })
    }
    try {
        for (const node of now)
            if (!old.includes(node)) {
                // The bot leaves the channel and comes back: its new voice joins by itself.
                if (discord) for (let i = 0; i < 50 && !node.joined; i++) await sleep(200)
                await join(node)
                await patch(node, body).catch(async (e) => {
                    // Lavalink has no radio directory, but it can play the address of the station.
                    const same =
                        track?.info.isStream &&
                        (await node.rest("GET", `/v4/loadtracks?identifier=${encodeURIComponent(track.info.uri)}`))
                    if (same?.body?.loadType !== "track") throw e
                    await patch(node, { ...body, track: { encoded: same.body.data.encoded } })
                })
            }
    } catch (e) {
        if (!(e instanceof Refused)) throw e
        return `Commands go to ${q}, without the music. ${e.message}`
    }
    return track
        ? `Commands go to ${q}. ${track.info.title} goes on${track.info.isSeekable ? ` at ${clock(position)}` : ""}.`
        : `Commands go to ${q}.`
}
async function start(encoded) {
    const all = chosen()
    for (const node of all) await join(node)
    await Promise.all(all.map((node) => patch(node, { track: { encoded }, paused: false })))
}
async function first(source, query) {
    if (!query) refuse("What should I play?")
    const [track] = await search(source, query)
    if (!track) refuse("Nothing found.")
    await start(track.encoded)
    return `Playing on ${target}: ${track.info.title} (${track.info.sourceName}, ${track.info.isStream ? "live" : clock(track.info.length)})`
}
const LEVELS = ["trace", "debug", "info", "warn", "error"]
const clock = (ms) => `${Math.floor(ms / 60000)}:${String(Math.floor(ms / 1000) % 60).padStart(2, "0")}`
const each = async (body) => {
    await Promise.all(chosen().map((node) => patch(node, body)))
}
const amount = (text, max) => {
    const n = Number(text)
    if (!text || !(n >= 0 && n <= max)) refuse(`A number from 0 to ${max} is expected.`)
    return n
}
async function raw(node, method, path, body) {
    if (!/^(GET|POST|PATCH|DELETE)$/.test(method)) refuse("GET, POST, PATCH or DELETE is expected.")
    path = path.replace("{player}", node.player(guild))
    if (!/^\/(?!\/)/.test(path)) refuse("The path starts with a single /, for example /v4/info.")
    const r = await node.rest(method, path, body)
    return { server: node.name, status: r.status, ms: r.ms, body: masked(r.body) }
}

const COMMANDS = {
    play: (q) => first("yt", q),
    sc: (q) => first("sc", q),
    radio: (q) => first("radio", q),
    tone: () => first("", "https://voice.test:8443/tone.wav"),
    async load(encoded) {
        await start(encoded)
        return "Playing."
    },
    async pause() {
        await each({ paused: true })
        return "Paused."
    },
    async resume() {
        await each({ paused: false })
        return "Resumed."
    },
    async stop() {
        await each({ track: { encoded: null } })
        return "Stopped."
    },
    async seek(q) {
        const s = amount(q, 1e6)
        await each({ position: Math.round(s * 1000) })
        return `Moved to ${clock(s * 1000)}.`
    },
    async volume(q) {
        const volume = amount(q, 1000)
        await each({ volume })
        return `Volume ${volume}.`
    },
    async filter(q) {
        const filters = Object.hasOwn(FILTERS, q)
            ? FILTERS[q]
            : refuse(`Known filters: ${Object.keys(FILTERS).join(", ")}.`)
        await each({ filters })
        filter = q
        return q === "none" ? "Without filter." : `Filter ${q}.`
    },
    async on(q) {
        if (q !== "both" && !nodes.has(q))
            refuse(
                q === "lavalink"
                    ? "Start the real Lavalink with: tools/dev up --lavalink"
                    : `Known servers: ${[...nodes.keys()].join(", ")}, or both.`
            )
        if (q === "both" && nodes.size < 2) refuse("Start the real Lavalink with: tools/dev up --lavalink")
        if (discord && q === "both") refuse("One bot has one voice: choose clinkstone or lavalink.")
        if (q === target) return `Commands already go to ${q}.`
        if (moving) refuse("Already changing server, wait a moment.")
        moving = true
        try {
            return await move(q)
        } finally {
            moving = false
        }
    },
    async api(q) {
        const [, method, path, json] = /^(\S+)\s+(\S+)\s*([^]*)$/.exec(q) ?? refuse("Example: api GET /v4/info")
        let body
        if (json)
            try {
                body = JSON.parse(json)
            } catch {
                refuse("The body is not valid JSON.")
            }
        const answers = await Promise.all(chosen().map((node) => raw(node, method.toUpperCase(), path, body)))
        return {
            text: answers
                .map((a) => `${a.server}: ${a.status} in ${a.ms} ms\n${JSON.stringify(a.body, null, 2)}`)
                .join("\n\n"),
            answers
        }
    },
    async compare(path) {
        if (nodes.size < 2) refuse("Start the real Lavalink with: tools/dev up --lavalink")
        const answers = await Promise.all([...nodes.values()].map((node) => raw(node, "GET", path)))
        const [a, b] = answers
        const diff = differences({ status: a.status, body: a.body }, { status: b.status, body: b.body })
        const show = (v) => JSON.stringify(v) ?? "(absent)"
        return {
            text: diff.length
                ? diff.map((d) => `${d.path}\n  ${a.server}: ${show(d.a)}\n  ${b.server}: ${show(d.b)}`).join("\n")
                : "Same answer.",
            answers,
            diff
        }
    },
    status(q) {
        const seconds = q ? amount(q, KEEP) : 60,
            recent = points.filter((p) => p.t > Date.now() - seconds * 1000)
        const row = (s, key, label, by = 1) => {
            const v = recent.filter((p) => p.s === s && p[key] !== null).map((p) => p[key] / by),
                show = (x) => String(Math.round(x * 10) / 10).padEnd(8)
            return v.length
                ? `  ${label.padEnd(18)}min ${show(Math.min(...v))}average ${show(v.reduce((a, b) => a + b) / v.length)}max ${show(Math.max(...v))}`.trimEnd()
                : ""
        }
        return [
            `${discord ? "REAL Discord, people may be listening" : "Fake Discord"}. Commands go to ${target}, filter ${filter}. Last ${seconds} s:`,
            ...Object.entries(state).flatMap(([name, s]) => [
                `${name}: ${!s.online ? "offline" : s.track ? `${s.paused ? "paused" : (s.audio ?? "playing")}, ${s.track.title} at ${clock(s.position)}, volume ${s.volume}` : "nothing playing"}`,
                row(name, "packets", "packets/s"),
                row(name, "gap", "worst gap ms"),
                row(name, "cpu", "processor %"),
                row(name, "memory", "memory MiB", 1048576)
            ]),
            "computer:",
            row("computer", "gap", "worst pause ms"),
            "events:",
            ...events
                .slice(-10)
                .map(
                    (e) =>
                        `  ${new Date(e.t).toISOString().slice(11, 19)} ${e.server}: ${e.title}${e.detail && `, ${e.detail}`}`
                )
        ]
            .filter(Boolean)
            .join("\n")
    },
    logs(q) {
        const words = q.split(/\s+/),
            take = (list) => (list.includes(words[0]?.toLowerCase()) ? words.shift().toLowerCase() : null)
        const level = LEVELS.indexOf(take(LEVELS) ?? "trace"),
            server = take([...nodes.keys()]),
            text = words.join(" ").toLowerCase()
        const found = logs.filter(
            (l) =>
                (!server || l.server === server) &&
                (!l.level || LEVELS.indexOf(l.level.toLowerCase()) >= level) &&
                `${l.source} ${l.text}`.toLowerCase().includes(text)
        )
        return (
            found
                .slice(-50)
                .map((l) => `${l.time.slice(11, 23)} ${l.server} ${l.level} ${l.source}: ${l.text}`)
                .join("\n") || "No line."
        )
    },
    metrics(q) {
        const all = Object.entries(state).map(([, s]) => s.metrics ?? {}),
            found = [...new Set(all.flatMap(Object.keys))].filter((n) => n.toLowerCase().includes(q.toLowerCase()))
        return [
            Object.keys(state).join("  "),
            ...found.map((n) => `${n}: ${all.map((m) => m[n] ?? "-").join("  ")}`)
        ].join("\n")
    },
    help: () => HELP.map(([c, text]) => `${c.padEnd(34)}${text}`).join("\n")
}
async function command(line) {
    const [, name, rest] = /^(\S*)\s*([^]*)$/.exec(line.trim())
    try {
        if (!Object.hasOwn(COMMANDS, name)) refuse(`Unknown command: ${name}. Try help.`)
        const out = await COMMANDS[name](rest.trim())
        tick()
        return typeof out === "string" ? { ok: true, text: out } : { ok: true, ...out }
    } catch (e) {
        if (e instanceof Refused) return { ok: false, text: e.message }
        return { ok: false, text: `The server does not answer (${e.cause?.code ?? e.name}).` }
    }
}

// ---------- measures

async function measure(node) {
    const s = { online: false },
        t = Date.now(),
        call = calls.get(node.name)
    const point = { t, s: node.name, packets: null, gap: null, cpu: null, memory: null }
    try {
        const [metrics, stats, player] = await Promise.all([
            node.rest("GET", "/metrics"),
            node.rest("GET", "/v4/stats"),
            node.session && node.joined ? node.rest("GET", node.player(guild, "?diagnostic=true")) : null
        ])
        s.online = stats.status === 200
        s.version = node.version ??= (await node.rest("GET", "/version")).body
        const m = parseMetrics(String(metrics.body))
        s.uptime = stats.body.uptime
        s.players = stats.body.players
        s.memory = point.memory = m.process_resident_memory_bytes ?? null
        const cpu = m.process_cpu_seconds_total
        // The kernel counts by steps of 10 ms: one second alone would only show 0, 1 or 2 %.
        node.cpu = (node.cpu ?? []).filter((old) => old.t > t - 10_500 && old.v <= cpu)
        if (node.cpu.length) point.cpu = ((cpu - node.cpu[0].v) / (t - node.cpu[0].t)) * 1e5
        node.cpu.push({ t, v: cpu })
        s.metrics = m
        if (player?.status === 200) {
            const p = player.body,
                d = p.diagnostic
            Object.assign(s, {
                track: p.track?.info ?? null,
                position: p.state.position,
                ping: p.state.ping,
                connected: p.state.connected,
                paused: p.paused,
                volume: p.volume,
                filters: Object.keys(p.filters ?? {}).filter((k) => k !== "pluginFilters" && p.filters[k] !== null),
                audio: d?.audio,
                stage: d?.voice.stage
            })
            if (discordToken) node.sent = d?.sent.packets
        } else if (player?.status === 404) node.joined = null
    } catch {
        s.online = false
    }
    const sent = discordToken ? node.sent : call.totals.packets
    if (node.last?.sent <= sent) point.packets = ((sent - node.last.sent) / (t - node.last.t)) * 1000
    node.last = { t, sent }
    if (!discordToken) {
        const worst = call.takeWorst()
        if (worst) point.gap = worst
        s.voice = { ...call.totals }
    }
    state[node.name] = s
    keep(points, point, KEEP * (nodes.size + 1))
    return point
}
// A witness with nothing else to do than wake up every 20 ms: when it is late too, the computer is at fault, not the server.
const late = new Int32Array(new SharedArrayBuffer(4))
new Worker(
    `const { workerData: late } = require("node:worker_threads")
let last = performance.now()
setInterval(() => {
    const now = performance.now(), gap = Math.round((now - last) * 10)
    last = now
    if (gap > Atomics.load(late, 0)) Atomics.store(late, 0, gap)
}, 20)`,
    { eval: true, workerData: late }
)
let busy = false
async function tick() {
    if (busy) return
    busy = true
    const pause = { t: Date.now(), s: "computer", gap: Atomics.exchange(late, 0, 0) / 10 || null }
    keep(points, pause, KEEP * (nodes.size + 1))
    if (pause.gap > 60)
        note(
            "computer",
            "This computer froze",
            `for ${Math.round(pause.gap)} ms: a cut in the sound at this moment does not come from the server`,
            "risk"
        )
    const fresh = [pause, ...(await Promise.all([...nodes.values()].map(measure)))]
    push("tick", { points: fresh, state, target, filter })
    busy = false
}

// ---------- server logs

const LINE = /^(\S+)\s+(TRACE|DEBUG|INFO|WARN|ERROR)\s+\d+ --- \[[^\]]*\] \[\s*([^\]]*)\]\s+(\S+)\s+: ([^]*)$/
async function follow(name) {
    const file = `/logs/${name}.log`
    const buffer = Buffer.alloc(1 << 16)
    let at = 0,
        rest = ""
    for (; ; await sleep(500)) {
        let fd
        try {
            fd = openSync(file)
        } catch {
            continue
        }
        try {
            const { size } = fstatSync(fd)
            if (size < at) at = 0
            // Only the end of an old file matters.
            if (size - at > 1 << 20) at = size - (1 << 20)
            while (at < size) {
                const n = readSync(fd, buffer, 0, buffer.length, at)
                if (!n) break
                at += n
                const lines = (rest + buffer.toString("utf8", 0, n)).split("\n")
                rest = lines.pop().slice(0, 1 << 16)
                const fresh = []
                for (const line of lines)
                    if (line) {
                        const m = LINE.exec(line),
                            last = fresh.at(-1)
                        // The lines of a stack trace belong to the message above them.
                        if (!m && last) last.text = `${last.text}\n${line}`.slice(0, 8000)
                        else
                            fresh.push({
                                id: ++number,
                                server: name,
                                time: m?.[1] ?? "",
                                level: m?.[2] ?? "",
                                source: m?.[4] ?? "",
                                text: (m?.[5] ?? line).slice(0, 8000)
                            })
                    }
                for (const log of fresh) {
                    keep(logs, log, 1000)
                    push("log", log)
                }
            }
        } finally {
            closeSync(fd)
        }
    }
}

// ---------- page

const page = (path) => readFileSync(new URL(`./page/${path}`, import.meta.url))
const FILES = {
    "/": ["index.html", "text/html"],
    "/app.js": ["app.js", "text/javascript"],
    "/charts.js": ["charts.js", "text/javascript"],
    "/ui.css": ["ui.css", "text/css"],
    "/app.css": ["app.css", "text/css"]
}
const web = createServer(async (req, res) => {
    // The stack listens on this machine only. These two checks also keep other websites open in the browser away.
    const host = req.headers.host?.replace(/:\d+$/, "")
    const site = req.headers["sec-fetch-site"]
    const mine = ["127.0.0.1", "localhost"],
        origin = req.headers.origin
    if (
        !mine.includes(host) ||
        (site && site !== "same-origin" && site !== "none") ||
        (origin && !mine.includes(URL.parse(origin)?.hostname))
    )
        return res.writeHead(403).end()
    const url = new URL(req.url, "http://localhost")
    const json = (status, body) =>
        res
            .writeHead(status, { "Content-Type": "application/json", "Cache-Control": "no-store" })
            .end(JSON.stringify(body))
    if (req.method === "POST") {
        if (url.pathname !== "/api/command" || req.headers["content-type"] !== "application/json")
            return res.writeHead(404).end()
        let text = ""
        for await (const chunk of req) if ((text += chunk).length > 1 << 16) return res.writeHead(413).end()
        let line
        try {
            ;({ line } = JSON.parse(text))
        } catch {
            /* refused below */
        }
        return typeof line === "string"
            ? json(200, await command(line))
            : json(400, { ok: false, text: "A line is expected." })
    }
    if (req.method !== "GET") return res.writeHead(405).end()
    if (FILES[url.pathname]) {
        const [file, type] = FILES[url.pathname]
        // Read each time: edit the page, reload the browser.
        return res
            .writeHead(200, {
                "Content-Type": `${type}; charset=utf-8`,
                "Cache-Control": "no-store",
                "X-Content-Type-Options": "nosniff",
                "Content-Security-Policy":
                    "default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'; media-src 'self'; img-src data:; base-uri 'none'; form-action 'none'; frame-ancestors 'none'"
            })
            .end(page(file))
    }
    if (url.pathname === "/api/stream") {
        res.writeHead(200, { "Content-Type": "text/event-stream", "Cache-Control": "no-store" })
        res.write(
            `event: hello\ndata: ${JSON.stringify({ servers: [...nodes.keys()], discord: Boolean(discordToken), help: HELP, filters: Object.keys(FILTERS), target, filter, state, points, logs, events })}\n\n`
        )
        pages.add(res)
        return res.on("close", () => pages.delete(res))
    }
    if (url.pathname === "/api/search") {
        try {
            const tracks = await search(url.searchParams.get("source"), url.searchParams.get("q") ?? "")
            return json(200, {
                ok: true,
                tracks: tracks.slice(0, 25).map(({ encoded, info }) => ({
                    encoded,
                    title: info.title,
                    author: info.author,
                    length: info.length,
                    live: info.isStream,
                    source: info.sourceName
                }))
            })
        } catch (e) {
            return json(200, { ok: false, text: e instanceof Refused ? e.message : "The server does not answer." })
        }
    }
    const call = url.pathname === "/api/listen" && calls.get(url.searchParams.get("server"))
    if (call) {
        res.writeHead(200, { "Content-Type": "audio/ogg; codecs=opus", "Cache-Control": "no-store" })
        return call.listen(res)
    }
    res.writeHead(404).end()
})

// ---------- start

const ip = Object.values(networkInterfaces())
    .flat()
    .find((a) => a.family === "IPv4" && !a.internal).address
for (const node of nodes.values()) {
    calls.set(node.name, new Call(ip))
    node.on("ready", () => {
        node.joined = node.cpu = node.version = null
        note(node.name, "Server connected", "", "verified")
    })
    node.on("down", () => note(node.name, "Server disconnected", "", "risk"))
    node.on("event", (e) => {
        const what = e.track?.info.title ?? ""
        const [title, detail, tone] = {
            TrackStartEvent: ["Track started", what, "verified"],
            TrackEndEvent: ["Track ended", `${what}, ${e.reason}`, e.reason === "loadFailed" ? "risk" : ""],
            TrackExceptionEvent: ["Track failed", e.exception?.message ?? what, "risk"],
            TrackStuckEvent: ["Track stuck", `${what}, ${e.thresholdMs} ms without sound`, "risk"],
            WebSocketClosedEvent: ["Voice closed", `code ${e.code} ${e.reason ?? ""}`, e.code === 1000 ? "" : "risk"]
        }[e.type] ?? [e.type, what, ""]
        note(node.name, title, detail, tone)
    })
    follow(node.name)
}
let known = false
if (discordToken)
    discord = new Discord(discordToken, {
        // The voice of a bot only opens with its own identifier.
        onUser: (user) => {
            if (!known) for (const node of nodes.values()) node.connect(user)
            known = true
        },
        onVoice: (v) => {
            voice = v
            guild = v.guild
            const node = nodes.get(target)
            node.joined = null
            if (node.session) join(node).catch((e) => note(node.name, "Voice refused", e.message, "risk"))
        },
        say: (text) => {
            console.log(text)
            note("discord", text)
        }
    })
else for (const node of nodes.values()) node.connect("111111111111111111")
gateway({ key: readFileSync("/tls/voice.key"), cert: readFileSync("/tls/voice.crt"), calls }).listen(8443)
web.listen(8088)
setInterval(tick, 1000)
process.on("SIGTERM", () => process.exit(0))
