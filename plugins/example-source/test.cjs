// Called by the Shoukaku bench with its player already connected to the fake Discord.
const assert = require("node:assert/strict")
const { once } = require("node:events")

module.exports = async function example(player) {
    const rest = player.node.rest
    const info = await rest.getLavalinkInfo()
    assert.ok(info.sourceManagers.includes("example"))
    assert.ok(info.plugins.some((p) => p.name === "example" && p.version === "1.0.0"))
    const search = await rest.resolve("exsearch:Signal")
    assert.equal(search.loadType, "search")
    assert.equal(search.data.length, 2)
    const [first, second] = search.data
    const result = await rest.resolve(first.info.uri)
    assert.equal(result.loadType, "track")
    assert.equal(result.data.encoded, first.encoded)
    const decoded = await rest.decode(first.encoded)
    assert.equal(decoded.info.sourceName, "example")
    assert.equal(decoded.encoded, first.encoded)

    const event = (name) => once(player, name, { signal: AbortSignal.timeout(12000) })
    const started = event("start")
    await player.playTrack({ track: { encoded: decoded.encoded } })
    assert.equal((await started)[0].track.info.identifier, "1")
    await player.seekTo(1500)
    const [end, next] = [event("end"), event("start")]
    const state = await rest.updatePlayer({
        guildId: player.guildId,
        playerOptions: { nextTrack: { encoded: second.encoded } }
    })
    assert.equal(state.nextTrack.info.identifier, "2")
    assert.ok(state.state.position >= 1500)
    const finished = (await end)[0]
    assert.equal(finished.track.info.identifier, "1")
    assert.equal(finished.reason, "finished")
    assert.equal((await next)[0].track.info.identifier, "2")
    const last = (await event("end"))[0]
    assert.equal(last.track.info.identifier, "2")
    assert.equal(last.reason, "finished")
    console.log("Example plugin: info, search, decode, seek, nextTrack and two track ends")
    if (process.env.LVRS_AUDIOMACK) {
        const song = await rest.resolve("https://audiomack.com/burna-boy/song/last-last-us-version")
        assert.equal(song.loadType, "track")
        assert.equal(song.data.info.sourceName, "audiomack")
        assert.equal(song.data.info.isrc, "USAT22204901")
        const start = event("start")
        const end = once(player, "end", { signal: AbortSignal.timeout(18000) })
        await player.playTrack({ track: { encoded: song.data.encoded } })
        assert.equal((await start)[0].track.info.identifier, "18386208")
        assert.equal((await end)[0].reason, "finished")
        console.log("Audiomack loaded, ISRC mirror and HLS signal finished")
    }
}
