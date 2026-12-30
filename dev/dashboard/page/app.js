import { chart, format, h, icon, spark } from "./charts.js"

const $ = (id) => document.getElementById(id)
const S = {
    servers: [],
    points: [],
    state: {},
    logs: [],
    events: [],
    help: [],
    filters: [],
    target: "",
    view: "",
    show: "all",
    minutes: 5,
    frozen: null,
    results: []
}
const SLOT = { clinkstone: 1, lavalink: 2, computer: 3 }
const clock = (ms) => {
    const s = Math.floor(ms / 1000),
        m = Math.floor(s / 60)
    return `${m >= 60 ? `${Math.floor(m / 60)}:${String(m % 60).padStart(2, "0")}` : m}:${String(s % 60).padStart(2, "0")}`
}
const shown = () => S.servers.filter((s) => S.show === "all" || S.show === s)

// ---------- small components

const button = (label, onclick, { variant = "secondary", size = "sm", ...rest } = {}) =>
    h("button", { type: "button", class: `yk-btn yk-btn--${variant} yk-btn--${size}`, onclick, ...rest }, label)
const badge = (text, tone) => h("span", { class: `yk-badge${tone ? ` yk-badge--${tone}` : ""}` }, text)
const field = (label, control, select) => {
    control.id = `field-${label.toLowerCase().replace(/\W+/g, "-")}`
    control.classList.add("yk-field__input")
    if (select) control.classList.add("yk-select__control")
    return h(
        "div",
        { class: "yk-field yk-field--sm" },
        h("label", { class: "yk-field__label", for: control.id }, label),
        h("div", { class: `yk-field__box${select ? " yk-select" : ""}` }, control, select ? chevron() : null)
    )
}
const chevron = () => {
    const i = icon("m6 9 6 6 6-6")
    i.classList.add("yk-select__chevron")
    return i
}
const select = (label, options, onchange) =>
    field(
        label,
        h(
            "select",
            { onchange: (e) => onchange(e.target.value) },
            options.map(([v, t]) => h("option", { value: v }, t))
        ),
        true
    )
const card = (title, ...children) =>
    h("section", { class: "yk-card panel" }, title ? h("h2", { class: "yk-card__title" }, title) : null, ...children)
const empty = (title, text) =>
    h(
        "div",
        { class: "yk-empty" },
        h("div", { class: "yk-empty__title" }, title),
        h("div", { class: "yk-empty__text" }, text)
    )
/** Single choice, moved with the arrows like native radio buttons. */
function choice(label, options, value, pick) {
    const group = h(
        "div",
        { class: "yk-filters__group", role: "radiogroup", "aria-label": label },
        h("span", { class: "yk-filters__label" }, label)
    )
    const set = (v) => {
        for (const b of group.querySelectorAll("button")) {
            const on = b.value === String(v)
            b.setAttribute("aria-checked", on)
            b.tabIndex = on ? 0 : -1
        }
    }
    options.forEach(([v, text]) =>
        group.append(
            h(
                "button",
                {
                    type: "button",
                    class: "yk-filters__option",
                    role: "radio",
                    value: v,
                    onclick: () => {
                        set(v)
                        pick(v)
                    },
                    onkeydown: (e) => {
                        const step = { ArrowRight: 1, ArrowDown: 1, ArrowLeft: -1, ArrowUp: -1 }[e.key]
                        if (!step) return
                        e.preventDefault()
                        const all = [...group.querySelectorAll("button")],
                            next = all[(all.indexOf(e.currentTarget) + step + all.length) % all.length]
                        next.focus()
                        next.click()
                    }
                },
                text
            )
        )
    )
    set(value)
    return { root: group, set }
}
function slider(label, { min, max, step = 1, value, text, change, input }) {
    const output = h("output", { class: "yk-slider__output", "aria-hidden": "true" })
    const range = h("input", { type: "range", class: "yk-slider__input", min, max, step, "aria-label": label })
    const root = h(
        "div",
        { class: "yk-field yk-slider" },
        h("div", { class: "yk-slider__head" }, h("span", { class: "yk-field__label" }, label), output),
        h(
            "div",
            { class: "yk-slider__control" },
            h("span", { class: "yk-slider__track", "aria-hidden": "true" }, h("span", { class: "yk-slider__fill" })),
            range,
            h("span", { class: "yk-slider__ring", "aria-hidden": "true" })
        )
    )
    const paint = () => {
        const v = Number(range.value),
            top = Number(range.max)
        root.style.setProperty("--yk-slider-ratio", top > min ? (v - min) / (top - min) : 0)
        output.textContent = text(v, top)
        range.setAttribute("aria-valuetext", output.textContent)
    }
    let held = false
    range.addEventListener("input", () => {
        held = true
        paint()
        input?.(Number(range.value))
    })
    range.addEventListener("change", () => {
        held = false
        change(Number(range.value))
    })
    const set = (v, top = range.max) => {
        if (held) return
        range.max = top
        range.value = v
        paint()
    }
    set(value)
    return { root, set, range }
}
function toast(text, ok = true) {
    const el = h(
        "div",
        { class: `yk-toast yk-toast--${ok ? "verified" : "info"}` },
        h("div", { class: "yk-toast__body" }, h("div", { class: "yk-toast__text" }, text)),
        h(
            "button",
            { type: "button", class: "yk-toast__close", "aria-label": "Close", onclick: () => el.remove() },
            icon("M18 6 6 18", "m6 6 12 12")
        )
    )
    $("toasts").append(el)
    setTimeout(() => el.remove(), ok ? 4000 : 9000)
}
async function send(line, quiet) {
    const r = await fetch("/api/command", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ line })
    })
        .then((r) => r.json())
        .catch(() => ({ ok: false, text: "The dashboard does not answer." }))
    if (!quiet || !r.ok) toast(r.text.length > 300 ? `${r.text.slice(0, 300)}…` : r.text, r.ok)
    return r
}

// ---------- overview

function player() {
    const query = h("input", {
        type: "search",
        placeholder: "A title or a link",
        autocomplete: "off",
        spellcheck: "false"
    })
    const source = select(
        "Source",
        [
            ["yt", "YouTube"],
            ["sc", "SoundCloud"],
            ["radio", "Web radios"]
        ],
        () => {}
    )
    const results = h("div", { class: "results", hidden: true })
    const run = async () => {
        if (!query.value.trim()) {
            results.hidden = true
            return
        }
        results.hidden = false
        results.replaceChildren(h("p", { class: "yk-stat__label" }, "Searching…"))
        const r = await fetch(
            `/api/search?${new URLSearchParams({ source: source.querySelector("select").value, q: query.value.trim() })}`
        )
            .then((r) => r.json())
            .catch(() => ({ ok: false, text: "The dashboard does not answer." }))
        results.replaceChildren(
            !r.ok
                ? empty("Refused", r.text)
                : !r.tracks.length
                  ? empty("Nothing found", "Try other words or another source.")
                  : h(
                        "ol",
                        { class: "yk-feed__list" },
                        r.tracks.map((t) =>
                            h(
                                "li",
                                { class: "yk-feed__item" },
                                button(
                                    "Play",
                                    async () => {
                                        if ((await send(`load ${t.encoded}`, true)).ok) results.hidden = true
                                    },
                                    { size: "xs", "aria-label": `Play ${t.title}` }
                                ),
                                h(
                                    "div",
                                    { class: "yk-feed__what" },
                                    h("b", null, t.title),
                                    h("span", { class: "yk-feed__detail" }, t.author)
                                ),
                                h("span", { class: "yk-feed__time" }, t.live ? "live" : clock(t.length))
                            )
                        )
                    )
        )
    }
    const form = h(
        "form",
        {
            class: "search",
            onsubmit: (e) => {
                e.preventDefault()
                run()
            }
        },
        field("Search", query),
        source,
        h("button", { class: "yk-btn yk-btn--primary yk-btn--sm" }, "Search"),
        button("Test note", () => send("tone"))
    )
    const title = h("div", { class: "yk-chart__title" }),
        author = h("div", { class: "yk-stat__label" }),
        badges = h("span", { class: "badges" })
    const position = slider("Position", {
        min: 0,
        max: 1,
        value: 0,
        text: (v, top) => (top > 1 ? `${clock(v)} / ${clock(top)}` : clock(v)),
        change: (v) => send(`seek ${v / 1000}`, true)
    })
    const volume = slider("Volume", {
        min: 0,
        max: 200,
        value: 100,
        text: (v) => `${v} %`,
        change: (v) => send(`volume ${v}`, true)
    })
    const pause = button("Pause", () => send(pause.dataset.paused ? "resume" : "pause", true))
    const stop = button("Stop", () => send("stop", true))
    const filter = choice(
        "Filter",
        S.filters.map((f) => [f, f]),
        S.filter,
        (v) => send(`filter ${v}`, true)
    )
    const target =
        S.servers.length > 1
            ? choice(
                  "Drive",
                  (S.discord ? S.servers : [...S.servers, "both"]).map((s) => [s, s]),
                  S.target,
                  (v) => send(`on ${v}`)
              )
            : null
    const audio = h("audio", { hidden: true })
    let heard = null
    const hear = S.discord
        ? []
        : S.servers.map((s) =>
              button(
                  `Listen${S.servers.length > 1 ? ` to ${s}` : ""}`,
                  () => {
                      heard = heard === s ? null : s
                      // A new address each time: the live stream must start now, not from a cached copy.
                      if (heard) {
                          audio.src = `/api/listen?server=${s}&${Date.now()}`
                          audio.play().catch(() => toast("This browser cannot play Ogg/Opus.", false))
                      } else {
                          audio.pause()
                          audio.removeAttribute("src")
                          audio.load()
                      }
                      hear.forEach((b, i) => {
                          const on = S.servers[i] === heard
                          b.setAttribute("aria-pressed", on)
                          b.classList.toggle("yk-btn--primary", on)
                          b.classList.toggle("yk-btn--secondary", !on)
                      })
                  },
                  { "aria-pressed": "false" }
              )
          )
    const root = card(
        null,
        form,
        results,
        h("div", { class: "now" }, h("div", null, title, author), badges),
        position.root,
        h("div", { class: "controls" }, pause, stop, ...hear, volume.root),
        h("div", { class: "yk-filters" }, filter.root, target?.root),
        S.discord
            ? null
            : h(
                  "p",
                  { class: "yk-stat__label note" },
                  "This player feeds a fake Discord on this computer, not a real voice channel. Press Listen to hear it."
              ),
        audio
    )
    return {
        root,
        tick() {
            const s = S.state[S.target === "both" ? "clinkstone" : S.target] ?? {},
                t = s.track
            title.textContent = t ? t.title : "Nothing playing"
            author.textContent = t
                ? `${t.author} · ${t.sourceName}`
                : S.discord
                  ? "Enter a voice channel, then play something."
                  : "Search for a title, or start with the test note."
            badges.replaceChildren(
                ...[
                    s.stage && s.stage !== "ready" ? badge(`voice ${s.stage}`, "risk") : null,
                    t
                        ? badge(
                              s.paused ? "paused" : (s.audio ?? "playing"),
                              s.audio === "ready" && !s.paused ? "verified" : "info"
                          )
                        : null,
                    s.ping >= 0 && t ? badge(`${s.ping} ms`) : null
                ].filter(Boolean)
            )
            position.range.disabled = !t || t.isStream
            position.set(t ? s.position : 0, t && !t.isStream ? Math.max(1, t.length) : 1)
            pause.disabled = stop.disabled = !t
            pause.dataset.paused = s.paused ? "1" : ""
            pause.textContent = s.paused ? "Resume" : "Pause"
            if (s.volume !== undefined) volume.set(Math.min(200, s.volume))
            target?.set(S.target)
            filter.set(S.filter)
        }
    }
}
const MEASURES = [
    {
        key: "packets",
        title: "Packets per second",
        description: "A steady 50 is perfect sound.",
        unit: "",
        decimals: 0,
        floor: 60
    },
    {
        key: "gap",
        title: "Worst gap between packets",
        description: "20 ms is ideal. When this computer is late too, the server is not at fault.",
        unit: "ms",
        threshold: { value: 40, label: "40 ms" },
        witness: true
    },
    {
        key: "cpu",
        title: "Processor",
        description: "Share of one core used by the server process, over ten seconds.",
        unit: "%",
        floor: 5
    },
    {
        key: "memory",
        title: "Memory",
        description: "Resident memory of the server process.",
        unit: "MiB",
        scale: 1 / 1048576,
        floor: 20
    }
]
function overview() {
    const play = player()
    const list = h("ol", { class: "yk-feed__list" })
    const feed = h(
        "section",
        { class: "yk-card yk-feed events" },
        h("div", { class: "yk-feed__head" }, h("div", { class: "yk-feed__label" }, "Events")),
        h("div", { class: "scroll", role: "log", "aria-label": "Events", tabindex: 0 }, list)
    )
    const measures = MEASURES.map((m) =>
            m.witness && S.discord
                ? {
                      ...m,
                      title: "Pauses of this computer",
                      description: "20 ms is ideal. A peak here cuts the sound of any server."
                  }
                : m
        ),
        stats = h("div", { class: "stats" }),
        charts = measures.map((m) => ({ m, ...chart(m) }))
    const freeze = h("input", {
        type: "checkbox",
        role: "switch",
        class: "yk-switch__input",
        onchange: (e) => {
            S.frozen = e.target.checked ? Date.now() : null
            draw()
        }
    })
    const bar = h(
        "div",
        { class: "yk-filters toolbar" },
        S.servers.length > 1
            ? choice("Server", [["all", "all"], ...S.servers.map((s) => [s, s])], S.show, (v) => {
                  S.show = v
                  draw()
              }).root
            : null,
        choice(
            "Window",
            [
                [1, "1 min"],
                [5, "5 min"],
                [15, "15 min"]
            ],
            S.minutes,
            (v) => {
                S.minutes = Number(v)
                draw()
            }
        ).root,
        h(
            "label",
            { class: "yk-switch" },
            freeze,
            h("span", { class: "yk-switch__track", "aria-hidden": "true" }),
            h("span", { class: "yk-switch__label" }, "Freeze")
        )
    )
    function draw() {
        const to = S.frozen ?? Date.now(),
            from = to - S.minutes * 60000
        const cards = []
        for (const { m, update } of charts) {
            const series = [...(m.witness && S.discord ? [] : shown()), ...(m.witness ? ["computer"] : [])].map(
                (name) => ({
                    name,
                    slot: SLOT[name],
                    points: S.points
                        .filter((p) => p.s === name && p.t >= from && p.t <= to)
                        .map((p) => ({ t: p.t, v: p[m.key] === null ? null : p[m.key] * (m.scale ?? 1) }))
                })
            )
            update({ series, from, to })
            for (const x of series.filter((x) => x.name !== "computer" || S.discord)) {
                const values = x.points.map((p) => p.v).filter((v) => v !== null),
                    now = x.points.at(-1)?.v ?? null
                const over = m.threshold && now > m.threshold.value
                cards.push(
                    h(
                        "div",
                        { class: "yk-stat yk-metric" },
                        h(
                            "div",
                            { class: "yk-stat__label" },
                            h(
                                "span",
                                null,
                                shown().length > 1 && x.name !== "computer" ? `${m.title} · ${x.name}` : m.title
                            ),
                            over ? badge("high", "risk") : null
                        ),
                        h(
                            "div",
                            { class: "yk-stat__main" },
                            h(
                                "div",
                                { class: "yk-stat__value" },
                                format(now),
                                now !== null && m.unit ? h("span", { class: "yk-metric__unit" }, m.unit) : null
                            )
                        ),
                        values.length > 1 ? spark(values) : null,
                        h(
                            "div",
                            { class: "yk-metric__foot" },
                            values.length
                                ? [
                                      ["min", Math.min(...values)],
                                      ["max", Math.max(...values)]
                                  ].map(([k, v]) =>
                                      h(
                                          "span",
                                          null,
                                          `${k} `,
                                          h("span", { class: "yk-metric__num" }, format(v, m.unit))
                                      )
                                  )
                                : "No measure yet"
                        )
                    )
                )
            }
        }
        stats.replaceChildren(...cards)
    }
    const events = () => {
        list.replaceChildren(
            ...S.events
                .slice(-60)
                .reverse()
                .map((e) =>
                    h(
                        "li",
                        { class: `yk-feed__item${e.tone ? ` yk-feed__item--${e.tone}` : ""}` },
                        h("span", { class: "yk-feed__dot", "aria-hidden": "true" }),
                        h(
                            "div",
                            { class: "yk-feed__what" },
                            h("b", null, e.title),
                            h(
                                "span",
                                { class: "yk-feed__detail" },
                                S.servers.length > 1 ? `${e.server}${e.detail ? ` · ${e.detail}` : ""}` : e.detail
                            )
                        ),
                        h("span", { class: "yk-feed__time" }, new Date(e.t).toLocaleTimeString("en-GB"))
                    )
                )
        )
    }
    events()
    return {
        root: h(
            "div",
            { class: "stack" },
            h("div", { class: "split" }, play.root, feed),
            bar,
            stats,
            h(
                "div",
                { class: "charts" },
                charts.map((c) => c.root)
            )
        ),
        tick() {
            play.tick()
            if (!S.frozen) draw()
        },
        event: events
    }
}

// ---------- API

const EXAMPLES = [
    "/v4/info",
    "/v4/stats",
    "/v4/loadtracks?identifier=/samples/tone.ogg",
    "/v4/loadtracks?identifier=ytsearch:clair de lune",
    "{player}",
    "{player}?diagnostic=true",
    "/version"
]
function api() {
    const method = select(
        "Method",
        ["GET", "PATCH", "POST", "DELETE"].map((m) => [m, m]),
        () => {}
    )
    const path = h("input", { value: "/v4/info", list: "examples", spellcheck: "false", autocomplete: "off" })
    const body = h("textarea", { rows: 4, spellcheck: "false", placeholder: '{"volume": 50}' })
    const out = h(
        "div",
        { class: "stack" },
        empty("No request yet", "{player} stands for the path of the current player.")
    )
    const show = (r) => {
        const parts = []
        if (!r.answers) parts.push(empty("Refused", r.text))
        if (r.diff)
            parts.push(
                card(
                    r.diff.length ? `${r.diff.length} differences` : "Same answer",
                    r.diff.length
                        ? table(
                              ["Path", ...S.servers],
                              r.diff.map((d) => [
                                  d.path,
                                  JSON.stringify(d.a) ?? "(absent)",
                                  JSON.stringify(d.b) ?? "(absent)"
                              ]),
                              true
                          )
                        : null
                )
            )
        for (const a of r.answers ?? [])
            parts.push(
                card(
                    h(
                        "span",
                        { class: "badges" },
                        a.server,
                        badge(a.status, a.status < 400 ? "verified" : "risk"),
                        badge(`${a.ms} ms`)
                    ),
                    h("pre", { class: "code", tabindex: 0 }, JSON.stringify(a.body, null, 2))
                )
            )
        out.replaceChildren(...parts)
    }
    const run = (line) => send(line, true).then(show)
    return {
        root: h(
            "div",
            { class: "stack" },
            card(
                "Request",
                h(
                    "form",
                    {
                        class: "search",
                        onsubmit: (e) => {
                            e.preventDefault()
                            run(`api ${method.querySelector("select").value} ${encode(path.value)} ${body.value}`)
                        }
                    },
                    method,
                    field("Path", path),
                    h("button", { class: "yk-btn yk-btn--primary yk-btn--sm" }, "Send"),
                    S.servers.length > 1 ? button("Compare both", () => run(`compare ${encode(path.value)}`)) : null
                ),
                field("JSON body", body),
                h(
                    "datalist",
                    { id: "examples" },
                    EXAMPLES.map((e) => h("option", { value: e }))
                )
            ),
            out
        )
    }
}
const encode = (path) => path.trim().replace(/\s/g, "%20")
const table = (heads, rows, mono) =>
    h(
        "div",
        { class: "yk-table-scroll", tabindex: 0 },
        h(
            "table",
            { class: "yk-table yk-table--dense" },
            h(
                "thead",
                null,
                h(
                    "tr",
                    null,
                    heads.map((t) => h("th", { scope: "col" }, t))
                )
            ),
            h(
                "tbody",
                null,
                rows.map((r) =>
                    h(
                        "tr",
                        null,
                        r.map((c, i) =>
                            h(
                                i ? "td" : "th",
                                { scope: i ? null : "row", class: mono || i ? "yk-table__mono" : null },
                                c
                            )
                        )
                    )
                )
            )
        )
    )

// ---------- logs and metrics

const LEVELS = ["DEBUG", "INFO", "WARN", "ERROR"],
    TONE = { INFO: "info", WARN: "warning", ERROR: "error" }
function logs() {
    let level = "DEBUG",
        server = "all",
        text = "",
        follow = true
    const list = h("ol", { class: "yk-log__list" }),
        foot = h("span"),
        body = h(
            "div",
            {
                class: "yk-log__body tall",
                tabindex: 0,
                role: "log",
                "aria-label": "Server logs",
                onscroll: () => {
                    follow = body.scrollTop + body.clientHeight > body.scrollHeight - 40
                }
            },
            list
        )
    const fits = (l) =>
        (server === "all" || l.server === server) &&
        (!l.level || LEVELS.indexOf(l.level) >= LEVELS.indexOf(level)) &&
        (!text || `${l.source} ${l.text}`.toLowerCase().includes(text))
    const row = (l) =>
        h(
            "li",
            { class: `yk-log__row${TONE[l.level] ? ` yk-log__row--${TONE[l.level]}` : ""}` },
            h("time", { class: "yk-log__time" }, l.time.slice(11, 23)),
            h(
                "span",
                { class: `yk-log__level${TONE[l.level] ? ` yk-log__level--${TONE[l.level]}` : ""}` },
                l.level || "–"
            ),
            h(
                "span",
                { class: "yk-log__source" },
                `${S.servers.length > 1 ? `${l.server} ` : ""}${l.source.split(".").at(-1)}`
            ),
            h("span", { class: "yk-log__msg" }, l.text)
        )
    const draw = () => {
        const some = S.logs.filter(fits)
        list.replaceChildren(...some.map(row))
        foot.textContent = `${some.length} of ${S.logs.length} lines`
        if (follow) body.scrollTop = body.scrollHeight
    }
    const search = h("input", {
        type: "search",
        placeholder: "youtube",
        oninput: (e) => {
            text = e.target.value.toLowerCase()
            draw()
        }
    })
    setTimeout(draw)
    return {
        root: h(
            "div",
            { class: "yk-log yk-log--wrap" },
            h(
                "div",
                { class: "yk-log__head" },
                h(
                    "div",
                    { class: "yk-log__tools" },
                    field("Filter", search),
                    h(
                        "div",
                        { class: "yk-filters" },
                        choice(
                            "Level",
                            LEVELS.map((l) => [l, l.toLowerCase()]),
                            level,
                            (v) => {
                                level = v
                                draw()
                            }
                        ).root,
                        S.servers.length > 1
                            ? choice("Server", [["all", "all"], ...S.servers.map((s) => [s, s])], server, (v) => {
                                  server = v
                                  draw()
                              }).root
                            : null
                    )
                )
            ),
            body,
            h("div", { class: "yk-log__foot" }, foot)
        ),
        log: draw
    }
}
function metrics() {
    let text = ""
    const out = h("div"),
        search = h("input", {
            type: "search",
            placeholder: "memory",
            oninput: (e) => {
                text = e.target.value.toLowerCase()
                draw()
            }
        })
    const plain = (v) =>
        v === undefined ? "–" : Number.isInteger(v) ? v.toLocaleString("en") : String(Number(v.toPrecision(6)))
    function draw() {
        const names = [...new Set(S.servers.flatMap((s) => Object.keys(S.state[s]?.metrics ?? {})))].filter((n) =>
            n.toLowerCase().includes(text)
        )
        out.replaceChildren(
            names.length
                ? table(
                      ["Metric", ...S.servers],
                      names.map((n) => [n, ...S.servers.map((s) => plain(S.state[s]?.metrics?.[n]))]),
                      true
                  )
                : empty("No metric", "The server is not ready, or no name matches.")
        )
    }
    draw()
    return {
        root: card("Prometheus metrics", field("Filter", search), out),
        tick: () => {
            if (!out.matches(":hover")) draw()
        }
    }
}
const help = () => ({
    root: h(
        "div",
        { class: "stack" },
        card(
            "Commands",
            h("p", { class: "yk-card__text" }, "They work here with ⌘K or Ctrl+K, and in a terminal after tools/dev."),
            table(["Command", "Effect"], S.help)
        ),
        card(
            "In a terminal only",
            table(
                ["Command", "Effect"],
                [
                    ["tools/dev restart", "Rebuilds your sources and restarts the server"],
                    ["tools/dev follow", "Follows the raw logs"],
                    ["tools/dev up --lavalink", "Adds the real Lavalink, to compare"],
                    ["tools/dev up --discord", "Uses a real test bot"],
                    ["tools/dev down", "Removes the stack"]
                ]
            )
        ),
        card(
            "With a coding agent",
            h(
                "p",
                { class: "yk-card__text" },
                "The repository has a skill, clinkstone-dev, in .agents/skills. It teaches an agent to rebuild, play, measure and compare with the same commands."
            )
        )
    )
})

// ---------- shell

const VIEWS = {
    overview: ["Overview", overview, icon("M3 12h4l3-8 4 16 3-8h4")],
    api: ["API", api, icon("m8 7-5 5 5 5", "m16 7 5 5-5 5")],
    logs: ["Logs", logs, icon("M4 6h16", "M4 12h16", "M4 18h10")],
    metrics: ["Metrics", metrics, icon("M5 20V10", "M12 20V4", "M19 20v-7")],
    commands: ["Commands", help, icon("m5 8 4 4-4 4", "M13 16h6")]
}
let view = {}
function open() {
    if (!S.servers.length) return
    const name = VIEWS[location.hash.slice(1)] ? location.hash.slice(1) : "overview"
    for (const a of $("nav").querySelectorAll("a"))
        if (a.hash === `#${name}`) a.setAttribute("aria-current", "page")
        else a.removeAttribute("aria-current")
    view = VIEWS[name][1]()
    $("main").replaceChildren(h("h1", { class: "yk-sr-only" }, VIEWS[name][0]), view.root)
    view.tick?.()
}
$("nav").append(
    h(
        "ul",
        { class: "yk-sidebar__list" },
        Object.entries(VIEWS).map(([id, [label, , i]]) =>
            h(
                "li",
                null,
                h(
                    "a",
                    { class: "yk-sidebar__link", href: `#${id}` },
                    h("span", { class: "yk-sidebar__icon" }, i),
                    h("span", { class: "yk-sidebar__label" }, label)
                )
            )
        )
    )
)
addEventListener("hashchange", open)

const root = document.documentElement,
    dark = matchMedia("(prefers-color-scheme: dark)")
const paint = (theme) => {
    root.dataset.theme = theme
    $("theme").replaceChildren(
        icon(
            ...(theme === "dark"
                ? ["M12 3a6 6 0 0 0 9 9 9 9 0 1 1-9-9Z"]
                : [
                      "M12 8a4 4 0 1 0 0 8 4 4 0 0 0 0-8",
                      "M12 2v2M12 20v2M2 12h2M20 12h2M5 5l1.4 1.4M17.6 17.6 19 19M5 19l1.4-1.4M17.6 6.4 19 5"
                  ])
        )
    )
}
paint(localStorage.theme ?? (dark.matches ? "dark" : "light"))
$("theme").onclick = () => {
    localStorage.theme = root.dataset.theme === "dark" ? "light" : "dark"
    paint(localStorage.theme)
}

// Palette: the text typed is the command itself, the list completes it.
const palette = $("palette"),
    line = palette.querySelector("input")
let at = 0
const matches = () =>
    S.help.filter(([c]) => {
        const word = line.value.trimStart().split(" ")[0]
        return line.value.includes(" ") ? c.split(" ")[0] === word : c.startsWith(word)
    })
function suggest() {
    const some = matches()
    at = Math.min(at, Math.max(0, some.length - 1))
    $("palette-list").replaceChildren(
        ...some.map(([c, text], i) =>
            h(
                "div",
                {
                    role: "option",
                    id: `option-${i}`,
                    class: "yk-command__option",
                    "aria-selected": i === at,
                    onclick: () => {
                        at = i
                        run()
                    }
                },
                h(
                    "span",
                    { class: "yk-command__text" },
                    h("span", { class: "yk-command__label" }, c),
                    h("span", { class: "yk-command__hint" }, text)
                )
            )
        )
    )
    line.setAttribute("aria-activedescendant", some.length ? `option-${at}` : "")
    $("palette-list").querySelector("[aria-selected=true]")?.scrollIntoView({ block: "nearest" })
}
function run() {
    const chosen = matches()[at]?.[0] ?? ""
    // A command that expects something is completed first, then run.
    if (chosen && !line.value.includes(" ") && chosen.includes(" <")) {
        line.value = `${chosen.split(" ")[0]} `
        suggest()
        return line.focus()
    }
    const text = line.value.includes(" ") || !chosen ? line.value.trim() : chosen.split(" ")[0]
    palette.close()
    // These answers are too long for a message: each has its own view.
    const view = { help: "commands", status: "overview", logs: "logs", metrics: "metrics" }[text.split(" ")[0]]
    if (view) location.hash = view
    else if (text) send(text)
}
const ask = () => {
    line.value = ""
    at = 0
    suggest()
    palette.showModal()
}
$("palette-open").onclick = ask
line.oninput = () => {
    at = 0
    suggest()
}
line.onkeydown = (e) => {
    if (e.key === "Enter") {
        e.preventDefault()
        run()
    }
    const step = { ArrowDown: 1, ArrowUp: -1 }[e.key],
        n = matches().length
    if (step && n) {
        e.preventDefault()
        at = (at + step + n) % n
        suggest()
    }
}
palette.onclick = (e) => {
    if (e.target === palette) palette.close()
}
addEventListener("keydown", (e) => {
    if ((e.metaKey || e.ctrlKey) && e.key === "k") {
        e.preventDefault()
        if (palette.open) palette.close()
        else ask()
    }
})

const servers = (lost) =>
    $("servers").replaceChildren(
        ...(lost
            ? [badge("dashboard stopped", "risk")]
            : S.servers.map((s) =>
                  badge(`${s} ${S.state[s]?.online ? "on" : "off"}`, S.state[s]?.online ? "verified" : "risk")
              ))
    )
const stream = new EventSource("/api/stream")
const on = (type, f) => stream.addEventListener(type, (e) => f(JSON.parse(e.data)))
const keep = (list, item, max) => {
    list.push(item)
    if (list.length > max) list.splice(0, list.length - max)
}
on("hello", (d) => {
    Object.assign(S, d)
    $("mode").textContent = S.discord ? "real Discord" : "fake Discord"
    servers()
    open()
})
on("tick", (d) => {
    S.state = d.state
    S.target = d.target
    S.filter = d.filter
    for (const p of d.points) keep(S.points, p, 900 * (S.servers.length + 1))
    servers()
    view.tick?.()
})
on("event", (e) => {
    keep(S.events, e, 200)
    view.event?.()
})
on("log", (l) => {
    keep(S.logs, l, 1000)
    view.log?.()
})
stream.onerror = () => servers(true)
