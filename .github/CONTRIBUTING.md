# Contributing

Bug reports, ideas and pull requests are welcome. Code, comments, documentation and commit messages are in English. Issues in French are fine too. For a vulnerability, follow [SECURITY.md](SECURITY.md) instead of opening an issue.

## In short

1. For a large change, open an issue first, so that we agree before you write it.
2. Fork the repository and start a branch from `dev`: `git switch -c my-change origin/dev`.
3. Install the hooks once: `pre-commit install`.
4. Make one change, with its test, and [try it](#try-your-change).
5. Open the pull request **against `dev`**. GitHub suggests `main`: change it in the "base" menu. If you forget, we change it for you.

## The reference

The real Lavalink 4.3.0 is authoritative, not its documentation or a hunch. When in doubt, run it and see what it answers.

- Image: `ghcr.io/lavalink-devs/lavalink:4.3.0@sha256:8fa81eeb4d7599536a4dfc2a4f1faab1b963280f63ae8c96805bc48672a85a8d`
- Expected behavior, line by line, with its evidence: [docs/inventory](../docs/inventory/README.md).
- Design: [docs/design.md](../docs/design.md). The first criterion is negligible memory and CPU use.

## Build and test

Clone the repository with Git: the scripts need it, a ZIP archive is not enough. After that Docker is enough, Rust does not have to be installed. The first run builds the toolchain image.

```sh
tools/cargo fmt --check
tools/cargo clippy --locked --all-targets -- -D warnings
tools/cargo test --locked
tools/deny
docker build -t clinkstone:dev . && tools/check-image
```

`LVRS_CPUS` sets the number of processors (3 by default). The tools prefix their variables with `LVRS_` and their containers with `lvrs-`. The [comparison bench](../crates/bench/README.md) runs the real Lavalink next to ours on an isolated network. Some of its profiles need files you download yourself, in `.refs/` or the directory given by `LVRS_REFS` and `LVRS_SHOUKAKU`. The YouTube and SoundCloud benches need a modified Lavalink image that is not published (`lvrs-ref-bot`): the maintainer runs them for you.

## Hooks before each commit

[pre-commit](https://pre-commit.com/#install) formats and checks the files of each commit. It needs Python, and downloads the other tools itself, pinned in [.pre-commit-config.yaml](../.pre-commit-config.yaml).

```sh
pipx install pre-commit   # or: brew install pre-commit
pre-commit install        # once per clone
pre-commit run --all-files
```

| Files                                       | Tool                                                    |
| ------------------------------------------- | ------------------------------------------------------- |
| Rust                                        | rustfmt, through `tools/cargo`                          |
| JavaScript, CSS, HTML, JSON, YAML, Markdown | prettier                                                |
| Python                                      | ruff                                                    |
| Shell                                       | shellcheck                                              |
| Guides                                      | typos                                                   |
| All                                         | trailing spaces, end of file, forgotten merge conflicts |

When a hook changes a file, the commit stops: read the change, `git add` it and commit again. The hooks are a convenience, CI runs the same checks.

## Try your change

```sh
tools/dev up
tools/dev play clair de lune
```

This starts your server with a fake Discord and a dashboard on <http://127.0.0.1:8088>, to listen, send commands, read the logs and compare with the real Lavalink. No Discord account is needed. After a change, run `tools/dev restart`. See [dev/README.md](../dev/README.md).

## Where your change goes

Every change goes to `dev` first. Nobody pushes to `dev` or `main` directly. A pull request from `dev` to `main` then prepares each release, merged with a merge commit so that both branches keep the same history. Release candidates such as `1.1.0-rc.1` are published from `dev`.

## What GitHub checks

A pull request only runs the checks for its files ([tools/changes](../tools/changes)). Everything runs on `dev` and `main`, every Monday and before a release. No check needs an account or a token, so everything works from a fork. The repository has no secrets, and CI rejects a workflow that would use one.

| Check                                    | In a pull request                                        | On your machine                                                |
| ---------------------------------------- | -------------------------------------------------------- | -------------------------------------------------------------- |
| Secrets                                  | always                                                   | `tools/scan secrets`                                           |
| Hooks                                    | always                                                   | `pre-commit run --all-files`                                   |
| Format, clippy, tests                    | if the code changes                                      | the commands above                                             |
| WebAssembly modules                      | if `plugins/` changes                                    | `tools/cargo test --locked --manifest-path plugins/Cargo.toml` |
| Dependency vulnerabilities and licenses  | if a `Cargo.toml`, a `Cargo.lock` or `deny.toml` changes | `tools/deny`                                                   |
| Image build and startup                  | if the server or the image changes                       | `docker build -t clinkstone:dev . && tools/check-image`        |
| Vulnerabilities and secrets in the image | never                                                    | `tools/scan image clinkstone:dev`                              |
| Development stack                        | if `dev/` changes                                        | `tools/dev test`                                               |
| Workflows (actionlint, zizmor, plumber)  | if `.github/` or a CI tool changes                       | `tools/scan workflows`                                         |
| Renovate settings                        | if `.github/renovate.json` changes                       | `tools/scan renovate`                                          |

`ok` sums it all up: it is the only required check. Renovate proposes the updates, no need to open them by hand.

## Rules

**Evidence.** A behavior is done when a test compares it with the real Lavalink. No figure without a measurement. In the pull request, say what you ran, what is not done and what differs.

**Code.** The simplest solution that respects the reference behavior. No abstraction for a single use. A comment explains why, not what. API error messages keep Lavalink's exact text.

**Security.** Everything that comes from the network is hostile, including the answers of sites and voice servers.

- Every read has a maximum size, every wait a timeout, every queue a bound.
- Passwords and tokens are compared in constant time, and never appear in a log or an error message.
- Requests to an address given by a client go through the project's only protected HTTP client.
- `unsafe` is forbidden in every crate, except in `plugins/sdk/src/lib.rs`, which only runs in the WebAssembly sandbox.
- No `panic` reachable from an input: a parser returns an error.

**Dependencies.** Accepted licenses: MIT, Apache-2.0, BSD, ISC, Zlib, Unicode, Unlicense, CDLA-Permissive-2.0 (see [deny.toml](../deny.toml)). Discuss any other license first. No paid service.

**Borrowed code.** Only bring code you have the right to publish under Apache 2.0. If it comes from another project, say which one and complete [NOTICE](../NOTICE).
