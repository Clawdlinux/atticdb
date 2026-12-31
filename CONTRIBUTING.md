# Contributing to AtticDB

Thanks for helping. This file says how to propose a change and get it merged.

## Before you code

- AtticDB builds what users ask for. Before you start a feature, open an issue for it, or add a thumbs-up to an existing one.
- Use the [issue forms](https://github.com/Clawdlinux/atticdb/issues/new/choose) for a bug, a feature request or a question.
- Issues labeled [`waiting-for-users`](https://github.com/Clawdlinux/atticdb/labels/waiting-for-users) are ideas we parked until enough people want them. Thumbs-ups count.
- A bug report needs the `atticdb doctor` output. It holds no tokens.

## Docs

- Write for a person who has 1 minute. Say it once, in 1 place, and link to it.
- Don't commit work plans, agent reports or meeting notes. Put the decision in the [decision log](docs/design/0002-decision-log.md) and the rest in the pull request.
- Keep the README under 700 words.

## Your first change

1. Pick an issue labeled [`good first issue`](https://github.com/Clawdlinux/atticdb/labels/good%20first%20issue). Each one says where to start and when it's done. Comment that you're taking it.
2. Questions go to [Discord](https://discord.gg/nhDEvApTxq), [Discussions](https://github.com/Clawdlinux/atticdb/discussions), or the issue itself.
3. Build, then test only the crate you touch. A change to 1 crate usually needs 1 command:

```sh
rustup toolchain install                   # the pinned toolchain, with rustfmt and clippy
cargo test --locked -p atticdb-tape        # or atticdb-core, or atticdb
cargo fmt --all && cargo clippy --locked -p atticdb-tape --all-targets -- -D warnings
```

On an Apple M4, a fresh clone builds the `atticdb` tests in 12 s and runs them in 45 s, once the crates are downloaded.

Run the full list under [Build and test](#build-and-test) once, before you open the pull request.

Where the code lives, bottom up:

| Crate | What it is | Start reading |
|---|---|---|
| `atticdb-sys` | The few Win32 calls AtticDB needs, and the vector scan's AVX2 dot product. Only the dot product on other targets. | `src/win.rs`, `src/dot.rs` |
| `atticdb-tape` | The append-only log: group commit, CRC32C frames, recovery. | [README](crates/atticdb-tape/README.md), `src/dir.rs` |
| `atticdb-core` | Sessions, turns and keyed facts on top of the tape. | [README](crates/atticdb-core/README.md), `src/engine.rs` |
| `atticdb` | The server, the CLI and the MCP adapter. | [README](crates/atticdb/README.md), `src/client.rs`, `src/mcp.rs` |

The why behind the design is in [docs/design](docs/design). Start with [0001](docs/design/0001-architecture.md) and the [decision log](docs/design/0002-decision-log.md).

## Add an app

`atticdb connect <app>` writes AtticDB's MCP entry into an app's config. An app you use every day is a good first change, because you can test it for real.

It's a small change when the app keeps its servers under `mcpServers` in 1 strict JSON file. Cursor, Windsurf, Antigravity and Claude Desktop work that way. [#251](https://github.com/Clawdlinux/atticdb/pull/251) added 2 of them, so copy its shape. 1 app is about 55 changed lines, plus the READMEs.

1. Open an issue, or claim one. Link the app's own docs for the config path and format.
2. In `crates/atticdb/src/connect.rs`, add a `Harness` variant beside `Cursor`. The compiler then lists every `match` that needs it. It misses 6 places, so add it there too: `Harness::ALL` and `Harness::parse`, `ORDER` and the `matches!` for Cursor in `setup.rs`, `NEWER` in `doctor.rs`, and `APPS` in `cli.rs`.
3. In `detect`, name the app's config folder and its program on `PATH`.
4. Add the name to the usage text in `cli.rs`, and to both READMEs.
5. Add rows to the tables in `tests/it/connect.rs` and `tests/it/setup.rs`. No new test functions. Give `Plain::config` in `connect.rs` the app's path too, as its fallback is Claude Desktop's.
6. Run `cargo test --locked -p atticdb`. A few tests spell out the app list, in `src/cli.rs`, `src/connect.rs`, `tests/it/cli.rs` and `tests/it/studio.rs`. Add the app where they fail.
7. Try it on your machine: `connect`, restart the app, save a fact from a chat, then `disconnect`. Say in the pull request which app version and OS you used.

While you develop, keep your own config out of reach. On macOS and Linux:

```sh
env -u COPILOT_HOME -u CODEX_HOME -u CLAUDE_CONFIG_DIR -u GEMINI_CLI_HOME -u XDG_CONFIG_HOME \
  HOME=/tmp/attic-dev ATTICDB_HOME=/tmp/attic-dev/attic target/debug/atticdb connect <app>
```

This doesn't work on Windows, where apps are found through `USERPROFILE` and `APPDATA`. Point both at a temp folder there.

An app with another format takes more work. `jsonedit.rs` refuses comments, so AtticDB never rewrites such a file. Ask on the issue first.

## Setup

- Rust: [rust-toolchain.toml](rust-toolchain.toml) pins the version and adds rustfmt and clippy. Run `rustup toolchain install` in the repo, as CI does.
- Python 3 with pytest runs the Python client, research and installer tests. `python3 -m pip install -r clients/python/requirements-test.txt` installs the pinned pytest. CI uses Python 3.12.
- Node 20 or newer and npm run the TypeScript client tests.
- On Linux, CI also runs `shellcheck install.sh`.
- [ci.yml](.github/workflows/ci.yml) holds the exact commands CI runs. If this file and ci.yml differ, ci.yml wins.
- [TESTING.md](TESTING.md) says what gets a test and how to write it.

### Build and test

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace && cargo test --workspace --release
ATTICDB_SIM_SEEDS=2000 cargo test -p atticdb-tape --release --features sim --test sim
ATTICDB_SIM_SEEDS=2000 cargo test -p atticdb-core --release --features sim --test engine_sim
```

CI then runs the fault-injection, Python, research and installer tests:

```sh
python3 -m pip install -r clients/python/requirements-test.txt
cargo test -p atticdb --release --features fault-inject --test it -- --include-ignored
cargo build -p atticdb --release --features fault-inject
ATTICDB_BIN=target/release/atticdb python3 -m pytest clients/python/tests
(cd clients/typescript && npm ci && ATTICDB_BIN=../../target/release/atticdb npm test)
ATTICDB_BIN=target/release/atticdb python3 -m pytest tests/compat
python3 -m pytest research/ctxcache/tests
ATTICDB_BIN="$PWD/target/release/atticdb" python3 -m pytest research/locomo_retrieval/tests
ATTICDB_BIN=target/release/atticdb python3 -m pytest research/setup_eval/tests
ATTICDB_BIN=target/release/atticdb python3 -m pytest scripts/tests
shellcheck install.sh
```

Check Windows code from macOS or Linux with:

```sh
rustup target add x86_64-pc-windows-msvc
cargo clippy -p atticdb --target x86_64-pc-windows-msvc --features blake3/pure --all-targets --all-features -- -D warnings
```

`blake3/pure` skips blake3's C and assembly, which need a Windows C compiler. Never commit it.

## Pull requests

- Sign off every commit with `git commit -s`. The sign-off certifies the [Developer Certificate of Origin](https://developercertificate.org).
- Keep each pull request small, and add or update tests.
- CI must pass on Linux, macOS and Windows.
- Open an issue before you add a dependency. AtticDB keeps 6: blake3, crc32c, httparse, rustix, serde_json and windows-sys.
- A design change adds a row to the [decision log](docs/design/0002-decision-log.md).
- Fill in the pull request template, including the commands you ran.
- Docs follow 4 writing rules:
  - Short sentences, 20 words or fewer.
  - No em dashes.
  - Numbers as digits, such as "3 apps".
  - Plain words. No marketing terms.

## License

AtticDB is licensed under MIT OR Apache-2.0, at your option. See [LICENSE-MIT](LICENSE-MIT) and [LICENSE-APACHE](LICENSE-APACHE).

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in the work by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without any additional terms or conditions.
