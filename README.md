# my-buddy-matt

Media streaming and recommendation project.

## Container image

The app ships as a single self-contained container (Rust + axum + SQLite, with
embedded templates and static assets). Images are published to GitHub Container
Registry for `linux/amd64` and `linux/arm64`:

```sh
docker pull ghcr.io/loomybunny/my-buddy-matt:latest
```

### Run with Docker

Mount your music folder read-only at `/music` and a writable data directory at
`/data`. The app makes no outbound network calls and never writes to the music
folder.

```sh
docker run --rm \
  --name my-buddy-matt \
  -p 8080:8080 \
  -v /path/to/your/music:/music:ro \
  -v my-buddy-matt-data:/data \
  ghcr.io/loomybunny/my-buddy-matt:latest
```

Open <http://localhost:8080>. The data volume holds the SQLite database
(`app.db`), so the default Host User and later data survive container restarts.

### Run with Docker Compose

Edit `docker-compose.yml` so `./music` points at your music folder, then:

```sh
docker compose up -d
```

### Configuration

| Environment variable | Default  | Purpose                                         |
| -------------------- | -------- | ----------------------------------------------- |
| `MUSIC_DIR`          | `/music` | Read-only folder containing the Library's files |
| `DATA_DIR`           | `/data`  | Writable folder for the SQLite database         |
| `PORT`               | `8080`   | HTTP listen port (publish the same port on the host) |

## Development

Requires Rust (the container build uses `rust:1.88-bookworm`).

```sh
cargo test
```

Integration tests in `tests/app_shell.rs` boot the real binary against temporary
music and data directories and exercise it through HTTP.

### Container smoke test

Builds the image and verifies the empty-library page, the read-only music mount,
and persistence of the default Host User across a container restart:

```sh
./scripts/container-smoke-test.sh
```

To test an already-pulled image instead of rebuilding:

```sh
SKIP_BUILD=1 IMAGE=ghcr.io/loomybunny/my-buddy-matt:latest ./scripts/container-smoke-test.sh
```

### Browser smoke test

With Firefox and geckodriver installed, this boots the real app and checks the
persistent volume/mute controls in headless Firefox. It covers active playback,
keyboard input, native volume events, narrow layouts, HTMX navigation and reload
persistence, invalid or blocked browser storage, and verification that volume
changes do not request the audio again or modify Media Files. The debug binary is rebuilt automatically so embedded assets are current;
set `SKIP_BUILD=1` to reuse an existing build.

```sh
python3 scripts/browser-smoke-test.py
```

Set `BIN=/path/to/my-buddy-matt` to test a different binary.
