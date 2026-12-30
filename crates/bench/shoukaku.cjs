// Only the two Discord notifications are simulated. The REST requests,
// the WebSocket, the events and the resume come from Shoukaku 4.3.0.
const { Connector, Shoukaku } = require("shoukaku")
const { once } = require("node:events")
const { readFileSync } = require("node:fs")
const { setTimeout: delay } = require("node:timers/promises")
const assert = require("node:assert/strict")
const event = (obj, name) => once(obj, name, { signal: AbortSignal.timeout(15000) })
const bot = "111111111111111111"
const guildId = "444444444444444444"
const channelId = "333333333333333333"

class Local extends Connector {
    getId() {
        return bot
    }
    listen(nodes) {
        this.ready(nodes)
    }
    sendPacket(shard, { op, d }) {
        assert.equal(shard, 0)
        assert.equal(op, 4)
        if (!d.channel_id) return
        const endpoint = typeof this.client === "function" ? this.client(d.guild_id) : this.client
        setImmediate(() => {
            this.raw({ t: "VOICE_STATE_UPDATE", d: { ...d, user_id: bot, session_id: "fixture" } })
            this.raw({ t: "VOICE_SERVER_UPDATE", d: { guild_id: d.guild_id, token: "fixture", endpoint } })
        })
    }
}

async function test(name) {
    const endpoint = readFileSync("/result/" + name, "utf8")
    const manager = new Shoukaku(
        new Local(endpoint),
        [{ name, url: name + ":2333", auth: process.env.LAVALINK_SERVER_PASSWORD }],
        { resume: true, resumeTimeout: 20, restTimeout: 8, reconnectInterval: 1, reconnectTries: 3 }
    )
    manager.on("error", (_, err) => {
        throw err
    })
    const sequence = []
    const [, resumed] = await event(manager, "ready")
    assert.equal(resumed, false)
    const player = await manager.joinVoiceChannel({ guildId, channelId, shardId: 0, deaf: true })
    const node = player.node
    const failure = { type: "TrackExceptionEvent", guildId, exception: { message: "fixture" }, reason: "limited" }
    const exception = event(player, "exception")
    player.onPlayerEvent(failure)
    assert.deepEqual((await exception)[0], failure)
    assert.equal(player.track, null)
    for (const type of ["start", "end", "exception", "stuck", "closed"]) {
        player.on(type, (e) => sequence.push([type, e.reason, e.track?.userData?.index]))
    }
    const result = await node.rest.resolve("http://site.test:18088/long.mp3")
    assert.equal(result.loadType, "track")
    const play = async (index, endTime) => {
        const start = event(player, "start")
        await player.playTrack({ track: { encoded: result.data.encoded, userData: { index } }, endTime })
        await start
    }
    await play(1, 15000)
    await player.seekTo(5000)
    await player.setFilters({ equalizer: [{ band: 0, gain: 0.1 }], volume: 0.9 })
    await player.setPaused(true)
    assert.equal(player.paused, true)
    await delay(250)
    await player.setPaused(false)
    await play(2, 4500)
    const sid = node.sessionId
    const ready = event(manager, "ready")
    const finish = event(player, "end")
    // Shoukaku reconnects as soon as it closes locally. Wait until the server
    // has removed the active session, otherwise SES-007 forces a new session.
    const connect = node.connect
    node.connect = async () => {
        node.connect = connect
        const deadline = Date.now() + 3000
        while (Date.now() < deadline) {
            try {
                await node.rest.getPlayers()
            } catch (err) {
                assert.equal(err.status, 404)
                return node.connect()
            }
            await delay(10)
        }
        assert.fail(name + " session still active")
    }
    node.ws.terminate()
    const [, success, library] = await ready
    assert.equal(success, true, name)
    assert.equal(library, false)
    assert.equal(node.sessionId, sid)
    assert.equal((await finish)[0].reason, "finished")
    const last = event(player, "end")
    await play(3, 1200)
    assert.equal((await last)[0].reason, "finished")
    if (name === "rust" && process.env.LVRS_PLUGIN) {
        await require("./example.cjs")(player)
    } else if (name === "rust") {
        await play(4, 15000)
        const transition = { duration: 1000, curve: "equalPower" }
        const pauseEffect = { type: "tape", duration: 300 }
        const nextTrack = { encoded: result.data.encoded, userData: { index: 5 } }
        const replaced = event(player, "end")
        const started = event(player, "start")
        const state = await node.rest.updatePlayer({
            guildId,
            playerOptions: { transition, pauseEffect, nextTrack, skipToNext: true }
        })
        assert.deepEqual(state.transition, transition)
        assert.deepEqual(state.pauseEffect, pauseEffect)
        assert.equal(state.skipToNext, true)
        assert.equal((await replaced)[0].reason, "replaced")
        assert.equal((await started)[0].track.userData.index, 5)
        assert.deepEqual(sequence.slice(6, 9), [
            ["start", undefined, 4],
            ["end", "replaced", 4],
            ["start", undefined, 5]
        ])
    }
    await manager.leaveVoiceChannel(guildId)
    assert.equal(manager.players.size, 0)
    const disconnected = event(node.ws, "close")
    manager.removeNode(name)
    await disconnected
    assert.deepEqual(sequence.slice(0, 6), [
        ["start", undefined, 1],
        ["end", "replaced", 1],
        ["start", undefined, 2],
        ["end", "finished", 2],
        ["start", undefined, 3],
        ["end", "finished", 3]
    ])
    console.log("Shoukaku 4.3.0", name, "session resumed", JSON.stringify(sequence))
    return sequence
}

module.exports = { Local, event, guildId, channelId }
if (require.main === module)
    Promise.all(["reference", "rust"].map(test))
        .then(([a, b]) => {
            // `closed` can arrive after the DELETE response, when Shoukaku no longer listens to the player.
            assert.deepEqual(a.slice(0, 6), b.slice(0, 6))
            // Both WebSockets are closed. Do not wait for the Node HTTP client's timers.
            process.stdout.write("", () => process.exit(0))
        })
        .catch((err) => {
            // Library errors can contain the HTTP headers.
            console.error(
                "Shoukaku",
                err.name,
                err.code,
                err.stack?.split("\n").find((s) => /shoukaku.cjs:|example.cjs:/.test(s))
            )
            process.exitCode = 1
        })
