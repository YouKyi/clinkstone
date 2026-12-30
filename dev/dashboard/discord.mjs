// Minimal Discord bot: it joins the voice channel you are in and hands the voice session to Lavalink.
const FATAL = {
    4004: "Discord refuses this token",
    4010: "invalid shard",
    4011: "this bot is on too many servers",
    4013: "invalid intents",
    4014: "intents not allowed"
}
const GUILDS = 1,
    VOICE_STATES = 1 << 7

export class Discord {
    /** `onVoice({ guild, channelId, sessionId, token, endpoint })` is called for each new voice session. */
    constructor(token, { onUser, onVoice, say }) {
        Object.assign(this, { token, onUser, onVoice, say, guilds: new Map(), wait: 5000 })
        this.connect()
    }
    connect() {
        const ws = (this.ws = new WebSocket("wss://gateway.discord.gg/?v=10&encoding=json"))
        let seq = null,
            beat
        ws.onmessage = ({ data }) => {
            const { op, d, s, t } = JSON.parse(data)
            if (s !== null) seq = s
            if (op === 10) {
                beat = setInterval(() => this.send(1, seq), d.heartbeat_interval)
                this.send(2, {
                    token: this.token,
                    intents: GUILDS | VOICE_STATES,
                    properties: { os: "linux", browser: "clinkstone-dev", device: "clinkstone-dev" }
                })
            } else if (op === 1) this.send(1, seq)
            else if (op === 7 || op === 9) ws.close()
            else if (op === 0) this.event(t, d)
        }
        ws.onerror = () => {}
        // ponytail: a cut starts a new session instead of resuming, the bot rejoins the channel by itself.
        ws.onclose = ({ code }) => {
            clearInterval(beat)
            this.channel = null
            if (FATAL[code]) return this.say(`Discord: ${FATAL[code]}.`)
            // Discord allows 1000 new sessions a day: the wait grows until one works.
            setTimeout(() => this.connect(), this.wait)
            this.wait = Math.min(this.wait * 2, 300_000)
        }
    }
    send(op, d) {
        if (this.ws.readyState === WebSocket.OPEN) this.ws.send(JSON.stringify({ op, d }))
    }
    event(type, d) {
        if (type === "READY") {
            this.user = d.user.id
            this.wait = 5000
            this.guilds.clear()
            this.count = d.guilds.length
            this.onUser(this.user)
            this.say(`Discord: connected as ${d.user.username}. Enter a voice channel, the bot follows you.`)
        } else if (type === "GUILD_CREATE" && !d.unavailable) {
            const bots = new Set(d.members.filter((m) => m.user.bot).map((m) => m.user.id))
            this.guilds.set(
                d.id,
                new Map(d.voice_states.filter((v) => !bots.has(v.user_id)).map((v) => [v.user_id, v.channel_id]))
            )
            this.follow()
        } else if (type === "VOICE_STATE_UPDATE") {
            if (d.user_id === this.user) {
                this.voice = { guild: d.guild_id, channelId: d.channel_id, sessionId: d.session_id }
                return this.give()
            }
            if (d.member?.user.bot) return
            const people = this.guilds.get(d.guild_id)
            if (d.channel_id) people?.set(d.user_id, d.channel_id)
            else people?.delete(d.user_id)
            this.follow()
        } else if (type === "VOICE_SERVER_UPDATE" && d.endpoint) {
            this.server = { token: d.token, endpoint: d.endpoint }
            this.give()
        }
    }
    follow() {
        // Joining the wrong community would play your tests to strangers.
        if (this.count > 1)
            return this.say("Discord: this bot is on several servers. Use a test bot that is only on yours.")
        for (const [guild, people] of this.guilds) {
            const [channel] = people.values()
            if (!channel || channel === this.channel) continue
            this.channel = channel
            this.send(4, { guild_id: guild, channel_id: channel, self_mute: false, self_deaf: true })
        }
    }
    /** Another Lavalink server needs a voice session of its own. */
    rejoin() {
        const guild = this.voice?.guild
        if (!guild) return
        this.voice = this.server = null
        this.send(4, { guild_id: guild, channel_id: null, self_mute: false, self_deaf: true })
        setTimeout(() => {
            this.channel = null
            this.follow()
        }, 1000)
    }
    give() {
        if (this.voice?.channelId && this.server) this.onVoice({ ...this.voice, ...this.server })
    }
}
