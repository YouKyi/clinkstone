import assert from "node:assert/strict"
import { createCipheriv } from "node:crypto"
import { PassThrough } from "node:stream"
import { buffer } from "node:stream/consumers"
import { test } from "node:test"
import { Discord } from "./discord.mjs"
import { differences, Lavalink, masked, parseMetrics } from "./lavalink.mjs"
import { Call, crc, frame, oggPage, open, reader } from "./voice.mjs"

function seal(call, seq, opus) {
    const head = Buffer.alloc(12)
    head[0] = 0x80
    head[1] = 120
    head.writeUInt16BE(seq, 2)
    head.writeUInt32BE(call.ssrc, 8)
    const counter = Buffer.from([0, 0, 0, 7]),
        nonce = Buffer.concat([counter, Buffer.alloc(8)])
    const cipher = createCipheriv("aes-256-gcm", call.key, nonce)
    cipher.setAAD(head)
    return Buffer.concat([head, cipher.update(opus), cipher.final(), cipher.getAuthTag(), counter])
}

test("a call opens, counts and republishes the packets", async (t) => {
    const call = new Call("127.0.0.1")
    t.after(() => call.socket.close())
    await call.ready
    const opus = Buffer.from([0xfc, 1, 2, 3]),
        packet = seal(call, 65535, opus)
    assert.deepEqual(open(packet, call.key), opus)
    const page = new PassThrough()
    call.listen(page)
    call.receive(packet)
    call.receive(seal(call, 1, opus)) // number 0 is missing
    call.receive(seal(call, 0, opus)) // and arrives late
    const forged = seal(call, 2, opus)
    forged[14] ^= 1
    call.receive(forged)
    assert.deepEqual([call.totals.packets, call.totals.lost, call.totals.late], [3, 1, 1])
    page.end()
    assert.equal((await buffer(page)).toString("latin1").split("OggS").length - 1, 4) // two headers, two packets
})

test("an Ogg page carries its checksum and its lengths", () => {
    const page = oggPage(1, 2, 960, false, Buffer.alloc(255, 1))
    assert.deepEqual([...page.subarray(26, 29)], [2, 255, 0])
    const sum = page.readUInt32LE(22)
    page.writeUInt32LE(0, 22)
    assert.equal(crc(page), sum)
    assert.equal(crc(Buffer.from("123456789")), 0x89a1897f)
})

test("frames are read in any cut, masked or not", () => {
    const seen = [],
        read = reader((op, data) => seen.push([op, data.toString()]))
    const long = "x".repeat(300),
        masked = Buffer.from([0x81, 0x82, 1, 2, 3, 4, "h".charCodeAt() ^ 1, "i".charCodeAt() ^ 2])
    for (const byte of Buffer.concat([frame(1, Buffer.from(long)), masked])) read(Buffer.from([byte]))
    assert.deepEqual(seen, [
        [1, long],
        [1, "hi"]
    ])
    assert.throws(() => reader(() => {})(Buffer.from([0x81, 127])))
})

test("two answers are compared by path", () => {
    assert.deepEqual(differences({ a: 1, b: [1, 2], c: null }, { a: 1, b: [1, 3], d: 0 }), [
        { path: "b.1", a: 2, b: 3 },
        { path: "c", a: null, b: undefined },
        { path: "d", a: undefined, b: 0 }
    ])
    assert.deepEqual(differences({ a: {} }, { a: {} }), [])
})

test("voice tokens never reach the page", () => {
    assert.deepEqual(masked({ voice: { token: "secret", endpoint: "e" }, list: [{ token: "x" }] }), {
        voice: { token: "<hidden>", endpoint: "e" },
        list: [{ token: "<hidden>" }]
    })
})

test("the password stays on its server", async () => {
    await assert.rejects(new Lavalink("a", "127.0.0.1:1", "secret").rest("GET", "//example.org/"), /single/)
})

test("metrics are read with their labels", () => {
    assert.deepEqual(parseMetrics('# HELP x\nx 1.5\ny{a="b c"} 2e3\nz NaN\n'), { x: 1.5, 'y{a="b c"}': 2000 })
})

test("the bot follows its user, and only on a single server", (t) => {
    t.mock.timers.enable()
    const sent = [],
        voices = [],
        said = [],
        real = globalThis.WebSocket
    let ws
    globalThis.WebSocket = class {
        static OPEN = 1
        readyState = 1
        constructor() {
            ws = this
        }
        send(text) {
            sent.push(JSON.parse(text))
        }
        close() {}
    }
    t.after(() => {
        globalThis.WebSocket = real
    })
    const discord = new Discord("secret", {
        onUser: () => {},
        onVoice: (v) => voices.push(v),
        say: (text) => said.push(text)
    })
    const get = (op, d, type = null) => ws.onmessage({ data: JSON.stringify({ op, d, s: 1, t: type }) })
    const ready = (guilds) => get(0, { user: { id: "9", username: "bot" }, guilds }, "READY")
    const guild = {
        id: "1",
        members: [{ user: { id: "9", bot: true } }],
        voice_states: [
            { user_id: "9", channel_id: "0" },
            { user_id: "5", channel_id: "2" }
        ]
    }
    get(10, { heartbeat_interval: 40000 })
    assert.equal(sent.pop().d.intents, 129)
    ready([{ id: "1" }])
    get(0, guild, "GUILD_CREATE")
    assert.equal(sent.pop().d.channel_id, "2")
    const session = (id) => {
        get(0, { guild_id: "1", user_id: "9", channel_id: "2", session_id: id }, "VOICE_STATE_UPDATE")
        get(0, { token: "t" + id, endpoint: "e" }, "VOICE_SERVER_UPDATE")
    }
    session("a")
    assert.deepEqual(voices, [{ guild: "1", channelId: "2", sessionId: "a", token: "ta", endpoint: "e" }])
    discord.rejoin()
    assert.equal(sent.pop().d.channel_id, null)
    t.mock.timers.tick(1000)
    assert.equal(sent.pop().d.channel_id, "2")
    session("b")
    assert.equal(voices.at(-1).token, "tb")
    sent.length = 0
    ready([{ id: "1" }, { id: "3" }])
    get(0, guild, "GUILD_CREATE")
    assert.equal(sent.length, 0)
    ws.onclose({ code: 4004 })
    assert.match(said.at(-1), /refuses this token/)
    assert.ok(!said.join().includes("secret"))
})
