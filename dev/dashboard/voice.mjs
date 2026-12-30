// Fake Discord voice server: enough of the protocol for a Lavalink server to connect and send its sound.
// It measures every packet and serves the sound as a live Ogg/Opus stream. End-to-end encryption (DAVE) is off:
// crates/fake-discord covers it.
import { createDecipheriv, createHash, randomBytes, randomInt } from "node:crypto"
import { createSocket } from "node:dgram"
import { createServer } from "node:https"

export const MODE = "aead_aes256_gcm_rtpsize"
const SILENCE = Buffer.from([0xf8, 0xff, 0xfe])
const FRAME = 960 // 20 ms at 48 kHz

export function open(packet, key) {
    const end = packet.length - 4
    const nonce = Buffer.alloc(12)
    packet.copy(nonce, 0, end)
    const cipher = createDecipheriv("aes-256-gcm", key, nonce)
    cipher.setAAD(packet.subarray(0, 12))
    cipher.setAuthTag(packet.subarray(end - 16, end))
    return Buffer.concat([cipher.update(packet.subarray(12, end - 16)), cipher.final()])
}

const CRC = Array.from({ length: 256 }, (_, i) => {
    let r = i << 24
    for (let k = 0; k < 8; k++) r = r & 0x80000000 ? (r << 1) ^ 0x04c11db7 : r << 1
    return r >>> 0
})
export const crc = (bytes) => bytes.reduce((r, b) => ((r << 8) ^ CRC[(r >>> 24) ^ b]) >>> 0, 0)

export function oggPage(serial, sequence, granule, first, data) {
    const lacing = Array(Math.floor(data.length / 255))
        .fill(255)
        .concat(data.length % 255)
    const head = Buffer.alloc(27)
    head.write("OggS")
    head[5] = first ? 2 : 0
    head.writeBigUInt64LE(BigInt(granule), 6)
    head.writeUInt32LE(serial, 14)
    head.writeUInt32LE(sequence, 18)
    head[26] = lacing.length
    const page = Buffer.concat([head, Buffer.from(lacing), data])
    page.writeUInt32LE(crc(page), 22)
    return page
}
const OPUS_HEAD = Buffer.from("OpusHead\x01\x02\x00\x00\x80\xbb\x00\x00\x00\x00\x00", "latin1")
const OPUS_TAGS = Buffer.from("OpusTags\x00\x00\x00\x00\x00\x00\x00\x00", "latin1")

/** What one server sends to its voice channel. */
export class Call {
    constructor(ip) {
        this.key = randomBytes(32)
        this.ssrc = randomInt(1, 2 ** 31)
        this.listeners = new Set()
        this.totals = { packets: 0, bytes: 0, lost: 0, late: 0, gaps: 0 }
        this.worst = 0
        this.seq = this.at = null
        this.socket = createSocket("udp4", (data, peer) => this.receive(data, peer))
        this.ready = new Promise((done) => this.socket.bind(0, ip, () => done(this.socket.address())))
    }
    receive(data, peer) {
        const now = performance.now()
        if (data.length === 74 && data.readUInt32BE(0) === 0x00010046) {
            const reply = Buffer.alloc(74)
            reply.writeUInt32BE(0x00020046)
            data.copy(reply, 4, 4, 8)
            reply.write(peer.address, 8)
            reply.writeUInt16BE(peer.port, 72)
            return this.socket.send(reply, peer.port, peer.address)
        }
        if (data.length < 33 || data[0] !== 0x80 || data[1] !== 120 || data.readUInt32BE(8) !== this.ssrc) return
        let opus
        try {
            opus = open(data, this.key)
        } catch {
            return
        }
        this.packet(data.readUInt16BE(2), opus, now)
    }
    packet(seq, opus, now) {
        const t = this.totals
        t.packets++
        t.bytes += opus.length
        if (this.seq !== null) {
            const step = (seq - this.seq) & 0xffff
            if (step === 0 || step > 0x7fff) return void t.late++
            t.lost += step - 1
        }
        if (this.at !== null) {
            const gap = now - this.at
            this.worst = Math.max(this.worst, gap)
            if (gap > 40) t.gaps++
        }
        this.seq = seq
        // Five silences announce a stop: the wait that follows is not a gap.
        this.at = opus.equals(SILENCE) ? null : now
        for (const l of this.listeners) {
            // A browser that stops reading must not fill the memory.
            if (l.out.writableLength > 1 << 20) {
                l.out.destroy()
                continue
            }
            l.out.write(oggPage(l.serial, l.sequence++, (l.granule += FRAME), false, opus))
        }
    }
    /** Worst gap since the previous call. */
    takeWorst() {
        const worst = this.worst
        this.worst = 0
        return worst
    }
    listen(out) {
        const l = { out, serial: randomInt(1, 2 ** 31), sequence: 2, granule: 0 }
        out.write(oggPage(l.serial, 0, 0, true, OPUS_HEAD))
        out.write(oggPage(l.serial, 1, 0, false, OPUS_TAGS))
        this.listeners.add(l)
        out.on("close", () => this.listeners.delete(l))
    }
}

/** Reads the short, unfragmented frames of a voice gateway client. */
export function reader(onFrame) {
    let rest = Buffer.alloc(0)
    return (chunk) => {
        rest = Buffer.concat([rest, chunk])
        while (rest.length >= 2) {
            let size = rest[1] & 127,
                at = 2
            if (size === 127) throw new Error("frame too long")
            if (size === 126) {
                if (rest.length < 4) return
                size = rest.readUInt16BE(2)
                at = 4
            }
            const masked = rest[1] & 128
            if (rest.length < at + (masked ? 4 : 0) + size) return
            const mask = masked ? rest.subarray(at, (at += 4)) : [0, 0, 0, 0]
            const data = Buffer.from(rest.subarray(at, at + size)).map((b, i) => b ^ mask[i & 3])
            const op = rest[0] & 15
            rest = rest.subarray(at + size)
            onFrame(op, data)
        }
    }
}
export function frame(op, data) {
    const head =
        data.length < 126
            ? Buffer.from([128 | op, data.length])
            : Buffer.from([128 | op, 126, data.length >> 8, data.length & 255])
    return Buffer.concat([head, data])
}

/** One minute of quiet arpeggios, long enough to seek, pause and compare without Internet. */
export function tone(rate = 48000) {
    const note = rate / 4,
        data = Buffer.alloc(44 + 60 * rate * 2)
    data.write("RIFF")
    data.writeUInt32LE(data.length - 8, 4)
    data.write("WAVEfmt ", 8)
    data.writeUInt32LE(16, 16)
    data.writeUInt16LE(1, 20)
    data.writeUInt16LE(1, 22)
    data.writeUInt32LE(rate, 24)
    data.writeUInt32LE(rate * 2, 28)
    data.writeUInt16LE(2, 32)
    data.writeUInt16LE(16, 34)
    data.write("data", 36)
    data.writeUInt32LE(data.length - 44, 40)
    const chords = [
        [57, 60, 64, 69],
        [53, 57, 60, 65],
        [48, 52, 55, 60],
        [55, 59, 62, 67]
    ]
    for (let i = 0; i < 60 * rate; i++) {
        const n = Math.floor(i / note),
            at = i % note
        const hz = 440 * 2 ** ((chords[(n >> 3) % 4][n % 4] - 69) / 12)
        // Each note rises in 5 ms and fades out: a cut in the sound is then easy to hear.
        const level =
            Math.min(1, at / (rate / 200)) * Math.exp((-3 * at) / note) * Math.min(1, (note - at) / (rate / 200))
        data.writeInt16LE(Math.round(9000 * level * Math.sin((2 * Math.PI * hz * i) / rate)), 44 + 2 * i)
    }
    return data
}

/** `calls` gives the call that belongs to each voice token. */
export function gateway({ key, cert, calls }) {
    let sample
    const server = createServer({ key, cert }, (req, res) => {
        if (req.url !== "/tone.wav") return res.writeHead(404).end()
        sample ??= tone()
        const [, from, to] = /^bytes=(\d+)-(\d*)$/.exec(req.headers.range ?? "") ?? []
        const head = { "Content-Type": "audio/wav", "Accept-Ranges": "bytes" }
        if (from === undefined) return res.writeHead(200, { ...head, "Content-Length": sample.length }).end(sample)
        const end = Math.min(to ? Number(to) : Infinity, sample.length - 1)
        if (from > end) return res.writeHead(416).end()
        res.writeHead(206, {
            ...head,
            "Content-Length": end - from + 1,
            "Content-Range": `bytes ${from}-${end}/${sample.length}`
        }).end(sample.subarray(Number(from), end + 1))
    })
    server.on("upgrade", (req, socket, head) => {
        const accept = createHash("sha1")
            .update(req.headers["sec-websocket-key"] + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11")
            .digest("base64")
        socket.write(
            `HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: ${accept}\r\n\r\n`
        )
        socket.on("error", () => {})
        socket.setTimeout(60_000, () => socket.destroy())
        const send = (op, d) => socket.write(frame(1, Buffer.from(JSON.stringify({ op, d }))))
        const close = (code) => socket.end(frame(8, Buffer.from([code >> 8, code & 255])))
        let call
        const answer = {
            async 0(d) {
                call = calls.get(d.token)
                if (!call) return close(4004)
                const { address, port } = await call.ready
                call.seq = call.at = null
                send(2, { ssrc: call.ssrc, ip: address, port, modes: [MODE] })
            },
            1: () => call && send(4, { mode: MODE, secret_key: [...call.key], dave_protocol_version: 0 }),
            3: (d) => send(6, d?.t === undefined ? d : { t: d.t }),
            7(d) {
                call = calls.get(d.token)
                if (call) send(9, {})
                else close(4006)
            }
        }
        const read = reader((op, data) => {
            if (op === 8) return socket.end(frame(8, data.subarray(0, 2)))
            if (op === 9) return socket.write(frame(10, data))
            if (op !== 1) return
            const { op: code, d } = JSON.parse(data)
            answer[code]?.(d)
        })
        const feed = (chunk) => {
            try {
                read(chunk)
            } catch {
                close(4002)
            }
        }
        send(8, { v: 8, heartbeat_interval: 13750 })
        if (head.length) feed(head)
        socket.on("data", feed)
    })
    return server
}
