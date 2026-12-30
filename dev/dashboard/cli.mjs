// tools/dev <command>: sends one command to the running dashboard and prints its answer.
const r = await fetch("http://127.0.0.1:8088/api/command", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ line: process.argv.slice(2).join(" ") })
}).catch(() => {
    console.error("The dashboard does not answer. Start the stack with: tools/dev up")
    process.exit(1)
})
const { ok, text } = await r.json()
console.log(text)
process.exit(ok ? 0 : 1)
