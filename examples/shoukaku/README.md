# Four actions with Shoukaku 4.3.0

Use your bot's Discord connector and its `manager` instance. The CommonJS
files open no connection when imported. They only need
Shoukaku 4.3.0. Do not log headers, full REST responses
or raw errors. The bench [runs these examples](../../crates/bench/examples.cjs)
with fake Discord events and the test's real servers.

## Empty channel

When the last listener leaves, keep the result of
`await empty.leave(manager, guildId)` in the guild's record. On return,
call `await empty.back(manager, channel, bookmark)` and clear the marker.
`channel` contains `guildId`, `channelId` and `shardId`. Serialize these commands
per guild and expire inactive records. [The player](empty.cjs) is removed
between the two calls. Live streams and unseekable tracks start again from zero.

## Restart and outage

Pass the options of [resume.cjs](resume.cjs) as soon as you create Shoukaku.
Keep the manager alive. A node that reconnects sends
`Session-Id` itself. The server must still have the session. In 4.3.0, `ready`
precedes the response to the request that enables resume.

Here is the wiring for an already connected player. `tracks` contains
tracks resolved by `node.rest.resolve`. The bot provides `onError`.

```js
const resume = require("./resume.cjs");
const queue = require("./restart.cjs");
const list = queue(player, tracks, onError);
await list.ready(false);
async function ready(name, resumed) {
  if (name !== player.node.name) return;
  if (!(await resume.reconcile(manager, name, resumed))) await list.ready(false);
}
const onReady = (name, resumed) => ready(name, resumed).catch(onError);
manager.on("ready", onReady);

async function stop() {
  manager.off("ready", onReady);
  await list.stop();
  await manager.leaveVoiceChannel(player.guildId);
}
```

If the service is still stopped at reconnection, Shoukaku ends up emitting
`disconnect` on the node and removes it from the manager. In 4.3.0, an error
on the first attempt stays remembered even if the next one succeeds in the same
loop. The example therefore limits this loop to one attempt. Also handle the
manager's `error` events. When your supervisor confirms that the
service is answering again, call `queue.restore(manager, optionsDuNoeud)`
with the same name, address and secret. The kept players are reattached
before `ready`. If the node is still present, this call does nothing.

The [player](restart.cjs) keeps in memory at most 50 tracks and the last
position received. The lag depends on `playerUpdateInterval`. Session
resume rereads the states without restarting the tracks. A new session receives
a single playback request with the bot's voice information. For a
manual stop, call `await stop()`. Closing the
bot loses the queue. With several guilds, install only one listener per
manager, reread the states once per node and go through its local queues.

## Upgrade

Create `const route = require("./upgrade.cjs")("old")` and pass
`nodeResolver: route.nodeResolver` in the options. Start the second server
at another address and call `manager.addNode` with its name, address
and the password provided by the environment. After its `ready`, call
`route.switchTo(manager, "new")`. Move no player.

Call `await route.drain(manager, "old", shutdown)` at the switchover and after
each end of queue followed by `leaveVoiceChannel`. Serialize arrivals and switchover.
`shutdown` tells your supervisor which service to stop. Grant no
Docker access to the bot. [This example](upgrade.cjs) uses the internal method
`cleanupWebsocket` of 4.3.0 to avoid automatic reconnection on removal.
Recheck it at each version change.
