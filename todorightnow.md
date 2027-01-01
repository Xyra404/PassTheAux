# PassTheAux: Full Implementation, Wiring & Bug-Fix Specification

Apply these changes to the Axum server (`passtheaux-server`) and the TidaLuna bridge plugin so all implemented `TidalAdapter` features are wired end-to-end, all known bugs are fixed, and config/error handling are hardened. Use **4-space indentation** in all code.

**Implementation order:**
1. Wire protocol (`src/protocol.rs`, bridge `src/protocol.ts`)
2. Server state (`src/state.rs`)
3. Server HTTP, WebSocket, config, and entrypoint (`src/http.rs`, `src/ws.rs`, `src/config.rs`, `src/main.rs`)
4. Bridge adapter and entrypoint (`src/tidal-adapter.ts`, `src/index.ts`)
5. External file verification (`ws-client.ts`, `luna.d.ts`, Tauri host app, `static/join.html`, `.env`)

---

## 1. End-to-End Wire Contract

All new and previously unwired messages must match these exact JSON tag names and camelCase fields on both sides:

| Direction | `type` | Payload Fields | Handling / Ack |
| --- | --- | --- | --- |
| Bridge -> Server | `player_state` | `playerState: { volume: number\|null, muted: boolean\|null, shuffle: boolean\|null, repeatMode: "off"\|"all"\|"one"\|null }` | Stored in `RoomState.playerState`; broadcast on change |
| Host -> Server | `pause` | *(none)* | Forwards `cmd_pause` to bridge |
| Host -> Server | `play` | *(none)* | Forwards `cmd_play` to bridge |
| Host -> Server | `previous` | *(none)* | Forwards `cmd_previous` to bridge |
| Host -> Server | `seek` | `positionMs: number` (clamped `0..=21600000`) | Forwards `cmd_seek` (`{ positionMs }`) |
| Host -> Server | `set_volume` | `volume: number` (clamped `0..=100`) | Forwards `cmd_set_volume` (`{ volume }`) |
| Host -> Server | `toggle_mute` | *(none)* | Forwards `cmd_toggle_mute` |
| Host -> Server | `set_shuffle` | `enabled: boolean` | Forwards `cmd_set_shuffle` (`{ enabled }`) |
| Host -> Server | `set_repeat_mode` | `mode: "off"\|"all"\|"one"` | Forwards `cmd_set_repeat_mode` (`{ mode }`) |
| Host -> Server | `play_now` | `queueItemId: string` | Server looks up track ID -> sends `cmd_play_now` (`{ trackId, queueItemId }`); drains `0..=pos` on ack `ok: true` |
| Host -> Server | `reorder_queue` | `orderedQueueItemIds: string[]` (max 500) | Server validates IDs, maps to `trackId`s, saves rollback order -> sends `cmd_queue_reorder` (`{ orderedTrackIds, requestId }`); rolls back on ack `ok: false` |
| Bridge -> Server | `ack` | `action`, `queueItemId?`, `requestId?`, `ok`, `error?` | `requestId` correlates `cmd_queue_reorder`; `queueItemId` correlates queue item ops; all `!ok` acks emit `ServerMessage::Error` to hosts |

Also add `seekRevision?: number;` to `NowPlaying` in bridge `src/protocol.ts` to match the Rust struct.

---

## 2. Rust Server Changes

### `src/config.rs` (from `config_2.rs`)

* Replace silent `.unwrap_or(...)` fallbacks on invalid environment values with explicit `Result` errors (keep defaults only when unset or empty):
    * Add `parse_bounded_usize_env(name: &str, default: usize, min: usize, max: usize) -> Result<usize, String>` and `parse_bounded_u64_env(name: &str, default: u64, min: u64, max: u64) -> Result<u64, String>`.
    * `MAX_GUESTS`: `1..=1000`, default `DEFAULT_MAX_GUESTS` (`100`).
    * `MAX_QUEUE_LEN`: `1..=500`, default `50`.
    * `ADD_COOLDOWN_SECS`: `0..=MAX_ALLOWED_COOLDOWN_SECS` (`300`), default `2`.
    * `TIDAL_COUNTRY_CODE`: when set and non-empty, require exactly 2 ASCII alphabetic characters (uppercased); otherwise return `Err(...)`. Keep `"FR"` when unset.
* Keep `TRUST_PROXY_HOPS` validation requiring `>= 1` when `TRUST_PROXY_HEADER=x-forwarded-for` (the indexing fix belongs in `http.rs`).

### `src/protocol.rs` (from `protocol_3.rs`)

* Add `const MAX_REORDER_ITEMS: usize = 500;`.
* Add `RepeatMode` and `PlayerState`:
    ```rust
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "lowercase")]
    pub enum RepeatMode {
        Off,
        All,
        One,
    }

    #[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "camelCase")]
    pub struct PlayerState {
        #[serde(default, deserialize_with = "deserialize_opt_volume")]
        pub volume: Option<u8>,
        #[serde(default)]
        pub muted: Option<bool>,
        #[serde(default)]
        pub shuffle: Option<bool>,
        #[serde(default)]
        pub repeat_mode: Option<RepeatMode>,
    }
    ```
* Add deserializers:
    * `deserialize_volume` -> `u8` clamped with `.min(100)`.
    * `deserialize_opt_volume` -> `Option<u8>` mapped with `.min(100)`.
    * `deserialize_reorder_ids` -> deserializes `Vec<String>`, returns a serde error (`serde::de::Error::custom(...)`) if `len() > MAX_REORDER_ITEMS`, sanitizes each item with `sanitize_text(&s, MAX_ID_CHARS)`, and drops empty strings.
* Add `pub player_state: Option<PlayerState>,` to `RoomState`.
* Update `ServerMessage`:
    * Remove `#[allow(dead_code)]` from `CmdPause` and `CmdPlay`.
    * Add `CmdPrevious`, `CmdSeek { #[serde(rename = "positionMs")] position_ms: u64 }`, `CmdSetVolume { volume: u8 }`, `CmdToggleMute`, `CmdSetShuffle { enabled: bool }`, `CmdSetRepeatMode { mode: RepeatMode }`, `CmdPlayNow { #[serde(rename = "trackId")] track_id: String, #[serde(rename = "queueItemId")] queue_item_id: Option<String> }`, and `CmdQueueReorder { #[serde(rename = "orderedTrackIds")] ordered_track_ids: Vec<String>, #[serde(rename = "requestId")] request_id: String }`.
* Update `HostCommand`:
    * Add `Pause`, `Play`, `Previous`, `Seek { #[serde(rename = "positionMs", deserialize_with = "deserialize_clamped_ms")] position_ms: u64 }`, `SetVolume { #[serde(deserialize_with = "deserialize_volume")] volume: u8 }`, `ToggleMute`, `SetShuffle { enabled: bool }`, `SetRepeatMode { mode: RepeatMode }`, `PlayNow { #[serde(rename = "queueItemId", deserialize_with = "deserialize_id")] queue_item_id: String }`, and `ReorderQueue { #[serde(rename = "orderedQueueItemIds", deserialize_with = "deserialize_reorder_ids")] ordered_queue_item_ids: Vec<String> }`.
* Update `BridgeEvent`:
    * Add `PlayerState { #[serde(rename = "playerState")] player_state: PlayerState }`.
    * Add `#[serde(default, rename = "requestId", deserialize_with = "deserialize_opt_id")] request_id: Option<String>` to `BridgeEvent::Ack`.
* Add unit tests covering `BridgeEvent::PlayerState`, `BridgeEvent::Ack` with and without `requestId`, `HostCommand::Seek` clamping, `HostCommand::SetVolume` clamping, `HostCommand::ReorderQueue` length rejection, and `RepeatMode` lowercase serde.

### `src/state.rs` (from `state_3.rs`)

* **Clock-skew guard for `updated_at_ms`:**
    * Add `const MAX_CLOCK_SKEW_MS: u64 = 10_000;`.
    * Add `server_now_ms()` using `SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64`.
    * Add `normalize_updated_at_ms(raw: u64) -> u64`: if `raw == 0 || raw.abs_diff(now) > MAX_CLOCK_SKEW_MS`, return `now`, else return `raw`.
    * Apply it in both `update_now_playing()` and `update_playback_state()`.
* **Fix `clear_queue()` dropping items with `queue_item_id: None`:**
    * Currently `let Some(qid) = track.queue_item_id.clone() else { continue; };` silently drops tracks. Log a `warn!` and keep any such item (or assert/guarantee UUID assignment on every queue insertion) rather than dropping silently.
* **Add fields to `RoomStore`:**
    * `pub player_state: Option<PlayerState>` (default `None`; include in `build_room_state()`).
    * `pub pending_play_now: HashMap<String, String>` (`queue_item_id -> track_id`).
    * `pub pending_reorders: HashMap<String, Vec<String>>` (`request_id -> previous ordered queue_item_ids`).
* **Centralize bridge-disconnect cleanup:**
    * Add `fn handle_bridge_lost_locked(store: &mut RoomStore)` that sets `store.bridge = None`, sets `store.player_state = None`, calls `Self::restore_pending_removals_locked(store)`, clears `store.pending_play_now`, rolls back any pending reorders using saved ID order (preserving newly added tracks), and calls `Self::broadcast_locked(store)`.
    * Call it from `unregister_bridge()`, `send_to_bridge()`, `remove_track()`, `clear_queue()`, and `enqueue_track_inner()`.
    * In `end_room()`, also clear `pending_play_now` and `pending_reorders` (keep `player_state` since the bridge itself may still be connected).
* **Add `update_player_state(&self, player_state: PlayerState)`:**
    * Update `store.player_state = Some(player_state)` and broadcast only when `store.player_state.as_ref() != Some(&new_state)`.
* **Add `play_now(&self, queue_item_id: &str)`:**
    * Look up the track by `queue_item_id` in `store.queue`. Return early (sending `ServerMessage::Error` to hosts) if missing or bridge is offline.
    * Do **not** mutate `store.queue` optimistically; send `ServerMessage::CmdPlayNow { track_id, queue_item_id: Some(queue_item_id) }` and insert into `pending_play_now`.
    * On bridge disconnect in `tx.send(...)`, run `handle_bridge_lost_locked` and send an error to hosts.
* **Add `reorder_queue(&self, ordered_queue_item_ids: &[String])`:**
    * Require non-empty input and active bridge (otherwise emit `ServerMessage::Error` to hosts).
    * Build the new order from unique IDs present in `store.queue`, then append any remaining/newly added tracks in their existing relative order (prevents race failures if a guest adds a track mid-drag). Return early if the order did not change.
    * Save `previous_order: Vec<String>` of current `queue_item_id`s into `pending_reorders` under a fresh `request_id = Uuid::new_v4().to_string()`.
    * Apply the new order optimistically, send `ServerMessage::CmdQueueReorder { ordered_track_ids, request_id }`, and broadcast. If `tx.send` fails, rollback order and run `handle_bridge_lost_locked`.
    * Add helper `fn apply_queue_order_locked(store: &mut RoomStore, order_ids: &[String])` that places matching items in `order_ids` order and appends any unmatched items (e.g., concurrently added tracks) in their current relative order.
* **Update `handle_bridge_ack` signature and branches:**
    * Accept `request_id: Option<&str>`.
    * `cmd_play_now`: remove from `pending_play_now`. On `ok: true`, locate `queue_item_id` in `store.queue` and drain `0..=pos` (matching `TidalAdapter.playNow()` advancing `currentIndex` to `targetIdx` and skipping earlier upcoming items), then broadcast. (Note: if `playNow()` is later changed to splice instead of advancing `currentIndex`, drain only `pos` instead.) On `ok: false`, forward `ServerMessage::Error` to hosts.
    * `cmd_queue_reorder`: look up `request_id` in `pending_reorders`. On `ok: true`, remove entry and return. On `ok: false`, call `apply_queue_order_locked` with the saved `previous_order`, send `ServerMessage::Error` to hosts, and broadcast.
    * For other actions (`cmd_skip`, `cmd_previous`, `cmd_pause`, `cmd_play`, `cmd_toggle_play`, `cmd_seek`, `cmd_set_volume`, `cmd_toggle_mute`, `cmd_set_shuffle`, `cmd_set_repeat_mode`): on `ok: true` log and return; on `ok: false` log and send `ServerMessage::Error` to hosts **without** triggering an unnecessary `broadcast_locked` when the queue did not change.
* Add unit tests in `state.rs` for `normalize_updated_at_ms`, `apply_queue_order_locked` with concurrent additions, and `play_now` / `reorder_queue` ack handling.

### `src/http.rs` (from `http_3.rs`)

* **Critical bug fix — `forwarded_ip()` off-by-one:**
    ```rust
    fn forwarded_ip(headers: &HeaderMap, trusted_proxy_hops: usize) -> Option<IpAddr> {
        let idx = trusted_proxy_hops.checked_sub(1)?;
        let mut chain = Vec::new();
        for value in headers.get_all("x-forwarded-for").iter() {
            let raw = value.to_str().ok()?;
            for part in raw.split(',') {
                chain.push(part.trim().parse::<IpAddr>().ok()?);
            }
        }
        chain.iter().rev().nth(idx).copied()
    }
    ```
    With 1 proxy appending client IP (`X-Forwarded-For: <client>`), the old `.nth(1)` returned `None` (collapsing all users to `peer.ip()`) or returned a client-spoofed IP when a fake header preceded the real IP.
* **Update `http.rs` unit tests for 1-based hop counts:**
    * In `forwarded_for_selects_from_the_right_by_trusted_hops`, verify chain `192.0.2.99, 198.51.100.7, 198.51.100.8` returns `198.51.100.8` for `hops = 1` and `198.51.100.7` for `hops = 2`.
    * In `invalid_or_short_forwarded_for_uses_peer_ip`, verify `"198.51.100.7"` returns `peer().ip()` when `hops = 2` (too short) and `"198.51.100.7, not-an-ip"` returns `peer().ip()` for `hops = 1`.

### `src/ws.rs` (from `ws_3.rs`)

* **Immediate socket teardown on `WsOut::Close`:**
    * Update `spawn_writer` to return `(mpsc::UnboundedSender<WsOut>, tokio::sync::watch::Receiver<bool>, tokio::task::JoinHandle<()>)`:
        * Create `let (closed_tx, closed_rx) = tokio::sync::watch::channel(false);`.
        * In `WsOut::Close(reason)`, send the error JSON, send `Message::Close(None)`, call `let _ = ws_tx.flush().await;`, and `break`.
        * Before the writer task returns, call `let _ = closed_tx.send(true);`.
    * In `handle_host`, `handle_bridge` (Phase 1 **and** Phase 2), and `handle_guest`, wrap the `ws_rx.next()` timeout in a `tokio::select!` against `_ = closed_rx.changed() => break` so kicked/replaced sockets close immediately instead of idling for up to 90s (`IDLE_TIMEOUT`).
* **Exclude WS control frames from pre-auth message cap:**
    * In `handle_bridge` Phase 1, change:
        ```rust
        if !matches!(&msg, Message::Close(_) | Message::Ping(_) | Message::Pong(_)) {
        ```
        so WebSocket `Ping`/`Pong` frames don't exhaust `MAX_PREAUTH_MESSAGES` (`5`).
* **Wire new `HostCommand` arms in `handle_host`:**
    * Extract a local helper `forward_to_bridge(&state, msg: ServerMessage)` that sends `ServerMessage::Error { message: "Tidal bridge is not connected.".to_string() }` to hosts when `send_to_bridge` returns `false`.
    * Wire `Pause` -> `CmdPause`, `Play` -> `CmdPlay`, `Previous` -> `CmdPrevious`, `Seek { position_ms }` -> `CmdSeek { position_ms }`, `SetVolume { volume }` -> `CmdSetVolume { volume }`, `ToggleMute` -> `CmdToggleMute`, `SetShuffle { enabled }` -> `CmdSetShuffle { enabled }`, `SetRepeatMode { mode }` -> `CmdSetRepeatMode { mode }`.
    * Wire `PlayNow { queue_item_id }` -> `state.play_now(&queue_item_id).await`.
    * Wire `ReorderQueue { ordered_queue_item_ids }` -> `state.reorder_queue(&ordered_queue_item_ids).await`.
* **Wire new `BridgeEvent` handling in `handle_bridge` Phase 2:**
    * `BridgeEvent::PlayerState { player_state }` -> `state.update_player_state(player_state).await;`.
    * Pass `request_id.as_deref()` into `state.handle_bridge_ack(&action, queue_item_id.as_deref(), request_id.as_deref(), ok, error.as_deref()).await;`.

### `src/main.rs` (from `main_2.rs`)

* Warn at startup when only one of the two Tidal credentials is set:
    ```rust
    if config.tidal_client_id.is_some() ^ config.tidal_client_secret.is_some() {
        warn!("Only one of TIDAL_CLIENT_ID / TIDAL_CLIENT_SECRET is set; catalog search remains disabled until both are set");
    }
    ```
* Keep `build_html_csp()` as-is if `join.html` stays same-origin for HTTP API calls; only add the `http(s)://` origins from `allowed_origins` to `connect-src` if the guest page will ever make cross-origin `fetch()` calls.

---

## 3. TypeScript Bridge Changes

### `src/protocol.ts` (from `protocol.ts.txt`)

* Add `RepeatMode` and `PlayerState`:
    ```ts
    export type RepeatMode = "off" | "all" | "one";

    export interface PlayerState {
        volume: number | null;
        muted: boolean | null;
        shuffle: boolean | null;
        repeatMode: RepeatMode | null;
    }
    ```
* Add `seekRevision?: number;` to `NowPlaying`.
* Add to `ServerBridgeMessage`:
    ```ts
    | { type: "cmd_previous" }
    | { type: "cmd_seek"; positionMs: number }
    | { type: "cmd_set_volume"; volume: number }
    | { type: "cmd_toggle_mute" }
    | { type: "cmd_set_shuffle"; enabled: boolean }
    | { type: "cmd_set_repeat_mode"; mode: RepeatMode }
    | { type: "cmd_play_now"; trackId: string; queueItemId?: string }
    | { type: "cmd_queue_reorder"; orderedTrackIds: string[]; requestId?: string }
    ```
* Add to `BridgeEvent`:
    * `| { type: "player_state"; playerState: PlayerState }`
    * Optional `requestId?: string;` field on the `ack` variant.

### `src/tidal-adapter.ts` (from `tidal-adapter.ts_2.txt` / `_3.txt` — identical files)

* Import and re-export `PlayerState` and `RepeatMode` from `./protocol` instead of re-declaring them.
* **Fix `seek(positionMs)`:** pass `isSeek = true`:
    ```ts
    this.emitPlaybackState(clampedMs, true);
    ```
    Otherwise backward seeks exceed `SEEK_DRIFT_THRESHOLD_MS` (`1200` ms) with `!isSeek` and get silently dropped.
* **Fix `playbackControls/SEEK` interceptor target comparison:** compare `actualMs` against extrapolated `expectedMs` (not `this.lastEmitProgressMs`):
    ```ts
    const now = Date.now();
    const expectedMs = this.isPlaying
        ? this.lastEmitProgressMs + Math.max(0, now - this.lastEmitAtMs)
        : this.lastEmitProgressMs;
    const useTarget =
        targetMs !== undefined &&
        Math.abs(actualMs - expectedMs) < 500;
    this.lastInterceptSeekAtMs = now;
    this.emitPlaybackState(useTarget ? targetMs : actualMs, true);
    ```
* **Fix permanently disabled backward drift detection:**
    * Remove the blanket `(direction < 0 && seekInterceptAvailable)` suppression.
    * Promote `driftCandidate` and `lastInterceptSeekAtMs` to private class fields.
    * In `watcherTimer`, skip emitting drift if `now - this.lastInterceptSeekAtMs < WATCHER_INTERVAL_MS * 2`. Otherwise allow **both** forward and backward drift detection using the 2-tick confirmation window.
    * Reset `this.driftCandidate = null` in `attach()`, `onMediaTransition`, `emitPlaybackState()`, and the `unloads` disposal callback.
* **Mark confirmed forward jumps as seeks:** in `watcherTimer`, change `this.emitPlaybackState(actualMs, direction < 0);` to `this.emitPlaybackState(actualMs, true);` so `seek_revision` increments on forward seeks too.
* **Fix `getNowPlaying()` upward clamping:** add `private readFreshProgressMs(): number | null` returning `null` when neither `PlayState.currentTime` nor `playTime` is a finite number. In `getNowPlaying()`, use `readFreshProgressMs()` directly (clamped) when non-null so recent backward seeks are not pushed back forward; only extrapolate from `lastEmitProgressMs` when live time is unavailable.
* **Seed initial state in `attach()`:** add an async `seedInitialState()` guarded by `const seq = ++this.transitionSeq;` and `this.disposed`:
    * Read live play state (`isCurrentlyPlaying()`).
    * Attempt to read the currently loaded track from `@luna/lib` (`MediaItem.fromPlaybackContext()`, `PlayState.playbackContext.actualProductId`, or `elements[currentIndex]` from `readPlayQueue()`), guarded with `getFn` and `try/catch`.
    * Resolve track metadata, set `currentTrack` / `progressMs` / `lastEmitProgressMs` / `lastEmitAtMs`, and fire `onNowPlaying` + `onPlayerState` if a newer `onMediaTransition` has not already incremented `transitionSeq`.
* **Use live play state in `togglePlay()`:** add `private isCurrentlyPlaying(): boolean` reading `PlayState.playing` (boolean) or `PlayState.state === "PLAYING"`, falling back to `this.isPlaying`.
* **Prevent silent queue-order divergence in `enqueueTrack()`:** remove the silent `PlayState.playNext` fallback (it prepends to the front of Tidal's queue while `state.rs` pushes to the back). Throw an explicit error if no append-to-end API (`playLast`, `addToQueue`, `playQueue/ADD_LAST`) is available.

### `src/index.ts` (from `index.ts_2.txt`)

* **Send `ack` on playback command failures:** change `runPlaybackAction(action: string, fn: () => unknown)` so both synchronous throws and rejected Promises log a warning and send (unless `disposed`):
    ```ts
    client.send({
        type: "ack",
        action,
        ok: false,
        error: formatAckError(err)
    });
    ```
    (Optionally emit `ok: true` on success; `state.rs` handles both cleanly.)
* **Serialize queue mutations:** add a promise chain so concurrent queue commands execute in arrival order matching `state.rs`:
    ```ts
    let queueOpChain: Promise<void> = Promise.resolve();
    function enqueueSerial(task: () => Promise<void>): void {
        queueOpChain = queueOpChain.then(task, task);
    }
    ```
    Run `cmd_queue_add`, `cmd_queue_remove`, `cmd_play_now`, and `cmd_queue_reorder` through `enqueueSerial(...)`, and wrap `adapter.removeTrack`, `adapter.playNow`, and `adapter.reorderUpcoming` in `await Promise.resolve(...)` so Promise-returning `updatePlayQueue()` builds don't trigger unhandled rejections.
* **Wire `onPlayerState` and initial state emission:**
    * Pass `onPlayerState` inside `adapter.attach(...)`, gated by `if (disposed || !isAuthenticated) return;`.
    * On both `auth_ok` and `cmd_request_sync`, also emit:
        ```ts
        client.send({ type: "player_state", playerState: adapter.getPlayerState() });
        ```
* **Wire all remaining `ServerBridgeMessage` cases** (use exact `cmd_*` action names in acks):
    * `cmd_skip` -> `"cmd_skip"` -> `adapter.skip()`
    * `cmd_pause` -> `"cmd_pause"` -> `adapter.pause()`
    * `cmd_play` -> `"cmd_play"` -> `adapter.resume()`
    * `cmd_toggle_play` -> `"cmd_toggle_play"` -> `adapter.togglePlay()`
    * `cmd_previous` -> `"cmd_previous"` -> `adapter.previous()`
    * `cmd_seek` -> validate `typeof msg.positionMs === "number" && Number.isFinite(msg.positionMs) && msg.positionMs >= 0`, else send failure ack; call `adapter.seek(msg.positionMs)`
    * `cmd_set_volume` -> validate finite number; call `adapter.setVolume(msg.volume)`
    * `cmd_toggle_mute` -> `adapter.toggleMute()`
    * `cmd_set_shuffle` -> validate `typeof msg.enabled === "boolean"`; call `adapter.setShuffle(msg.enabled)`
    * `cmd_set_repeat_mode` -> validate `"off" | "all" | "one"`; call `adapter.setRepeatMode(msg.mode)`
    * `cmd_play_now` -> `enqueueSerial`, validate `isValidTrackId(msg.trackId)`, `await Promise.resolve(adapter.playNow(msg.trackId))`, send ack with `action: "cmd_play_now"`, `queueItemId: msg.queueItemId`, `ok: played`
    * `cmd_queue_reorder` -> `enqueueSerial`, validate `Array.isArray(msg.orderedTrackIds)` with `1..=500` valid IDs, `await Promise.resolve(adapter.reorderUpcoming(msg.orderedTrackIds))`, send ack with `action: "cmd_queue_reorder"`, `requestId: msg.requestId`, `ok: reordered`
* **Propagate `allowInsecure` on reconfiguration:** update `configureBridge()` so `client.updateConfig(currentConfig, { allowInsecure: currentConfig.allowInsecure })` (or reading `allowInsecure` inside `BridgeWsClient.updateConfig`) updates the flag after startup. Reset `isAuthenticated = false` in an `onClose` callback if `ws-client.ts` exposes one.

---

## 4. External Files to Verify / Update (Not Provided)

* **`ws-client.ts`:** ensure `updateConfig()` updates `allowInsecure`; consider adding `onClose` so `index.ts` resets `isAuthenticated = false` on disconnects; confirm `onCommand` handles rapid messages safely alongside `enqueueSerial`.
* **`luna.d.ts` (verify runtime contract):**
    * `VOLUME_IS_NORMALIZED` (`false` for `0..100`, `true` for `0..1`).
    * `PlayState.setShuffle(true, true)` second boolean parameter.
    * Whether `PlayState.updatePlayQueue({ currentIndex: targetIdx })` starts playback of the new track or only moves the cursor (if it does not start playback, call `PlayState.next()`/`play()` or verify in-client).
    * Whether `PlayState.updatePlayQueue()` returns `void` or `Promise<void>`.
    * Exact properties for `seedInitialState()` (`PlayState.playing`, `PlayState.state`, `PlayState.playbackContext`, `MediaItem.fromPlaybackContext`) and mute state (`muted` vs `mute`).
* **Tauri host app:** add UI/command senders for `pause`, `play`, `previous`, `seek`, `set_volume`, `toggle_mute`, `set_shuffle`, `set_repeat_mode`, `play_now`, and `reorder_queue`; render `state.playerState` from `state_sync`.
* **`static/join.html`:** optionally respect `seekRevision` when syncing the guest progress bar; `playerState` does not need to be exposed interactively to guests.
* **Deployment `.env`:** verify `TRUST_PROXY_HOPS` matches your actual proxy chain once `forwarded_ip()` is 1-based (`1` for a single reverse proxy, `2` for Cloudflare -> Nginx).

---

## 5. Verification Checklist

1. Run `cargo test` in `passtheaux-server` (confirms `forwarded_ip` 1-based tests, `protocol.rs` serde/clamping tests, and `state.rs` reorder/ack/clock-skew tests).
2. Run TypeScript typecheck and bridge build (`tsc --noEmit` + bundler) with zero errors across `protocol.ts`, `tidal-adapter.ts`, and `index.ts`.
3. Test live against Tidal:
    * Backward and forward seeks (both via Tidal UI scrubber and host `seek` command) update progress immediately and increment `seekRevision`.
    * Plugin hot-reload mid-track populates `nowPlaying` and `playerState` on `auth_ok`.
    * Rapidly enqueueing 3 tracks keeps identical order in `store.queue` and Tidal's upcoming queue.
    * `play_now` jumps to the chosen track and drains earlier upcoming entries on `ok: true`; `reorder_queue` updates order immediately and rolls back cleanly if the bridge returns `ok: false` or disconnects.
    * Host `regenerate_code` / `end_room` drops guest sockets immediately rather than waiting 90 seconds.