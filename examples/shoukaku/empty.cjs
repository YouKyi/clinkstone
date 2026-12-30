// The bot keeps this marker while the channel is empty. Only one per guild.
exports.leave = async (manager, guildId) => {
    const player = manager.players.get(guildId)
    if (!player) return
    const { track, state } = await player.node.rest.getPlayer(guildId)
    await manager.leaveVoiceChannel(guildId)
    if (!track) return
    return {
        track: { encoded: track.encoded },
        position: track.info.isStream || !track.info.isSeekable ? 0 : state.position
    }
}

exports.back = async (manager, channel, bookmark) => {
    const player = await manager.joinVoiceChannel(channel)
    if (bookmark) await player.playTrack(bookmark)
    return player
}
