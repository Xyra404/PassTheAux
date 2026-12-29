# PassTheAux Desktop Host

The desktop host is a Tauri 2 application with a Svelte 5 frontend. It manages PassTheAux rooms and displays live playback and queue state.

See the [project README](../README.md) for architecture, server setup, bridge setup, configuration, and deployment details.

## Development

```powershell
npm ci
npm run tauri dev
```

## Checks and Build

```powershell
npm run check
npm run build
npm run tauri build
```

Desktop bundles are created below `src-tauri/target/release/bundle/`.

## Configuration

The app connects to the server using:

- Server URL
- Host token matching `HOST_TOKEN` on the server
- Optional public join base URL
- Optional auto-connect on launch

Settings are stored in Tauri's application config directory in `settings.json`.
