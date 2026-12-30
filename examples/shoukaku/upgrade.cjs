const {Constants} = require("shoukaku")

// Pass nodeResolver in the Shoukaku options from the start.
module.exports = function upgrade(first) {
    let active = first
    return {
        nodeResolver(nodes) {
            const node = nodes.get(active)
            if (node?.state === Constants.State.CONNECTED) return node
        },
        // After ready from the new server, serialize the switch with the arrivals.
        switchTo(manager, name) {
            if (manager.nodes.get(name)?.state !== Constants.State.CONNECTED)
                throw new Error("New server unavailable")
            active = name
        },
        // Call after the switch and after each leaveVoiceChannel of the old server.
        async drain(manager, name, shutdown) {
            const old = manager.nodes.get(name)
            if (!old || name === active) return
            if ([...manager.players.values()].some(p => p.node === old)) return
            // In 4.3.0 the close handler calls connect again, even on removal.
            manager.nodes.delete(name)
            old.cleanupWebsocket()
            await shutdown(name)
        }
    }
}
