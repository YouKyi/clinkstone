// Time charts, adapted from the Chart component of the youkyi design system.
export const h = (tag, props, ...children) => fill(document.createElement(tag), props, children)
const s = (tag, props, ...children) =>
    fill(document.createElementNS("http://www.w3.org/2000/svg", tag), props, children)
function fill(el, props, children) {
    for (const [k, v] of Object.entries(props ?? {})) {
        if (v === undefined || v === null || (v === false && !k.startsWith("aria-"))) continue
        if (k.startsWith("on")) el.addEventListener(k.slice(2).toLowerCase(), v)
        else el.setAttribute(k, v === true && !k.startsWith("aria-") ? "" : v)
    }
    // Titles come from websites: always text, never HTML.
    el.append(...children.flat().filter((c) => c !== null && c !== undefined && c !== false))
    return el
}

const HEIGHT = 200,
    RIGHT = 12,
    TOP = 16,
    BOTTOM = 28
const number = new Intl.NumberFormat("en", { maximumFractionDigits: 1 })
export const format = (v, unit) => (v === null || v === undefined ? "–" : number.format(v) + (unit ? " " + unit : ""))
const time = (t) => new Date(t).toLocaleTimeString("en-GB")
const crisp = (v) => Math.round(v) + 0.5

function scale(peak) {
    const p = Math.max(1, peak),
        pow = 10 ** Math.floor(Math.log10(p / 3))
    const step = [1, 2, 2.5, 5, 10].map((n) => n * pow).find((n) => p / n <= 4)
    return { max: step * Math.ceil(p / step), step }
}

/** One measure over time, one line per server. `update` redraws it with fresh series. */
export function chart({ title, description, unit, threshold, floor = 0 }) {
    const plot = h("div", { class: "yk-chart__plot" }),
        tip = h("div", { class: "yk-chart__tip", "aria-hidden": "true", hidden: true })
    const legend = h("ul", { class: "yk-chart__legend" })
    const root = h(
        "figure",
        { class: "yk-chart yk-card" },
        h(
            "figcaption",
            { class: "yk-chart__head" },
            h("span", { class: "yk-chart__title" }, title),
            h("span", { class: "yk-chart__desc" }, description)
        ),
        legend,
        plot
    )
    let last,
        pointer = null
    const draw = () => {
        const width = Math.max(240, plot.clientWidth),
            { series, from, to } = last
        const values = series.flatMap((x) => x.points.map((p) => p.v))
        const { max, step } = scale(Math.max(floor, threshold?.value ?? 0, ...values.filter((v) => v !== null)))
        const ticks = Array.from({ length: Math.round(max / step) + 1 }, (_, i) => i * step)
        const left = Math.ceil(Math.max(...ticks.map((t) => number.format(t).length)) * 7.7) + 12
        const x = (t) => left + ((t - from) / (to - from)) * (width - left - RIGHT)
        const y = (v) => TOP + (HEIGHT - TOP - BOTTOM) * (1 - v / max)
        // A missing measure cuts the line: it must not look like a steady value.
        const line = (points) => {
            let d = "",
                up = true
            for (const p of points) {
                if (p.v === null) {
                    up = true
                    continue
                }
                d += `${up ? "M" : "L"}${x(p.t).toFixed(1)} ${y(p.v).toFixed(1)}`
                up = false
            }
            return d
        }
        const steps = Math.max(1, Math.min(4, Math.floor((width - left) / 110)))
        const marks = Array.from({ length: steps + 1 }, (_, i) => from + ((to - from) * i) / steps)
        const near = pointer === null ? null : from + ((pointer - left) / (width - left - RIGHT)) * (to - from)
        const found =
            near === null
                ? []
                : series
                      .map((x) => ({
                          ...x,
                          p: x.points.reduce(
                              (a, b) => (!a || Math.abs(b.t - near) < Math.abs(a.t - near) ? b : a),
                              null
                          )
                      }))
                      .filter((x) => x.p && x.p.v !== null)
        const summary = series.map((x) => `${x.name}: ${format(x.points.at(-1)?.v, unit)}`).join(", ")
        plot.replaceChildren(
            s(
                "svg",
                {
                    class: "yk-chart__svg",
                    viewBox: `0 0 ${width} ${HEIGHT}`,
                    width,
                    height: HEIGHT,
                    role: "img",
                    "aria-label": `${title}. ${summary}`,
                    onpointermove: (e) => {
                        pointer = e.clientX - plot.getBoundingClientRect().left
                        draw()
                    },
                    onpointerleave: () => {
                        pointer = null
                        draw()
                    }
                },
                ticks.map((t) =>
                    s(
                        "g",
                        null,
                        s("path", {
                            class: t ? "yk-chart__grid" : "yk-chart__axis",
                            d: `M${left} ${crisp(y(t))}H${width - RIGHT}`
                        }),
                        s(
                            "text",
                            { class: "yk-chart__tick", x: left - 8, y: y(t) + 4, "text-anchor": "end" },
                            number.format(t)
                        )
                    )
                ),
                marks.map((t, i) =>
                    s(
                        "text",
                        {
                            class: "yk-chart__tick",
                            x: x(t),
                            y: HEIGHT - 8,
                            "text-anchor": i === 0 ? "start" : i === steps ? "end" : "middle"
                        },
                        time(t)
                    )
                ),
                found.length
                    ? s("path", { class: "yk-chart__guide", d: `M${crisp(x(found[0].p.t))} ${TOP}V${HEIGHT - BOTTOM}` })
                    : null,
                threshold
                    ? s(
                          "g",
                          null,
                          s("path", {
                              class: "yk-chart__threshold",
                              d: `M${left} ${crisp(y(threshold.value))}H${width - RIGHT}`
                          }),
                          s(
                              "text",
                              {
                                  class: "yk-chart__note",
                                  x: width - RIGHT - 4,
                                  y: y(threshold.value) - 6,
                                  "text-anchor": "end"
                              },
                              threshold.label
                          )
                      )
                    : null,
                series.map((x) => s("path", { class: `yk-chart__line yk-chart__line--${x.slot}`, d: line(x.points) })),
                found.map((f) =>
                    s("circle", { class: `yk-chart__dot yk-chart__dot--${f.slot}`, cx: x(f.p.t), cy: y(f.p.v), r: 5 })
                )
            ),
            tip
        )
        tip.hidden = !found.length
        if (found.length) {
            const at = x(found[0].p.t),
                right = at > width / 2
            tip.style.top = `${TOP}px`
            tip.style.left = right ? "auto" : `${at + 12}px`
            tip.style.right = right ? `${width - at + 12}px` : "auto"
            tip.replaceChildren(
                h("div", { class: "yk-chart__tip-title" }, time(found[0].p.t)),
                ...found.map((f) =>
                    h(
                        "div",
                        { class: "yk-chart__tip-row" },
                        h("span", { class: `yk-chart__key yk-chart__key--${f.slot}` }),
                        h("span", null, f.name),
                        h("span", { class: "yk-chart__tip-value" }, format(f.p.v, unit))
                    )
                )
            )
        }
        legend.replaceChildren(
            ...series.map((x) =>
                h(
                    "li",
                    { class: "yk-chart__legend-item" },
                    h("span", { class: `yk-chart__key yk-chart__key--${x.slot}` }),
                    x.name
                )
            )
        )
        legend.hidden = series.length < 2
    }
    new ResizeObserver(() => last && draw()).observe(plot)
    return {
        root,
        update(next) {
            last = next
            draw()
        }
    }
}

/** Curve of a metric card. */
export function spark(values, threshold) {
    const W = 240,
        H = 48,
        PAD = 6,
        all = threshold === undefined ? values : [...values, threshold]
    const lo = Math.min(...all),
        span = Math.max(...all) - lo || 1
    const x = (i) => PAD + (i * (W - 2 * PAD)) / Math.max(1, values.length - 1),
        y = (v) => H - PAD - ((v - lo) / span) * (H - 2 * PAD)
    return s(
        "svg",
        { class: "yk-metric__spark", viewBox: `0 0 ${W} ${H}`, "aria-hidden": "true" },
        threshold === undefined ? null : s("path", { class: "yk-metric__threshold", d: `M0 ${y(threshold)}H${W}` }),
        s("path", {
            class: "yk-metric__line",
            d: values.map((v, i) => `${i ? "L" : "M"}${x(i).toFixed(1)} ${y(v).toFixed(1)}`).join("")
        }),
        s("circle", { class: "yk-metric__dot", cx: x(values.length - 1), cy: y(values.at(-1)), r: 4 })
    )
}
export const icon = (...paths) =>
    s(
        "svg",
        {
            viewBox: "0 0 24 24",
            fill: "none",
            stroke: "currentColor",
            "stroke-width": 2,
            "stroke-linecap": "round",
            "stroke-linejoin": "round",
            "aria-hidden": "true"
        },
        paths.map((d) => s("path", { d }))
    )
