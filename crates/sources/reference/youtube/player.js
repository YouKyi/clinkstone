// Written for the bench: the smallest player that yt-dlp/ejs knows how to solve.
// It restores `n` by reversing it, and the signature by reversing it without its last two characters.
var _yt_player = {}
;(function (g) {
    var window = this
    var config = { signatureTimestamp: 20802001 }
    function Address() {
        this.fields = {}
    }
    Address.prototype = {
        get(name) {
            return this.fields[name]
        },
        set(name, value) {
            this.fields[name] = value
        },
        clone() {
            return this
        },
        restore() {
            if (this.fields.n) this.fields.n = [...this.fields.n].reverse().join("")
        }
    }
    function open(url, name, signature) {
        const address = new Address()
        address.set("alr", "yes")
        if (signature) {
            const text = [...decodeURIComponent(signature)].slice(0, -2).reverse().join("")
            address.set(name, encodeURIComponent(text))
        }
        return address
    }
})(_yt_player)
