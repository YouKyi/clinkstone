// The bench provides the voice notifications and drives the two Rust processes.
const { Shoukaku } = require("shoukaku")
const { Local, event, guildId, channelId } = require("./shoukaku.cjs")
const { readFileSync, writeFileSync, existsSync } = require("node:fs")
const { setTimeout: delay } = require("node:timers/promises")
const assert = require("node:assert/strict")
const empty = require("./examples/empty.cjs")
const queue = require("./examples/restart.cjs")
const upgrade = require("./examples/upgrade.cjs")("rust")
const resume = require("./examples/resume.cjs")

const channel = { guildId, channelId, shardId: 0, deaf: true }
const endpoints = readFileSync("/result/endpoints", "utf8").split("\n")
const node = (name) => ({ name, url: name + ":2333", auth: process.env.LAVALINK_SERVER_PASSWORD })
const mark = (name) => writeFileSync("/result/" + name, "ok")
async function wait(name) {
    const end = Date.now() + 10000
    while (!existsSync("/result/" + name)) {
        assert.ok(Date.now() < end, name)
        await delay(20)
    }
}
function fail(err) {
    // HTTP client errors can contain the headers.
    console.error(
        "Examples",
        err.name,
        err.code,
        err.stack?.split("\n").find((s) => s.includes(".cjs:"))
    )
    process.exit(1)
}

async function run() {
    const bot = new Shoukaku(new Local(() => endpoints.shift()), [node("rust")], {
        ...resume.options,
        nodeResolver: upgrade.nodeResolver,
        restTimeout: 5,
        reconnectInterval: 1
    })
    let restarting = false
    bot.on("error", (name, err) => {
        if (!restarting || name !== "rust") fail(err)
    })
    const events = []
    bot.on("raw", (name, data) => {
        if (data.op === "event") events.push([name, data.type, data.reason])
        if (data.op === "ready") events.push([name, "ready", data.resumed])
    })
    await event(bot, "ready")
    let old = bot.nodes.get("rust")
    const { data: track } = await old.rest.resolve("http://site.test:18088/long.mp3")
    const { data: radio } = await old.rest.resolve("http://site.test:18088/radio.mp3")
    assert.equal(radio.info.isStream, true)
    for (const [i, source] of [
        [0, track],
        [2, radio]
    ]) {
        const p = await bot.joinVoiceChannel(channel)
        await p.playTrack({ track: { encoded: source.encoded }, position: i ? 0 : 5000 })
        await wait("voice-" + i)
        const bookmark = await empty.leave(bot, guildId)
        assert.equal((await old.rest.getPlayers()).length, 0)
        assert.ok(i ? bookmark.position === 0 : bookmark.position >= 5000)
        await empty.back(bot, channel, bookmark)
        await wait("voice-" + (i + 1))
        const { state } = await old.rest.getPlayer(guildId)
        assert.ok(state.position >= bookmark.position && state.position < bookmark.position + 2000)
        console.log("Empty channel", bookmark.position, state.position, events.splice(0))
        await bot.leaveVoiceChannel(guildId)
    }

    const p = await bot.joinVoiceChannel(channel)
    const list = queue(p, [track, radio], fail)
    await list.ready(false)
    await wait("voice-4")
    // The connection event can report zero before the first packet.
    if (!p.position) await event(p, "update")
    const position = p.position
    assert.ok(position > 0)
    restarting = true
    const removed = new Promise((resolve) => old.once("disconnect", resolve))
    mark("restart")
    await Promise.race([removed, delay(8000).then(() => assert.fail("disconnect missing"))])
    assert.ok(!bot.nodes.has("rust"))
    mark("removed")
    await wait("restarted")
    restarting = false
    let ready = event(bot, "ready")
    queue.restore(bot, node("rust"))
    old = bot.nodes.get("rust")
    const [, resumed] = await ready
    assert.equal(resumed, false)
    await Promise.all([list.ready(resumed), list.ready(resumed)])
    await wait("voice-5")
    const recovered = (await old.rest.getPlayer(guildId)).state.position
    assert.ok(recovered >= position && recovered < position + 2000)
    const stopped = event(p, "end")
    await list.stop()
    assert.equal((await stopped)[0].reason, "stopped")
    assert.equal(events.filter((e) => e[1] === "TrackStartEvent").length, 2)
    console.log("Restart", position, recovered, events.splice(0))
    await bot.leaveVoiceChannel(guildId)

    const first = await bot.joinVoiceChannel(channel)
    const finished = event(first, "end")
    await first.playTrack({ track: { encoded: track.encoded }, endTime: 3500 })
    await wait("voice-6")
    ready = event(bot, "ready")
    bot.addNode(node("new"))
    assert.equal((await ready)[0], "new")
    upgrade.switchTo(bot, "new")
    const next = await bot.joinVoiceChannel({ ...channel, guildId: "555555555555555555" })
    assert.equal(next.node.name, "new")
    await next.playTrack({ track: { encoded: track.encoded } })
    await wait("voice-7")
    const drain = () => upgrade.drain(bot, "rust", () => mark("drained"))
    await drain()
    assert.equal(bot.nodes.get("rust"), old)
    assert.equal((await finished)[0].reason, "finished")
    await bot.leaveVoiceChannel(guildId)
    await drain()
    await wait("stopped")
    assert.ok((await next.node.rest.getPlayer(next.guildId)).state.position > 0)
    console.log("Update", events.splice(0))
    await bot.leaveVoiceChannel(next.guildId)

    const last = await bot.joinVoiceChannel(channel)
    const current = last.node
    // 4.3.0 emits ready before the resume PATCH. Check its acknowledgment.
    await current.rest.updateSession(true, resume.options.resumeTimeout)
    await last.playTrack({ track: { encoded: track.encoded } })
    await wait("voice-8")
    const sid = current.sessionId
    ready = event(bot, "ready")
    current.ws.terminate()
    const [name, kept, library] = await ready
    assert.ok(kept && !library && sid === current.sessionId)
    assert.ok(await resume.reconcile(bot, name, kept))
    // The REST response re-encodes the current position into the track.
    const restored = await current.rest.decode(last.track)
    assert.equal(restored.info.identifier, track.info.identifier)
    assert.ok(restored.info.position > 0 && last.position >= restored.info.position)
    assert.equal(events.filter((e) => e[1] === "TrackStartEvent").length, 1)
    console.log("Outage", last.position, events)
    await bot.leaveVoiceChannel(guildId)
    mark("done")
}
run()
    .then(() => process.stdout.write("", () => process.exit(0)))
    .catch(fail)
