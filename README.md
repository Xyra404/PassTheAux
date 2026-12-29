# PassTheAux

PassTheAux is a local/hosted group-listening system for Tidal. It lets a host display a shared room on a TV or desktop, invite guests through a QR code or room link, and let guests add tracks to the Tidal playback queue.

The project contains three cooperating components:

| Component | Technology | Responsibility |
|---|---|---|
| [Host desktop client](passtheaux/) | Tauri 2, Svelte 5, Rust, TypeScript | Shows the active track, QR code, room state, and queue; sends playback commands |
| [Central server](passtheaux-server/) | Rust, Axum, Tokio, WebSocket | Manages the room, guests, queue, authentication, and Tidal catalog lookup |
| [TidaLuna bridge](plugin/) | TypeScript, TidaLuna APIs | Runs inside Tidal/TidaLuna and forwards playback and queue commands |

## Features

- Start, end, regenerate, and lock a shared room
- Generate a six-character room code and public join URL
- QR code and mobile browser join page for guests
- Search the Tidal catalog or add tracks with a Tidal URL or track ID
- Live now-playing, playback progress, guest count, and queue updates
- Queue limits and guest add cooldowns
- Duplicate-track prevention
- Host controls for play/pause, skip, remove, and clear queue
- Automatic host WebSocket reconnection
- Optional Tidal Developer catalog search
- Docker and native binary/server release options

## How It Works

```text
                         WebSocket / HTTP
Guest mobile browser -----------------------> PassTheAux server
                                                     |
                                                     | room state and commands
                                                     v
Desktop host <--------------------------------> Axum server
                                                     ^
                                                     | WebSocket
                                                     |
TidaLuna/Tidalfast plugin <-------------------------+
                                                     |
                                                     v
                                              Tidal playback
```

1. The desktop host connects to the server using `HOST_TOKEN`.
2. The TidaLuna plugin connects using `BRIDGE_TOKEN`.
3. The host starts a room. The server creates a short room code and join URL.
4. Guests open the join page, optionally enter a name, and add tracks.
5. The server validates the request and sends the track to the connected bridge.
6. The bridge asks TidaLuna/Tidalfast to append the track to the playback queue.
7. Playback and room state are broadcast to the host and guests.

## Repository Layout

```text
.
├── passtheaux/           # Tauri desktop host
│   ├── src/              # SvelteKit frontend
│   └── src-tauri/        # Rust/Tauri backend
├── passtheaux-server/    # Axum HTTP and WebSocket server
│   ├── src/              # Server implementation
│   └── static/join.html  # Mobile guest page
├── plugin/               # TidaLuna bridge plugin
│   └── src/              # Plugin configuration and Tidal adapter
├── .github/workflows/    # Automated release builds
├── LICENSE               # GNU AGPLv3
└── README.md
```

## Prerequisites

### Server

- Rust stable with Cargo
- Docker or Docker Compose (optional)

### Desktop Host

- Node.js 24 or newer
- npm
- Rust stable with Cargo
- Platform Tauri dependencies:
  - Windows: Microsoft C++ Build Tools and WebView2
  - Linux: packages required by Tauri, including WebKitGTK development libraries
- Tauri 2 support for the target platform

### Tidal Bridge

- A Tidal desktop installation supported by TidaLuna/Tidalfast
- A TidaLuna-compatible plugin environment
- Access to the PassTheAux server

## Quick Start

The normal deployment flow is:

1. Configure and start the server.
2. Install/build the TidaLuna bridge and connect it to the server.
3. Start the desktop host and connect it using the server URL and host token.
4. Start a room and share the generated QR code or link.

### 1. Configure the Server

```powershell
cd passtheaux-server
Copy-Item .env.example .env
```

Generate two strong, independent secrets:

```powershell
# Run once for each token, or use a separate cryptographically secure generator.
ruby -rsecurerandom -e 'puts SecureRandom.hex(32)'
```

Set at least `HOST_TOKEN` and `BRIDGE_TOKEN` in `.env`. Never reuse the same value for both.

```dotenv
BIND_ADDR=0.0.0.0:8787
PUBLIC_BASE_URL=https://aux.example.com
HOST_TOKEN=replace-with-a-long-random-host-secret
BRIDGE_TOKEN=replace-with-a-long-random-bridge-secret
```

`PUBLIC_BASE_URL` must be the browser-visible base URL used in QR codes and join links. It must not have a trailing slash.

### 2. Run the Server

#### Native binary

```powershell
cd passtheaux-server
cargo run --release
```

The server listens on `0.0.0.0:8787` by default.

#### Docker Compose

The included Compose configuration binds the container to `127.0.0.1:8787` on the host.

```powershell
cd passtheaux-server
Copy-Item .env.example .env
# Edit HOST_TOKEN and BRIDGE_TOKEN, and configure PUBLIC_BASE_URL
docker compose up --build -d
```

Check the service:

```powershell
curl http://127.0.0.1:8787/healthz
```

For internet access, place the server behind a reverse proxy that provides HTTPS and secure WebSocket support:

- HTTPS: `https://aux.example.com`
- WebSocket: `wss://aux.example.com/ws`

The desktop client accepts an HTTP/HTTPS server URL and converts it to the matching WS/WSS endpoint.

### 3. Configure Optional Tidal Catalog Search

To enable catalog text search and richer track metadata, add Tidal Developer credentials:

```dotenv
TIDAL_CLIENT_ID=your-client-id
TIDAL_CLIENT_SECRET=your-client-secret
TIDAL_COUNTRY_CODE=US
```

Leave both credential fields empty to use link/ID-only mode. In this mode guests can still search for pasted Tidal URLs or numeric track IDs.

### 4. Build and Configure the TidaLuna Bridge

```powershell
cd plugin
npm ci
npm run typecheck
npm run build
```

The production bundle is written to `plugin/dist/index.mjs`.

Load the built plugin through the TidaLuna/Tidalfast plugin workflow used by your installation. Before connecting, configure the bridge from TidaLuna DevTools or application code:

```javascript
configureBridge({
    serverUrl: "https://aux.example.com",
    bridgeToken: "replace-with-your-bridge-token",
    debug: false
});
```

The bridge configuration is stored in browser/local storage under:

```text
passtheaux-bridge:config
```

The bridge sends a now-playing snapshot after connection and automatically reports subsequent playback and state changes. It also handles queue add, skip, pause, resume, and play/pause toggle commands.

> The exact TidaLuna queue API can vary by Tidalfast/TidaLuna build. The adapter contains fallbacks for `playLast`, `addToQueue`, `playNext`, and the Redux `playQueue/ADD_LAST` action.

### 5. Start the Desktop Host

```powershell
cd passtheaux
npm ci
npm run tauri dev
```

In the desktop application:

1. Open **Settings** or enter the first-run connection form.
2. Enter the public server URL, for example `https://aux.example.com`.
3. Enter the exact `HOST_TOKEN` configured on the server.
4. Optionally set **Public Join Base URL** if the join domain differs from the WebSocket/API server URL.
5. Enable **Auto-connect on launch** if desired.
6. Select **Save & Connect**, then **Start Room**.

The host stores settings in Tauri's application config directory in `settings.json`.

To build a desktop installer:

```powershell
cd passtheaux
npm ci
npm run tauri build
```

Bundles are written below `passtheaux/src-tauri/target/release/bundle/`.

## Server Configuration

| Variable | Required | Default | Description |
|---|---:|---|---|
| `BIND_ADDR` | No | `0.0.0.0:8787` | Address and port used by the server process |
| `PUBLIC_BASE_URL` | No | `http://localhost:8787` | Public browser base URL used in QR codes and join links |
| `HOST_TOKEN` | Yes | None | Secret required for desktop host WebSocket connections |
| `BRIDGE_TOKEN` | Yes | None | Secret required for TidaLuna bridge authentication |
| `ALLOWED_ORIGINS` | No | Empty | Comma-separated CORS origins; use `*` only when appropriate |
| `TIDAL_CLIENT_ID` | No | Empty | Tidal Developer API client ID |
| `TIDAL_CLIENT_SECRET` | No | Empty | Tidal Developer API client secret |
| `TIDAL_COUNTRY_CODE` | No | `FR` | Tidal catalog market/country code |
| `MAX_QUEUE_LEN` | No | `50` | Maximum queue length; valid range is 1–500 |
| `ADD_COOLDOWN_SECS` | No | `2` | Minimum seconds between adds by the same guest |
| `RUST_LOG` | No | `passtheaux_server=info,tower_http=info` | Rust tracing/logging filter |

The server currently stores room and queue state in memory. Restarting the server:

- ends the active room
- clears the queue
- disconnects hosts and guests
- requires the host to start a new room

## HTTP API

| Method | Path | Description |
|---|---|---|
| `GET` | `/healthz` | Server health and bridge/room status |
| `GET` | `/join?room=CODE` | Mobile guest page |
| `GET` | `/api/room?room=CODE` | Current room snapshot |
| `GET` | `/api/search?room=CODE&q=QUERY` | Search the Tidal catalog or resolve a track ID |
| `POST` | `/api/queue/add` | Add a track to the queue |
| `GET` | `/ws?role=host` | Host WebSocket; requires Bearer host token |
| `GET` | `/ws?role=bridge` | Bridge WebSocket; authenticates with a bridge frame |
| `GET` | `/ws?role=guest&room=CODE` | Guest WebSocket |

Example queue request:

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

## Security and Deployment Notes

- Keep `HOST_TOKEN` and `BRIDGE_TOKEN` private.
- Use HTTPS/WSS for deployments outside trusted local networks.
- Restrict the Docker port or place the service behind a reverse proxy and firewall.
- Set `ALLOWED_ORIGINS` to the intended origins when cross-origin browser access is required.
- Host and bridge authentication use constant-time token comparison.
- Guest names, client IDs, title fields, artist fields, and cover URLs are sanitized before storage or display.
- `/join` and its HTTP API are separate from host/bridge WebSocket authentication.
- This project does not add DRM bypass or playback/download functionality; it sends queue and playback commands through TidaLuna/Tidalfast integrations.

## Development

### Desktop Checks

```powershell
cd passtheaux
npm ci
npm run check
npm run build
```

### TidaLuna Plugin Checks

```powershell
cd plugin
npm ci
npm run typecheck
npm run build
```

### Server Checks

```powershell
cd passtheaux-server
cargo fmt --check
cargo check
cargo test
```

## Releases

Pulling or merging a `dev` branch into `main` triggers `.github/workflows/release.yml`.

The workflow:

- calculates the next patch version from the latest `v*.*.*` tag
- builds the TidaLuna plugin
- builds Linux and Windows server binaries
- builds Linux and Windows Tauri bundles
- generates SHA-256 checksums
- publishes a GitHub release with all assets

Release assets include plugin archives/bundles, server archives, desktop installers, and `SHA256SUMS.txt`.

## Troubleshooting

### Desktop reports the server is offline

- Confirm the server is running and `/healthz` responds.
- Use `https://` or `http://` in the desktop server setting, not a bare hostname.
- Confirm the desktop host token exactly matches `HOST_TOKEN`.
- For reverse proxies, confirm WebSocket upgrades are enabled for `/ws`.

### Tidalfast reports offline

- Confirm the plugin is loaded and `configureBridge()` has been called.
- Confirm `bridgeToken` exactly matches `BRIDGE_TOKEN`.
- Confirm `serverUrl` uses the publicly reachable server origin.
- Check TidaLuna console output for queue API or authentication errors.

### Guests cannot search or add by track name

Set `TIDAL_CLIENT_ID`, `TIDAL_CLIENT_SECRET`, and `TIDAL_COUNTRY_CODE` on the server. Without Tidal API credentials, guests can paste Tidal URLs or track IDs.

### Track metadata does not resolve

Confirm the guest supplied a valid Tidal track link or numeric track ID. Catalog lookup failures can still leave a fallback track entry that can be added by ID.

## Contributing

Bug reports and pull requests are welcome. Before submitting a change:

1. Run the targeted checks for the component you changed.
2. Preserve existing WebSocket and HTTP message shapes unless the change intentionally updates all three components.
3. Document environment or setup changes in this README.
4. Do not commit `.env` files or real tokens.

## License

PassTheAux is licensed under the GNU Affero General Public License v3.0. See [LICENSE](LICENSE).
