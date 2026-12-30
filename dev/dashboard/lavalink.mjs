// One Lavalink server: its WebSocket session and its REST API.
import { EventEmitter } from "node:events"

export class Lavalink extends EventEmitter {
    constructor(name, host, password) {
        super()
        Object.assign(this, { name, host, session: null })
        this.headers = { Authorization: password }
    }
    connect(user) {
        const ws = new WebSocket(`ws://${this.host}/v4/websocket`, {
            headers: { ...this.headers, "User-Id": user, "Client-Name": "clinkstone-dev" }
        })
        ws.onmessage = ({ data }) => {
            const m = JSON.parse(data)
            if (m.op === "ready") this.session = m.sessionId
            this.emit(m.op, m)
        }
        ws.onerror = () => {}
        ws.onclose = () => {
            if (this.session) this.emit("down")
            this.session = null
            setTimeout(() => this.connect(user), 1000)
        }
    }
    async rest(method, path, body) {
        const url = new URL(path, `http://${this.host}`)
        // A path such as //example.org must not send the password elsewhere.
        if (url.host !== this.host) throw new Error("The path must start with a single /")
        const start = performance.now()
        const r = await fetch(url, {
            method,
            signal: AbortSignal.timeout(60_000),
            headers: body === undefined ? this.headers : { ...this.headers, "Content-Type": "application/json" },
            body: body === undefined ? undefined : JSON.stringify(body)
        })
        const text = await r.text()
        let out = text
        if (r.headers.get("content-type")?.includes("json"))
            try {
                out = JSON.parse(text)
            } catch {
                /* shown as text */
            }
        return { status: r.status, ms: Math.round(performance.now() - start), body: out }
    }
    player(guild, query = "") {
        return `/v4/sessions/${this.session}/players/${guild}${query}`
    }
}

export function parseMetrics(text) {
    const out = {}
    for (const line of text.split("\n")) {
        const m = /^([a-zA-Z_:][\w:]*(?:\{.*\})?) (\S+)/.exec(line)
        if (m && Number.isFinite(Number(m[2]))) out[m[1]] = Number(m[2])
    }
    return out
}

/** Paths whose value or type differs between two JSON answers. */
export function differences(a, b, path = "", out = []) {
    const object = (v) => v !== null && typeof v === "object"
    if (object(a) && object(b) && Array.isArray(a) === Array.isArray(b)) {
        for (const k of new Set([...Object.keys(a), ...Object.keys(b)]))
            differences(a[k], b[k], path ? `${path}.${k}` : k, out)
    } else if (a !== b && JSON.stringify(a) !== JSON.stringify(b)) out.push({ path: path || "(whole answer)", a, b })
    return out
}

/** Voice tokens open a real channel: they never reach the page. */
export function masked(v) {
    if (Array.isArray(v)) return v.map(masked)
    if (v === null || typeof v !== "object") return v
    return Object.fromEntries(
        Object.entries(v).map(([k, x]) => [k, k === "token" && typeof x === "string" ? "<hidden>" : masked(x)])
    )
}
