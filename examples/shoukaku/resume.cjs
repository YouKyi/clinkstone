// Keep the same Shoukaku and the same User-Id. The node sends back Session-Id itself.
exports.options = { resume: true, resumeTimeout: 60, resumeByLibrary: false, reconnectTries: 1 }

exports.reconcile = async (manager, name, resumed) => {
    // Without resume, the bot's queue takes over (restart.cjs).
    if (!resumed) return false
    const node = manager.nodes.get(name)
    const remote = await node.rest.getPlayers()
    for (const { guildId, track, state, paused, volume, filters } of remote) {
        const player = manager.players.get(guildId)
        if (player?.node !== node) continue
        player.track = track?.encoded ?? null
        player.position = state.position
        player.ping = state.ping
        player.paused = paused
        player.volume = volume
        player.filters = filters
    }
    return true
}
