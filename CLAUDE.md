# Wonsnap — notes for Claude Code

Pure-Rust tray screenshot + freeform annotation tool (winit 0.30 / wgpu 24 / egui 0.31).
The full build spec lives outside the repo; the invariants below are the ones that matter.

## Commands
- `cargo clippy --all-targets -- -D warnings` must stay clean
- `cargo test` — board math, coordinate transforms, rasterizer, SigV4 (AWS doc vectors)
- `RUST_LOG=wonsnap=debug cargo run -- [--board|--settings|--capture|--capture-fullscreen]`
  (flags open a window at launch; handy for screenshots/manual testing)

## Architecture invariants
- Main thread = winit `ApplicationHandler<AppEvent>` (`src/app.rs`). Background work
  (tray, hotkeys, tokio runtime) only talks to it via `EventLoopProxy<AppEvent>` (`events::post`).
- Every window is a `gfx::EguiWindow` (own wgpu device/surface). Dropping it frees all GPU
  memory — closing a window must drop it (`self.editor = None`, etc.).
- Editor never does I/O; it emits `EditorAction`s that `App` runs on the tokio runtime.
- Scene graph (`editor/board.rs`) is non-destructive; world units = logical points. Images keep
  full-res `raw` pixels; `export::flatten` renders at the highest image pixel density.
- Blur previews in the editor reuse the exporter (`export::blur_preview`) → WYSIWYG.
- Text uses egui's bundled proportional font for both UI and export (`export::FONT`) so metrics
  match; no separate font asset is shipped.
- xcap geometry: logical points on macOS, physical px elsewhere — normalized in `capture/mod.rs`.
- `unsafe` only in `src/platform/macos.rs`, each block with a `// SAFETY:` comment.
- Secrets only via `config::secrets` (OS keychain). Never add them to `AppConfig`.
- egui's bundled fonts lack many symbol glyphs: paint icons (see `editor/ui.rs::tool_button`)
  instead of using unicode icons; verify new glyphs visually.

## Cloud
- OAuth client IDs are user-provided (Settings) or baked at build time via
  `WONSNAP_GDRIVE_CLIENT_ID`, `WONSNAP_GDRIVE_CLIENT_SECRET`, `WONSNAP_ONEDRIVE_CLIENT_ID`.
- S3 SigV4 is hand-rolled in `cloud/s3.rs`; keep the AWS documentation test vectors passing.
