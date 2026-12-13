# AGENTS.md

This file provides guidance to coding agents working in this repository.

## Project Overview

WeiBack-rs is a desktop application for backing up Weibo (Chinese microblog) data. Version 0.3.1, Apache 2.0 licensed.

The GPUI native frontend (`gpui-app`, binary `weiback-gpui`) is the sole frontend; the legacy Tauri frontend (`tauri-app/`) has been removed.

## Build Commands

### Rust workspace (members: `weiback`, `weiback-player`, `tools`, `gpui-app`)
```bash
cargo fmt --all                 # 提交前必跑，见下方 Conventions
cargo build
cargo check -p gpui-app
cargo test -p weiback local_ # filter matches `local_tests::` in the test path; `real_tests` need a live Weibo login and are skipped
cargo clippy -- -D warnings
cargo build --release
```

### GPUI app
```bash
cargo run -p gpui-app
```

## Architecture

### Workspace members
- `weiback` — Core Rust library (the engine, UI-agnostic)
- `weiback-player` — livephoto 播放内核（ffmpeg 子进程 → RGBA 帧流）。**不依赖 gpui/tokio**：
  节拍（`Player::tick`/`next_deadline`）、帧所有权（`Frame::into_rgba`）、失败分类
  （`Failure`/`FailureKind`）都在 crate 内定死，换解码/时间轴实现不改调用方。见 `weiback-player/NOTES.md` D13
- `gpui-app` — GPUI native frontend. Binary `weiback-gpui`
- `tools` — `db-upgrade-tool` binary for migrating v0.2.x databases

### GPUI backend bridge (`gpui-app/src/backend/`)

The UI never touches `Arc<Core>` directly. All backend access goes through **command objects** on an actor channel:

- `BackendOp` — one struct per backend operation (`backend/op.rs`). Each op declares its own `timeout()`, `needs_session()` and (via `StartTask`) "enqueue only" semantics. Adding an operation = adding a struct + a call site — no enum variant, no forwarding method, no dispatch arm.
- `BackendClient` (a `Global`, `Clone`) — one entry point: `client.call(QueryPosts { query }).await`. Replies are type-erased (`Box<dyn Any + Send>`) and downcast to the op's `Output`; mismatch surfaces as `BackendError::Protocol`.
- `StartTask(TaskRequest)` — the 11 long-running tasks collapse into this single op ("enqueue then return; progress via events"). It calls `Core::start_task`, the only long-task entry; per-variant type/title/total live in `TaskRequest::task_meta`.
- `actor_loop` (on the multi-thread tokio runtime from `runtime.rs`) — bounded command queue (`CMD_QUEUE`), per-op `tokio::time::timeout`, and `catch_unwind` supervision: a panic fails that one request and flips status to `BackendStatus::Crashed` instead of killing the actor. Timeouts must live here — the GPUI foreground executor has no tokio reactor.
- Session gating — only ops whose `needs_session()` is true wait for the startup `login_with_session` restore; image/DB queries no longer queue behind it.
- `BackendEvent` (`TaskUpdated` / `TaskError` / `DownloaderStatus` / `Status`) — pushed from listeners over an **unbounded** mpsc (events must not be dropped; producers are Core callbacks that cannot block) and pumped back to the UI thread by `ui_bridge.rs`.
- `BackendStatus` is no longer a startup-only snapshot: `Status` events update `TaskMonitor`, and the status bar reads it (a crash shows "后端异常（需重启）").
- `ui_bridge.rs` owns the UI policy: event pump, notifications, fade ticker, initial sync. The `backend/` tree contains no `Window`/`Notification` code — keep it that way.
- `TaskErrorType` distinguishes `DownloadMedia` / `Favorite` / `Post` / `Other`, so notifications no longer report "media download failed" for a failed unfavorite.
- **Config writes** go through `SaveConfig { core, thumb }` — core config and the `[ui]` thumb-cache triple are persisted in **one** store write ("persist first, then apply"; a failed write leaves disk, memory and `Core` untouched). `SetDarkMode` is a separate one-field update.

### Conventions

- **Always run `cargo fmt --all` before committing.** The repo is formatted as a whole; PRs that skip it produce whole-file diffs on the next touch.
- Keep the layering rules green (see *GPUI frontend patterns → Layers*).
- Pure logic belongs in a testable module (`state.rs` / `form.rs` / `model.rs`), not inline in `render`/`update` code.

### GPUI UI framework facts (verified, non-obvious)

- Only depend on `gpui-kit = "0.7"` (it re-exports the matching GPUI as `gpui_kit::*`); never add a separate `gpui` dependency (dual-version type conflicts). Icon-rich components need `gpui-kit-assets::AllAssets`.
- The underlying GPUI is the `gpui-pre` fork, NOT `gpui 0.2`: `AsyncApp::update` / `read_global` return values directly (not `Result`); `AsyncApp` is `!Send` (cannot move into `tokio::spawn` — pump the other direction instead); `AnyWindowHandle` is `Copy + Send`.
- Window-close veto exists: `window.on_window_should_close(cx, |window, cx| -> bool)` is synchronous — return `false` to cancel a platform close request (open a confirm dialog first; async work cannot run inside). The app owns the `Quit` action (`cmd-q`/`alt-f4`) and the last-window-quit policy (`cx.on_window_closed` → `cx.quit()` when `cx.windows()` is empty). See `gpui-app/src/close_guard.rs`.
- `Entity::update` returns `R` directly; only `WeakEntity::update` returns `Result`. `Context::subscribe` handlers take 4 args `(view, entity, event, cx)`; `subscribe_in` takes 5 (adds `window`).
- **`cx.notify()` only repaints views.** gpui's repaint decision keys off the dispatch tree: `prepaint_view` registers a view node only for an entity that implements `Render` *and* is inserted as an element, and `mark_view_dirty` walks that path. A plain entity (one whose `render`-like method is called by a parent inside its own `render`) can notify until the world ends: observers fire and the window is marked dirty, but nothing is redrawn — this is what made livephoto "decode fine, never move" (see `weiback-player/NOTES.md` K14). Corollary: a parent re-render does **not** re-run a child view's `render` (prepaint is cached per view), so pass-in state must call `cx.notify()` on the child when it changes.
- `Image` for `img()` is built from raw bytes: `Image { format, bytes, id }` where `format` is the `ImageFormat` enum defined in gpui-pre and re-exported by gpui-kit — map from `image::ImageFormat` explicitly after `image::guess_format`.
- `ref/` contains upstream sources for reference (Zed monorepo, gpui-kit stories). Prefer the stories (`ref/gpui-kit/crates/story/...`) over guessing component APIs.

### Data flow
```
[GPUI views/components]
        |  BackendClient (Global) --call(op)--> actor_loop (tokio, bounded)
        |  <------------------ oneshot reply --------
        |  <--- BackendEvent (mpsc) --- listeners --- progress/errors/status
                            |
                     Arc<Core> (actor-owned)
                            |
                  [Core library (weiback/)]
                           ├── CoreBuilder  — constructs everything
                           ├── Core          — main orchestrator
                           ├── TaskManager   — tracks running tasks (only 1 active at a time)
                           ├── TaskHandler   — executes concrete tasks
                           ├── PostProcesser — downloads media + inserts posts
                           ├── ApiClient     — fetches Weibo API
                           ├── StorageImpl   — SQLite via sqlx + sea-query
                           ├── ExporterImpl  — HTML export via Tera templates
                           ├── MediaDownloader — concurrent media download manager
                           └── ImageValidator — detects deleted image placeholders
```

### Key entry points
| File | Purpose |
|---|---|
| `gpui-app/src/main.rs` | GPUI entry. stdout tracing init, `gpui_kit::init`, `init_backend`, event pump, window open. `mod backend`, `mod close_guard` live here |
| `gpui-app/src/backend/` | Bridge: `op.rs` (command objects), `client.rs` (`call`), `actor.rs` (queue/timeout/panic supervision), `event.rs`, `error.rs` (`BackendError`) |
| `gpui-app/src/ui_bridge.rs` | UI policy for backend events: pump, notifications, fade ticker, initial task sync |
| `gpui-app/src/close_guard.rs` | Close intercept: `CloseGuard` global + confirm dialog; wired to `on_window_should_close` / `Quit` / `on_window_closed` in `main.rs` |
| `gpui-app/src/config.rs` | `AppConfig` (`core` + `ui` sections) + lossy migrations. `config::store` (`ConfigStore`) owns the single runtime copy: `update()` clones → atomic write (tmp+rename) → swap only on success |
| `gpui-app/src/acl.rs` | Anti-corruption layer: the **only** file importing `weiback::models::{Post, UrlStruct}`. Flattens `PostInfo` into `CardData` once at card creation |
| `gpui-app/src/app.rs` | `WeibackApp` root entity (composition root): page dispatch + sidebar state + `on_nav` callback |
| `gpui-app/src/nav.rs` | Leaf module: `NavPage` + `PAGES` metadata table (nav title / heading / icon). One row per page — never re-list pages elsewhere |
| `gpui-app/src/prefs.rs` | Leaf module: `UiConfig` (persisted `[ui]` section) + the runtime snapshot for thumb cache (`thumb()`). Single source of truth |
| `gpui-app/src/runtime.rs` | Leaf module: the process-wide tokio runtime handle (`handle()`) used by both `backend` and `thumb_disk` |
| `gpui-app/src/views/` | 7 pages. Three heavy ones are split by responsibility — `explorer/` (`mod.rs` state, `state.rs` filters→`PostQuery`, `ops.rs` query+batch actions, `render.rs` widgets), `settings/` (`mod.rs` lifecycle+fields, `form.rs` pure validation/dirty/to-config, `ops.rs` load/save, `render.rs`), `failures/` (`mod.rs` state + retry/clear, `render.rs` + pure label/age helpers). The other four are single files: `online_backup`, `manage`, `user`, `about` (+ `common` helpers) |
| `gpui-app/src/components/` | `task_monitor` (global task/downloader state + `has_pending`), `sidebar` (takes `SidebarModel` + `OnNav`, knows no page), `async_image` (image entity; refresh policy via `ImageLoadObserver`), `post_card/`, `user_selector`, `lightbox`, `image_loader`/`image_cache`, `rich_text` (callback-driven), `video_player` (livephoto playback view over `weiback-player`), `ui`, plus `logo`/`thumb_disk`/`user_avatar` |
| `weiback/src/builder.rs` | `CoreBuilder::new(config).build()` returns `(Arc<Core>, DownloaderWorker)`; the media downloader is wired with the failed-media recorder |
| `weiback/src/media_failure.rs` | Failed-media list: `MediaSpec` (download identity), JSON store, `MediaFailureRecorder` used by the downloader worker |

### GPUI frontend patterns
- **State**: per-view Entities + `BackendClient` global. No router library: `WeibackApp.current: NavPage` + match.
- **Async**: `cx.spawn` (foreground, futures need not be `Send`) + `AsyncApp::update` / `AnyWindowHandle::update` to get a `Window` for notifications.
- **Errors**: `notify_error` / `notify_success` / `notify_info` in `ui_bridge.rs` (kit `Notification`); they take `impl Display`.
- **Lists**: `ScrollableElement` trait (`.overflow_y_scrollbar().id(..)`) + theme `ScrollbarMode::Scrolling` set in `main.rs`. Explorer waterfall = explicit columns + round-robin (flex-wrap aligns rows; true masonry needs manual columns).
- **Selects**: kit `Select` (`SelectState::new(vec, Some(IndexPath::default().row(i)))` + `subscribe_in` on `SelectEvent::Confirm`); borderless in-input variant via `.appearance(false)` as `Input::prefix` (see form story).
- **API layer**: `BackendClient::call(op)` only. Views must re-resolve user input inside submit continuations (never trust debounced hints — 300ms race).
- **Close intercept**: `TaskMonitor::has_pending` (in-progress task or active/queued downloads) drives `close_guard.rs`; no file saving on exit is needed — config/session/DB are all write-through (`SaveConfig`/`SetDarkMode` persist via the actor, session on login, SQLite per batch).
- **Config**: `AppConfig { version, core, ui }` file IO lives only in `config.rs`; the runtime copy is `config::store::ConfigStore` (single writer, atomic persist, swap-on-success). The `[ui]` shape + its runtime snapshot live in `prefs.rs`. UI code never writes files directly.
- **Layers**: `components` must not import `crate::app`, `prefs`/`nav`/`runtime` are leaves, `image_loader`/`rich_text` must not know `post_card`, `backend/` carries no `Window`/`Notification`, `Post`/`UrlStruct` may only be imported by `acl.rs`, and `weiback/src/storage*` must not mention `TaskContext` (media ops take `&StoragePaths`). Check these before committing UI changes.
- **Failed media page**: `views/failures/` reads the list through `BackendClient` (`call(ListFailedMedia)` / `call(ClearFailedMedia)`, retry via `call(StartTask(TaskRequest::RetryFailedMedia))`), reloads when `TaskMonitor` goes busy → idle, and drives the sidebar badge via `FailuresView::count()`.

### Data directory, config, failed-media list

- `weiback::Config` has ONE user-facing path setting: `data_dir` (plus optional `db_name`, file name only). Everything else derives from it — `db_path()`, `session_path()`, `picture_path()`, `video_path()`, `failed_media_path()`. Avoid adding further user-facing absolute-path fields (`dev_mode_out_dir` under `dev-mode` and the UI-level `thumb_cache_dir` are the existing exceptions).
- Legacy split paths (`db_path` / `picture_path` / `session_path`) are migrated on load (`gpui-app/src/config.rs::migrate_split_paths`): `data_dir` = parent of the old `picture_path` (pictures are stored with relative paths, so the root must not change), `db_name` = old db file name, old session file copied over. An old `video_path` is not read; it is re-derived from `data_dir`.
- The failed-media list lives in `<data_dir>/failed_media.json`, deliberately NOT in SQLite: the DB is the user's backup archive, this file is transient runtime state that can be deleted at any time.
- Downloads record success/failure at the worker's result sink (`DownloaderWorker::run`), not in `PostProcesser` — backups finish before in-flight downloads do.
- Retrying goes through `TaskRequest::RetryFailedMedia` and waits per item (`download_media_with_result`), so progress matches the list state.

### Database
SQLite via `sqlx` + `sea-query`. Migrations in `weiback/migrations/` are embedded and applied at runtime via `sqlx::migrate!()` (`weiback/src/storage/database.rs`).

### External dependency
`weibosdk-rs` from Shapooo/weibosdk-rs fork — handles Weibo session, login, and API calls.

## Notable Build-time Behavior

- `weiback/build.rs` scans `resources/samples/invalid/` at compile time and generates perceptual hash constants (`INVALID_HASHES`, `SAMPLE_GRAY_MIN`, `SAMPLE_GRAY_MAX`) into `invalid_consts.rs` (written to `OUT_DIR`). These are used by `image_validator` to detect "image deleted" placeholders. Reruns when that directory changes.
- HTML export templates in `weiback/templates/` are embedded with `include_str!` and parsed by `tera` on first use (`weiback/src/html_generator.rs`), not at build time.

## Dev-mode Feature

Add `"dev-mode"` to `rust-analyzer.cargo.features` in VS Code settings (already configured in `.vscode/settings.json`). This exposes `DevApiClient` which saves raw Weibo API responses for debugging.

## Logging

GPUI app: stdout via `tracing_subscriber::fmt` (no log file).

## CI/Releases

GitHub Actions (`release.yml`) builds GPUI installers/binaries (`publish-gpui`) + `db-upgrade-tool` (`upload-db-upgrade-tool`) on git tags matching `v[0-9]+.*`. Releases page: https://github.com/Shapooo/weiback-rs/releases

## Database Upgrade for v0.2.x Users

Users coming from v0.2.x must run the `db-upgrade-tool` binary (available on the releases page) from the same directory as their old `weiback.db` before using v0.3.x.
