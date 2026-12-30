---
name: clinkstone-plugin
description: Use when adding a music site to Clinkstone, or when writing, changing, porting or debugging a plugin - anything in plugins/, a .wasm module, plugin_sdk, a Java plugin to replace - or when a module answers "Plugin source unavailable", "Plugin source failed", "Invalid manifest or domains" or "describe failed".
---

# Write a source plugin

A native plugin adds one site: it turns an identifier into tracks, then a track into an audio address or a search elsewhere (`mirror`). The server does the rest. The contract and its limits are in `docs/native-plugins.md`: read it first.

A filter, a route or an event cannot be a native plugin. The table at the end of that page gives the other paths.

## 1. Before any code, answer four questions

Put this table, filled in, at the top of your report. Working code does not replace it.

| Question                        | Evidence to give                                                                                              | Ask the person before you continue when                              |
| ------------------------------- | ------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------- |
| Do the terms allow it?          | link and date of the terms you read, the sentences on servers, bots, streaming, monitoring and commercial use | a sentence forbids it or is unclear, or you found no terms           |
| Whose key?                      | none, or a setting each server owner fills in with their own                                                  | it needs an account, a payment, or a key found on the web            |
| Where does the sound come from? | the final host and format of one real audio address, or `mirror`                                              | it is encrypted (DRM): only `mirror` is possible, never a decryption |
| Is it worth it?                 | ten varied real titles, how many load, and for a `mirror` how many find the same recording                    | fewer than five out of ten: do not write the plugin                  |

What binds the server owner goes in `docs/operations.md`, as for Audius. If the terms forbid monitoring, exclude the source in `tools/watch/watch.py`, as for Audius.

## 2. Write it

Start from `plugins/audius`, not from `example-source`: its logic runs in ordinary tests. Then register the crate everywhere:

- `plugins/Cargo.toml` (`members`) and `plugins/Cargo.lock`
- `tools/build-sources` (list of modules)
- `Dockerfile` (`COPY` lines of `audit-plugins`)
- `docs/native-plugins.md`, `docs/operations.md` (installation), `docs/inventory/70-additions.md` (behavior and its test)

Check it as CI does, from the root of the repository:

```sh
tools/cargo fmt --all --check --manifest-path plugins/Cargo.toml
tools/cargo test --locked --manifest-path plugins/Cargo.toml
tools/cargo clippy --locked --release --manifest-path plugins/Cargo.toml --target wasm32-unknown-unknown -- -D warnings
```

What the compiler does not tell you:

- **One bad track rejects the whole answer.** Clean or skip each one: title and author up to 1024 bytes, `uri` and `artworkUrl` valid or absent, `length` never negative, 500 tracks at most.
- **A declared domain sends you all its addresses.** Answer `pass` for those that are not pages of the site, or direct links to its files stop working.
- **Redirects need their domain too.** `curl -sIL` on a real audio address shows them all. A wildcard covers only what the site itself controls.
- **The track comes back from the client, who can change it.** In `open`, check the shape of the identifier, then ask the site again whether it may be played.
- **`changed` is your alarm.** A title that does not exist is `empty`. An answer you no longer recognize is `changed`, never `empty`: otherwise a broken site looks like a search without result. Some sites answer 200 with the error in the body.

## 3. Try it for real

```sh
tools/dev status 5                              # REAL Discord: people listen, ask first
tools/dev up                                    # if nothing runs yet
tools/dev plugin <crate> '<prefix>search:words' # builds, checks, loads it alone in the server
tools/dev play '<link or search>'; sleep 10; tools/dev status 6
```

If the site needs a key, the person writes it in `dev/config/application.yml`, under `plugins.<name>`: Git ignores this file. Never print it. Without a key, the real answers of the site are untested: say so first in the report.

`plugin check` stops when the audio opens: only `play` proves that it decodes. 50 packets per second is perfect sound.

It is done when these have played or answered on the real site, a few seconds each and without hurry:

- ten different titles, with every audio format the plugin can return
- a search, and each kind of link it accepts
- a seek in the middle of a title
- a title that does not exist and one that is refused

Say in the report which ones you did not try.

## 4. When it fails

`tools/dev play` prints the reason. `tools/dev logs warn` shows the rest.

| Message                                | Usual cause                                                                                                                                                                                            |
| -------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `Plugin source unavailable.`           | your module broke the contract: request to an undeclared host, refused header, invalid track, trap, too much computing. After five in a row it is suspended for one minute: wait before you test again |
| `Plugin source failed.` with `network` | the site took more than 5 s, or redirected to an undeclared host                                                                                                                                       |
| `Not a valid URL.` when playing        | the audio address redirects to an undeclared host, or from `https` to `http`                                                                                                                           |
| `Plugin HTTP response exceeds 1 MiB.`  | ask the site for fewer fields or a smaller page                                                                                                                                                        |
| `Invalid manifest or domains`          | uppercase letter, port, `*.com`, prefix without its final `:`                                                                                                                                          |
| `Duplicate plugin or source name`      | two files of the same plugin in `pluginsDir`                                                                                                                                                           |

## Port a Java plugin

Record first what the original, unmodified plugin answers next to the real Lavalink, then write one line per behavior in `docs/inventory/`. The original is right, even when it looks wrong. Check its license before you read its code, and never decompile it.
