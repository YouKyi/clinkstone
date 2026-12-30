// One in-memory queue per player. The bot stays alive during the restart.
// Build Shoukaku with resumeByLibrary: false to keep a single owner.
module.exports = function queue(player, tracks, onError) {
    if (tracks.length > 50 || tracks.some((t) => !t.encoded || t.encoded.length > 65536))
        throw new RangeError("Queue too large or invalid track")
    const pending = tracks.map((t) => ({ encoded: t.encoded, live: t.info.isStream || !t.info.isSeekable }))
    let position = 0
    let session
    async function play() {
        if (!pending.length) return
        const { encoded, live } = pending[0]
        // The new server must also receive the voice connection from Discord.
        await player.playTrack(
            { track: { encoded }, position: live ? 0 : position, voice: player.data.playerOptions.voice },
            true
        )
    }
    player.on("update", ({ state }) => {
        if (pending.length) position = state.position
    })
    player.on("end", ({ reason }) => {
        if (reason !== "finished" && reason !== "loadFailed") return
        pending.shift()
        position = 0
        play().catch(onError)
    })
    return {
        // Call on the first departure and after ready on this node only.
        async ready(resumed) {
            if (resumed || session === player.node.sessionId) return
            session = player.node.sessionId
            try {
                await play()
            } catch (error) {
                session = undefined
                throw error
            }
        },
        async stop() {
            pending.length = 0
            position = 0
            await player.stopTrack()
        }
    }
}

// After disconnect, Shoukaku removes the node but keeps the bot's players.
// When the service is back, reattach them before the next ready.
module.exports.restore = (manager, options) => {
    if (manager.nodes.has(options.name)) return
    manager.addNode(options)
    for (const player of manager.players.values()) {
        if (player.node.name === options.name) player.node = manager.nodes.get(options.name)
    }
}
