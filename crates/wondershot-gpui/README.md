# WonderShot native desktop preview

The GPUI app uses the 0.2.6 Bifrost tokens, Inter and JetBrains Mono, and the existing WonderShot glyphs. The native shell follows the shipped title bar, icon-and-label toolbar, canvas, properties panel, zoom strip, and filmstrip.

## Run

From the repository root with Rust 1.95 or later:

```sh
cargo +1.95.0 run --locked --manifest-path crates/wondershot-gpui/Cargo.toml -- --library "$(mktemp -d)"
```

Use a scratch library while exercising the preview. Pass `--edit FILE` to open a fixture, `--import FILE…` to import media, or `--capture`, `--fullscreen`, and `--quit` to drive the running native app. Reuse the same library argument to address that instance. The app can also open the installed WonderShot library and settings when launched without an override.

On Linux, install GStreamer development libraries, fontconfig, FreeType, XCB and xkbcommon development libraries, including `libxkbcommon-x11-dev` on Debian and Ubuntu. The app uses Vulkan, a session D-Bus and the desktop screenshot and screen-cast portals. Video processing uses the existing FFmpeg binaries. Playback audio uses `ffplay` where available. Background removal uses the existing ONNX Runtime setup.

The GPUI git revision includes native Wayland file drag. WonderShot stages an outgoing copy so a drop cannot move the capture out of the library. A video with unapplied blur edits is rendered before it can leave the app. If that render outlasts the drag gesture, drag again after **Video is ready to drag** appears.

Use `--self-check` and `--media-check` for headless diagnostics. The [Linux packaging instructions](../../packaging/gpui/README.md) cover the Debian preview and registration for Microsoft browser sign-in.

## macOS preview

The GPUI macOS preview workflow on `gpui-rewrite` builds an Apple silicon DMG and an Intel DMG as Actions artifacts. It installs as **Wondershot**, replaces the existing macOS app, and uses the existing Wondershot settings and capture library. The DMG is ad-hoc signed for testing. Install it by opening the DMG and dragging the app to Applications.

To build and run it from source on a Mac, select Xcode with the macOS 26 SDK. The workflow uses Xcode 26.3. Run these commands from the repository root:

```sh
rustup toolchain install 1.95.0 --profile minimal
xcrun -sdk macosx metal --version || xcodebuild -downloadComponent MetalToolchain
cargo +1.95.0 run --locked --manifest-path crates/wondershot-gpui/Cargo.toml
```

Install FFmpeg with `brew install ffmpeg` to try video playback and editing. The optional `macos-preview` feature keeps explicitly isolated source builds on a separate settings file and capture folder; packaged builds do not enable it.

## Existing captures

The still editor reads and writes WonderShot version 1 sidecars with their editable base images. It renders the outgoing PNG during autosave. Unknown sidecar versions and unsupported data are preserved, with editing blocked where saving could discard metadata.

Video blur drafts use the capture's `.wondershot` directory. The Tauri build from this branch copies existing WebView drafts there on launch and writes later edits to the same format. Run that build once before switching an existing library to GPUI.

## Cutover evidence

See [PARITY.md](PARITY.md) for rendered evidence and the remaining platform work. Tauri continues to be the shipping build while the native platform checks are open.
