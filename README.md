# PassTheAux

PassTheAux is a self-hosted group-listening system for Tidal. It lets a host display a shared room on a TV or desktop, invite guests via a QR code or link, and let guests add tracks directly to the Tidal playback queue.

Three cooperating components power a room:

| Component | Technology | Responsibility |
|---|---|---|
| [Host desktop client](passtheaux/) | Tauri 2, Svelte 5, Rust, TypeScript | Displays now-playing, QR code, room controls, and queue; sends playback commands |
| [Central server](passtheaux-server/) | Rust, Axum, Tokio, WebSocket | Manages rooms, guests, queue state, authentication, and Tidal catalog lookup |
| [TidaLuna bridge](plugin/) | TypeScript, TidaLuna APIs | Runs inside Tidal/TidaLuna and executes playback and queue commands |

## Features

- Start, end, regenerate, and lock a shared room with a six-character room code
- QR code and mobile-friendly guest join page (`/join?room=CODE`)
- Tidal catalog search (optional) plus direct Tidal URL / numeric track ID resolution
- Live now-playing metadata, progress tracking, guest count, and queue sync
- Queue limits, duplicate-track prevention, and per-guest add cooldowns
- Host controls for play/pause, skip, individual track removal, and clear queue (synced to Tidal)
- Automatic queue rollback when the bridge is offline, disconnects, or fails to remove a track
- Automatic host WebSocket reconnection
- Permanent TidaLuna auto-updating store URL via GitHub Releases
- Self-contained Docker Compose and native binary release archives
- Lyric scolling (only when lyrics page is open in Tidal (or atleast tidalfast where I tested.))

## How It Works

```text
                         WebSocket / HTTP
Guest mobile browser -----------------------> PassTheAux server
                                                     |
                                                     | room state & commands
                                                     v
Desktop host <--------------------------------> Axum server
                                                     ^
                                                     | WebSocket
                                                     |
TidaLuna / Tidalfast plugin <------------------------+
                                                     |
                                                     v
                                              Tidal playback
```

1. The desktop host connects to `/ws?role=host` using `HOST_TOKEN`.
2. The TidaLuna plugin connects to `/ws?role=bridge` using `BRIDGE_TOKEN`.
3. The host starts a room; the server generates a short room code and join URL.
4. Guests open `/join?room=CODE`, optionally set a display name, and add tracks.
5. The server validates requests and forwards `cmd_queue_add` to the bridge.
6. The bridge updates Tidal's queue via TidaLuna/Tidalfast and reports playback state changes back to the server.
7. Queue removals and clears wait for bridge acknowledgment and automatically roll back in the server queue if the bridge fails, rejects, or disconnects.

## Repository Layout

```text
.
├── passtheaux/           # Tauri desktop host
│   ├── src/              # SvelteKit frontend
│   └── src-tauri/        # Rust/Tauri backend
├── passtheaux-server/    # Axum HTTP & WebSocket server
│   ├── src/              # Server implementation
│   ├── static/join.html  # Mobile guest page
│   ├── Dockerfile        # Locked multi-stage Rust build
│   └── docker-compose.yml
├── plugin/               # TidaLuna / Tidalfast bridge plugin
│   └── src/              # Plugin config and Tidal adapter
├── .github/workflows/    # Automated release builds
├── LICENSE               # GNU AGPLv3
└── README.md
```

## Prerequisites

- **Server:** Rust stable with Cargo, or Docker / Docker Compose.
- **Desktop Host:** Node.js 24+, npm, Rust stable with Cargo, and platform Tauri 2 prerequisites (Windows: Microsoft C++ Build Tools + WebView2; Linux: WebKitGTK dev libraries).
- **Tidal Bridge:** A Tidal desktop installation supported by TidaLuna/Tidalfast with network access to the PassTheAux server.

## Quick Start

1. Configure and start the server.
2. Install the TidaLuna plugin from the release store URL and configure it.
3. Launch the desktop host, connect with `HOST_TOKEN`, and start a room.

### 1. Configure the Server

```powershell
cd passtheaux-server
Copy-Item .env.example .env
```

Generate two distinct, strong random secrets (one for `HOST_TOKEN`, one for `BRIDGE_TOKEN`):

```powershell
ruby -rsecurerandom -e 'puts SecureRandom.hex(32)'
```

Update `.env`:

```dotenv
BIND_ADDR=0.0.0.0:8787
PUBLIC_BASE_URL=https://aux.example.com
HOST_TOKEN=replace-with-a-long-random-host-secret
BRIDGE_TOKEN=replace-with-a-long-random-bridge-secret
```

`PUBLIC_BASE_URL` must be the browser-visible base URL used in QR codes and join links, with **no trailing slash**.

### 2. Run the Server

#### Docker Compose (Recommended)

You can run Docker Compose either from a cloned repository or directly from an extracted `passtheaux-server-v*-linux-x86_64.tar.gz` release archive (the archive includes `Dockerfile`, `docker-compose.yml`, `Cargo.toml`, `Cargo.lock`, `src/`, and `static/`). The image builds with `cargo build --release --locked` and binds to `127.0.0.1:8787`.

```bash
cd passtheaux-server
cp .env.example .env
# Edit HOST_TOKEN, BRIDGE_TOKEN, and PUBLIC_BASE_URL
docker compose up --build -d
```

#### Native Binary

```powershell
cd passtheaux-server
cargo run --release --locked
```

Verify the server is running:

```bash
curl http://127.0.0.1:8787/healthz
```

For public access, place the server behind a reverse proxy with HTTPS and WebSocket upgrade support enabled for `/ws`:

- HTTP/API: `https://aux.example.com`
- WebSocket: `wss://aux.example.com/ws`

### 3. Optional: Tidal Catalog Search

To enable text search and richer metadata, configure Tidal Developer API credentials:

```dotenv
TIDAL_CLIENT_ID=your-client-id
TIDAL_CLIENT_SECRET=your-client-secret
TIDAL_COUNTRY_CODE=US
```

If left empty, guests can still add tracks by pasting Tidal URLs or numeric track IDs.

### 4. Install and Configure the TidaLuna Bridge

#### Recommended: Auto-updating Release Store URL

Add this permanent store URL once in TidaLuna / Tidalfast so you never have to edit the URL between releases:

```text
https://github.com/Xyra404/PassTheAux/releases/latest/download/store.json
```

It always redirects to the latest GitHub release and serves unversioned `passtheaux-plugin.mjs` / `passtheaux-plugin.json` assets with updated version and hash metadata.

#### Manual / Local Build

```powershell
cd plugin
npm ci
npm run typecheck
npm run build
```

The bundle is written to `plugin/dist/index.mjs`.

#### Bridge Configuration

Configure the bridge via plugin settings or TidaLuna DevTools:

```javascript
configureBridge({
    serverUrl: "https://aux.example.com",
    bridgeToken: "replace-with-your-bridge-token",
    allowInsecure: false,
    debug: false
});
```

Set `allowInsecure: true` only for a trusted LAN/Tailscale connection using `http://` or `ws://`; the bridge token will be sent in plaintext.

Settings are persisted in local storage under `passtheaux-bridge:config`. Once connected, the bridge sends a now-playing snapshot and handles queue add, queue remove, skip, pause, resume, and play/pause toggle commands.

### 5. Start the Desktop Host

Install a release bundle from [GitHub Releases](https://github.com/Xyra404/PassTheAux/releases/latest), or run from source:

```powershell
cd passtheaux
npm ci
npm run tauri dev
```

In the desktop app:

1. Open **Settings** (or use the first-run form).
2. Enter your server URL (e.g. `https://aux.example.com`).
3. Enter the exact `HOST_TOKEN` from the server `.env`.
4. Optionally set **Public Join Base URL** if the guest URL differs from the API/WebSocket URL.
5. Toggle **Auto-connect on launch** if desired, then click **Save & Connect** and **Start Room**.

Host settings are stored in `settings.json` inside Tauri's application config directory. To build installers locally:

```powershell
cd passtheaux
npm ci
npm run tauri build
```

## Server Configuration

| Variable | Required | Default | Description |
|---|---:|---|---|
| `BIND_ADDR` | No | `0.0.0.0:8787` | Address and port the server listens on |
| `PUBLIC_BASE_URL` | No | `http://localhost:8787` | Browser-visible base URL used in QR codes and join links |
| `HOST_TOKEN` | Yes | — | Secret required for desktop host WebSocket auth |
| `BRIDGE_TOKEN` | Yes | — | Secret required for TidaLuna bridge auth |
| `ALLOWED_ORIGINS` | No | Empty | Comma-separated CORS origins |
| `TRUST_PROXY` | No | `false` | Trust only the explicitly selected proxy header below |
| `TRUST_PROXY_HEADER` | No | `none` | Trusted client IP header: `cf-connecting-ip`, `x-real-ip`, or `x-forwarded-for` |
| `TRUST_PROXY_HOPS` | For XFF | — | Number of trusted proxy hops, required when using `x-forwarded-for` |
| `TIDAL_CLIENT_ID` | No | Empty | Tidal Developer API client ID |
| `TIDAL_CLIENT_SECRET` | No | Empty | Tidal Developer API client secret |
| `TIDAL_COUNTRY_CODE` | No | `FR` | Tidal catalog market/country code |
| `MAX_QUEUE_LEN` | No | `50` | Maximum queued tracks (1–500) |
| `ADD_COOLDOWN_SECS` | No | `2` | Minimum seconds between adds per guest |
| `RUST_LOG` | No | `passtheaux_server=info,tower_http=info` | Tracing/logging filter |

Room and queue state are kept in memory. Restarting the server ends the active room, clears the queue, and disconnects clients.

## HTTP & WebSocket API

| Method | Path | Description |
|---|---|---|
| `GET` | `/healthz` | Server health, bridge connectivity, and room status |
| `GET` | `/join?room=CODE` | Mobile guest web interface |
| `GET` | `/api/room?room=CODE` | Current room snapshot |
| `GET` | `/api/search?room=CODE&q=QUERY` | Search catalog or resolve a Tidal URL/ID |
| `POST` | `/api/queue/add` | Add a track to the queue |
| `GET` | `/ws?role=host` | Host WebSocket (`HOST_TOKEN` Bearer auth) |
| `GET` | `/ws?role=bridge` | Bridge WebSocket (authenticates via bridge frame) |
| `GET` | `/ws?role=guest&room=CODE` | Guest WebSocket |

Example `POST /api/queue/add` body:

```json
{
  "room": "ABC234",
  "trackId": "123456789",
  "title": "Example Track",
  "artist": "Example Artist",
  "album": "Example Album",
  "coverUrl": "https://example.com/cover.jpg",
  "durationMs": 180000,
  "addedBy": "Guest Name",
  "clientId": "optional-unique-client-id"
}
```

## Development

```powershell
# Desktop host
cd passtheaux && npm ci && npm run check && npm run build

# TidaLuna plugin
cd plugin && npm ci && npm run typecheck && npm run build

# Server
cd passtheaux-server && cargo fmt --check && cargo check && cargo test
```

## Releases

Merging `dev` into `main` triggers `.github/workflows/release.yml`, which automatically:

- bumps the patch version from the latest `v*.*.*` tag
- builds the TidaLuna plugin (`store.json`, `passtheaux-plugin.mjs`, `passtheaux-plugin.json`, and a versioned `.zip`)
- builds Linux and Windows server binaries and packages the Linux archive with Docker Compose build sources (`Dockerfile`, `docker-compose.yml`, `Cargo.toml`, `Cargo.lock`, `src/`, `static/`)
- builds Linux and Windows Tauri desktop bundles
- publishes the GitHub Release with `SHA256SUMS.txt` and marks it as `latest`

## Security & Deployment Notes

- Keep `HOST_TOKEN` and `BRIDGE_TOKEN` private and distinct; both are verified with constant-time comparison.
- Use HTTPS/WSS outside trusted local networks and restrict `ALLOWED_ORIGINS` as needed.
- When using `TRUST_PROXY`, configure exactly the header your ingress overwrites. For `x-forwarded-for`, set `TRUST_PROXY_HOPS` to the number of trusted proxies. The ingress must overwrite the selected header, and direct access to the server origin must be blocked; otherwise clients can spoof their IP and bypass IP-based limits.
- Guest names, client IDs, track titles, artist names, and cover URLs are sanitized before storage/display.
- PassTheAux does not bypass DRM or download audio; it sends queue and playback commands through TidaLuna/Tidalfast.

## Troubleshooting

- **Desktop shows server offline:** Confirm `/healthz` responds, include `https://` or `http://` in the server URL, verify `HOST_TOKEN` matches, and ensure your reverse proxy forwards WebSocket upgrades on `/ws`.
- **Tidalfast bridge offline:** Confirm the plugin is loaded, `configureBridge()` was called with the matching `BRIDGE_TOKEN` and reachable `serverUrl`, and check the TidaLuna console for errors.
- **Queue removal or clear fails:** Confirm the bridge is online and running the latest plugin build. If a removal fails or times out, the server automatically restores the track to the host queue so it can be retried.
- **Guests cannot search by name:** Set `TIDAL_CLIENT_ID`, `TIDAL_CLIENT_SECRET`, and `TIDAL_COUNTRY_CODE` on the server; without them, paste Tidal URLs or numeric track IDs directly.
- **Docker Compose build fails on `Cargo.lock`:** Make sure `Cargo.lock` is present next to `Cargo.toml` and `Dockerfile` (both are included in new release archives).

## Contributing

1. Run the checks for any component you modify.
2. Keep WebSocket/HTTP message shapes in sync across `passtheaux/`, `passtheaux-server/`, and `plugin/`.
3. Do not commit `.env` files or real tokens.

## License

PassTheAux is licensed under the GNU Affero General Public License v3.0. See [LICENSE](LICENSE).