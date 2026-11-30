# WonderShot native parity

The released Tauri 0.2.6 package is the interaction reference. The Bifrost tokens in `src/lib/styles`, bundled fonts, and existing glyphs are the visual reference. The editor comparison used the same capture, version 1 sidecar, filmstrip contents, and 1100 × 720 client size.

| Workflow | GPUI implementation | Verification |
| --- | --- | --- |
| Shell and library | Title bar, toolbar and overflow, properties, zoom, filmstrip, import, folder watching, selection, pins, copy, Save As, reveal, and Trash. Arrow keys advance the filmstrip. Keyboard focus styles, shortcut tooltips, and accessible control names are present. | X11 screenshots cover dark, light, narrow, and overflow layouts. Keyboard navigation was exercised in a three-file library. Linux AT-SPI reports the toolbar and window controls, Settings dialog, inputs, and checkboxes. |
| Capture | Capture opens the region selector directly. Capture, Record, Cancel, and the region size appear on the selection bar. Other capture modes are available from the adjacent menu. Linux uses KDE workspace capture where eligible, with portal and single-display fallbacks. | A test portal captured the isolated X11 desktop. Selecting and saving a 430 × 245 region produced a PNG with zero differing pixels against the selected source crop. Live KDE and mixed-DPI monitor geometry remain to be verified. |
| Recording | Record uses the selected region, then shows the cancellable fullscreen countdown. Configured cameras open for the recording. macOS includes the permission prompt, Settings link, and retry. The tray exposes Record / Stop. | The X11 run chose Record from the selection bar, showed the countdown, and canceled it with Escape. Recorder lifecycle and tray dispatch have unit coverage. Physical devices and native platform permission dialogs remain to be verified. Linux portals choose their own live recording stream. |
| Still editing | The native markup tools use the existing editable sidecars, text, transforms, effects, crop, cut-out, undo, autosave, and flattened output. | An existing sidecar reopened on X11. Drawing and undo updated the sidecar. Clipboard round-trip was pixel-identical. Tests cover rasterization, transform history, write errors, and preserving newer sidecar data. |
| Video editing | Transport and playback, editable trim range and keyboard grips, cut, screenshot, per-export GIF frame rate, width, and time selection. Blur layers have numeric dimensions, timing fields, draggable spans, and saved history. | The X11 editor exported a 320-pixel-wide GIF at 8 fps with a two-second range. Dragging the blur timeline changed the saved end time from 1.0 s to about 2.1 s. FFmpeg tests cover video exports. Audible sync and long-recording behavior remain to be verified. |
| Settings, sharing, and AI | Save and Cancel, discovered devices, default output controls, AI Test connection, auto-share, resume-share after setup, Microsoft browser login and fallback device code, and SharePoint site and library discovery. | Save and Cancel were checked against the stored configuration. The headless CLI installed a callback-capable XDG desktop entry into a fixture. Live provider credentials and AI inference remain to be verified. |
| Drag-out | Native X11 XDND, the upstream GPUI Wayland file drag hook, and native macOS and Windows drag code. Wayland stages a temporary copy before handing off to the compositor. | The X11 preview dropped a byte-identical PNG into Thunar. A native Wayland GTK target accepted a MOVE drop in nested Weston. The received PNG matched the source byte for byte, and the original remained in the library. Actual macOS and Windows drop targets remain to be verified. |
| Desktop and installation | Tray and singleton CLI, headless diagnostics, Linux desktop registration, and a Debian preview package. macOS binds a native application menu. | The extracted Debian build passed the X11 capture, countdown, and Settings checks. Linux singleton forwarding and tray dispatch were exercised. The Windows GNU target passed `cargo check` with default features. Windows MSVC checking is blocked by the missing `lib.exe` toolchain. macOS and Windows runtime, signed packages, and platform screen-reader checks remain open. |

Existing Tauri video blur drafts are migrated into shared metadata when an updated Tauri build runs against the library. A real-library upgrade and rollback still need packaged acceptance testing. Tauri remains the shipping build.

## Local evidence

- Released editor at `artifacts/gpui-comparison/tauri-0.2.6.png` and the GPUI editor comparison at `artifacts/gpui-rewrite/native-dark.png`
- Settings, selection bar, and recording countdown at `artifacts/gpui-parity/x11-countdown/`
- Video editor, GIF probe, and before/after blur drafts at `artifacts/gpui-parity/video-run/`
- Linux accessibility tree at `artifacts/gpui-parity/atspi/`
- Native Wayland MOVE drop at `artifacts/gpui-parity/wayland-dnd-20261128-162447/`
- Extracted Debian package smoke test at `artifacts/gpui-parity/package-final-x11/`
- Optimized build performance samples at `artifacts/gpui-parity/benchmark/`
