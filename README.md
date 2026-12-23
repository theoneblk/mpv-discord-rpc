# mpv-discord-rpc

A lightweight Rust daemon that shows what you're watching in `mpv` as Discord Rich Presence, with optional Sonarr/Radarr lookups to display proper show/episode and movie titles.

## Features

- Polls `mpv`'s IPC socket for the current media title, path, playback position, duration, and pause state.
- Displays rich presence with elapsed/remaining time when duration is known.
- Optionally resolves the playing file against Sonarr (`S01E02 · Episode Title`) or Radarr (`Movie Title (Year)`) so the title shown matches your media library instead of the raw filename.
- Automatically reconnects to Discord with exponential backoff if the client is closed or restarted.
- Exits automatically if its parent process exits (Windows and Linux).
- Runs as a single instance; launching a second copy exits immediately.

## Configuration

Settings are read from environment variables, falling back to a `.env` file placed next to the executable (or the current directory). See `.env.example`:

| Variable | Required | Description |
| --- | --- | --- |
| `DISCORD_APP_ID` | Yes | Discord application ID used for Rich Presence. |
| `MPV_SOCKET` | Yes | mpv's IPC socket. On Windows, a pipe name (e.g. `mpvsocket` → `\\.\pipe\mpvsocket`). On Linux, an absolute path, or a bare name resolved under `/tmp` (e.g. `mpvsocket` → `/tmp/mpvsocket`). |
| `SONARR_URL` / `SONARR_API_KEY` | No | Enables Sonarr lookups for TV episodes. |
| `RADARR_URL` / `RADARR_API_KEY` | No | Enables Radarr lookups for movies. |

If `DISCORD_APP_ID` / `MPV_SOCKET` are present in `.env` or the environment at build time, `build.rs` bakes them in as defaults; runtime values always take precedence. Settings are read from a `.env` next to the executable, then from the current directory.

## Building

Requires a stable Rust toolchain (`rustup`/`cargo`).

```sh
make build          # build for the host platform
make test           # run the test suite
make build-linux     # cross-compile for x86_64-unknown-linux-musl
make build-windows   # cross-compile for x86_64-pc-windows-gnu
make build-all       # build both targets above
make clean           # remove build artifacts
```

Cross-compilation targets are installed automatically via `rustup` as needed. Building for `x86_64-unknown-linux-musl` from a Debian/Ubuntu host additionally requires the `musl-tools` package; building for `x86_64-pc-windows-gnu` requires `gcc-mingw-w64-x86-64`.

## Running

```sh
./target/release/mpv-discord-rpc
```

Start `mpv` with an IPC socket matching `MPV_SOCKET`, e.g. with `MPV_SOCKET=mpvsocket`:

```sh
mpv --input-ipc-server=/tmp/mpvsocket some-file.mkv   # Linux
mpv --input-ipc-server=mpvsocket some-file.mkv        # Windows
```

The daemon exits when its parent process exits, so launch it from the shell or program whose lifetime it should follow.

### Administrator access on Windows

If Discord runs as administrator, Windows blocks non-administrator programs from its Rich Presence pipe. The daemon therefore asks for administrator access (UAC) each time it starts; mpv itself does not need it. If you decline, the daemon keeps running and works as long as Discord is not running as administrator.

The elevated copy does not inherit environment variables set only in the launching process, so put settings (including `RUST_LOG=debug` for verbose logs) in the `.env` next to the executable. Its log is printed by the original process.

## Development

```
src/main.rs            daemon entry point and event loop
src/modules/mpv.rs     mpv IPC: property observation over the socket
src/modules/arr.rs     Sonarr/Radarr lookups (run on a worker thread)
src/modules/presence.rs  what to show, and when to update Discord
src/modules/discord.rs Discord IPC connection with backoff
src/modules/elevate.rs relaunch as administrator (Windows)
tests/modules/         integration tests mirroring src/modules/
```

Run the tests with `cargo test`. They use local fake mpv sockets and fake Sonarr/Radarr HTTP servers; no network, Discord, or mpv needed.
