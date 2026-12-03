# Native macOS acceptance coverage

The native application is a separate implementation. Passing the Svelte browser suite does not establish native correctness. Native acceptance runs the production GPUI controller, rendered toolbar hit targets, pointer/key handlers, document renderer and real media-file operations. Only device, desktop transport, network and account-store boundaries are replaced in controller tests.

Run `scripts/test-native.sh`. The macOS packaging workflow runs the entire native suite on ARM and Intel before publishing an artifact. `acceptance_coverage.rs` exhaustively maps commands, fields, settings, numeric controls, tabs and choices to named executable tests. A new enum variant requires an assignment; a missing or ignored referenced test fails the gate. Assigning a name is an inventory guard, not proof of behavior: the corresponding case must assert state, pixels or output.

Current local result: **86 native tests plus 120 core tests passed; 0 failures and 0 ignored tests**. Device/network/account transports are doubled; file rendering and FFmpeg outputs are real. The inventory contains 74 commands, 34 fields, 17 numeric controls, 12 toggles, six settings tabs, three choices and 14 image tools, exercised by 43 parameterized native acceptance cases plus model/media tests.

## Comparison baseline and findings

Compared native `89c39b8` with the retained Svelte implementation (`src/lib/editor/EditorCanvas.svelte`, its tool modules, `PropertiesPanel.svelte`, `VideoPlayer.svelte`, `Settings.svelte`, `mediaEdits.ts`, `ipc.ts` and their browser tests). All four review lenses were used: regression, completeness, coverage and UX surfacing.

| Finding | Impact | Resolution and regression evidence |
| --- | --- | --- |
| Visible selection handles ignored unless Select was active | A resize could draw a second annotation | Handles take priority under every active tool; rotated boxes use oriented grips and text/step preserve aspect ratio; `native_visible_corner_handles_work_under_every_active_tool` |
| Resize/rotation had no live raster preview; rotation pivot was image origin | Objects jumped or only changed after release | Shared immutable transform preview, centered rotation, cancellation, one undo; `native_corner_drag_works_with_drawing_tool_active_and_previews_before_release`, `native_rotation_and_endpoints_preview_without_jumping_or_extra_history` |
| Handles had no hover state/cursor and were too small | No feedback that a corner could be grabbed | Screen-size hit targets, highlighted grips and directional cursors; interaction geometry tests plus native hover/cancel case |
| Arrow/line used generic box controls; freehand had inappropriate handles | No endpoint re-aiming | Endpoint grips and freehand move-only controls; native endpoint test and interaction tests |
| Shape hit testing used complete bounding boxes | Clicking empty space selected the wrong object | Stroke/shape-aware, zoom-adjusted hit testing |
| Full-style writes reset unrelated selected-object properties | Color, fill and text formatting silently changed | Selected-style hydration and no-op detection; property preservation/reopen cases |
| Text lacked normal caret/range interactions | Could not click a caret or select part of text | Caret placement, mouse selection, Shift/word/line navigation and Unicode-safe editing; inline-text acceptance case |
| Ellipse/arrow/cut previews differed from committed operation | Misleading feedback, especially destructive cut | Shape-specific preview, arrowhead and full removal-band geometry |
| Wheel zoom moved the image point under the pointer | Lost editing position | Pointer-anchored zoom acceptance case |
| Batch Copy bypassed video drafts and failed-save guards | Unredacted originals could be copied | Prepare every selected output; actual video redaction/audio and failed-save acceptance cases; video draft updates/undo/redo commit only after a successful write |
| Immediate Copy/Undo and gallery clicks were discarded while saving | Silent missing commands | Ordered deferred actions; a real failed-write case blocks navigation/quit/batch copy, retains the document and exercises the rendered Retry save control |
| Outbound drag omitted inline text drafts | Exported pixels differed from visible draft | Commit and save before drag; file-drop/outbound-drag case |
| External replacement at the same path refreshed only the gallery | Canvas and output disagreed | Source revision checks and safe active-image refresh; same-path replacement case |
| Changing capture folder while recording left old service active | Subsequent captures used the old folder | Apply deferred service replacement at Idle |
| Enabled platform settings did nothing | Misleading availability | Unsupported window pinning, and macOS cursor halo/noise suppression are disabled with an explanation; toggle/support case |
| Video seek slider lacked keyboard control; blur handle was invisible | Mouse-only seeking and undiscoverable resizing | Focusable keyboard slider, visible selected blur resize grip, live video blur preview; video keyboard/geometry tests |
| FFmpeg rejected chroma blur radius at plane-size boundary | Video rendering failed | Clamp chroma radius independently; real video output tests |

## Acceptance matrix

Each row represents parameterized assertions, not a single click or a screenshot-only check. Concrete test names and assertions live in `crates/wondershot-gpui/src/acceptance_tests.rs` and `interaction.rs`.

| Surface | Automated checks |
| --- | --- |
| Image toolbar | Every tool's rendered button dispatch, overflow retention, multi-sample drawing, actual saved pixels, undo/redo |
| Selection | Move, four corners, rotation/pivot/snap, endpoint grips, hover hit targets at multiple zooms, active-tool independence, cancellation, saved-file isolation during drag |
| Text | Create/re-edit, click caret, drag selection, Shift/word/vertical navigation, Unicode, copy/cut/paste, commit/cancel, undo, style preservation and reopen |
| Properties | Color picker/manual color, stroke/text size, alignment, rounded/fade, numeric limits and invalid values, preservation of unrelated imported styling |
| Image transformations | Crop and both full-band cuts, dimensions, actual saved output, undo/redo, zoom controls, pointer-anchored wheel zoom, middle-button pan |
| Output | Immediate Copy waits for save; failed-save guard; Save As accept/cancel and byte equality; multi-video redaction plus retained audio; outbound draft commit; inbound file drop/source preservation |
| Gallery | Click, additive/range selection, active canvas correspondence, keyboard navigation, thumbnail refresh, same-path replacement, pin persistence, context actions, editor Delete versus gallery Trash |
| Settings | All tabs/toggles/choices, save/cancel, field persistence, numeric limits, invalid hotkey/folder/value, secret copy suppression, add/remove folders, unsupported-platform controls |
| Capture | Toolbar/CLI-hotkey routing, region/window/screen requests, cursor/delay/effects/copy, cancellation, permission denial/request/retry/settings, failure reporting |
| Recording | Screen/window/region, selected rectangle forwarding, countdown cancellation, microphone forwarding, pause/resume/stop, elapsed/terminal events and failures |
| Camera | Button open/frame/close lifecycle and backend failure |
| Video | Play/pause, seek, keyboard slider, trim ranges, numeric geometry/timing, timeline and blur span gestures, blur move/resize live pixels/cancel/persist/undo/redo, layer selection/delete/clear, strength and GIF options |
| Rendered video output | Frame, trim, cut, GIF and Apply Blur consume edited video; real files, dimensions, duration and audio are checked |
| AI | Every action applies returned edits, persists and undoes; connection and provider errors preserve files, using deterministic services |
| Sharing/Microsoft | Missing configuration, rendered input, returned-link clipboard, browser and device-code states, callback rejection, copy code/disconnect, SharePoint discovery/drive choices, using deterministic services |
| Window | Close/Quit blocked during recording and dispatched when idle, through a test desktop boundary |

## Verification boundaries

Device/network doubles establish native control behavior without capturing the user's desktop, opening devices, uploading files or modifying real credentials. They do **not** establish physical microphone/camera quality, operating-system permission dialogs, global-shortcut registration, external drop-receiver behavior, provider availability or successful real-account OAuth. Those require separate native/platform checks. No ignored test is counted as passing coverage.

Native builds remain ARM on this Apple Silicon Mac. A delayed ARM runner is not a reason to replace the installed app with an Intel build. Installation preserves configuration bytes, checks the source commit and signature, and replaces the one `/Applications/Wondershot.app` bundle.
