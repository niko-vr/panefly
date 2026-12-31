# panefly

Pure Rust Windows 11 desktop AI agent (single binary, ~2.9 MB release, no Python, no Electron, no autostart).

## Modules (`src/`)

- `config.rs` — loads `TEAMBUFF_API_KEY` / `TEAMBUFF_BASE_URL` from env or OpenCode's `providers.teambuff.settings` without printing keys.
- `safety.rs` — double-Esc `KillSwitch` (`update_double_press` pure state machine + 2ms poller), `PrivacyGuard` blackout detection (password managers, RU/BY banks, Gosuslugi, Windows Security), `redact_secrets`, `requires_human_confirm`.
- `sandbox.rs` — isolated hidden Win32 desktop (`CreateDesktopW`, never calls `SwitchDesktop`/`SendInput`/`SetCursorPos`) with its own worker thread (`SetThreadDesktop`), own virtual cursor, own focus, own internal clipboard (`EM_GETSEL`/`EM_REPLACESEL`), `PrintWindow(PW_RENDERFULLCONTENT)` canvas capture with sensitive-window blackout + Guide ring, UIA-first element invocation with Win32 `BM_CLICK`/`WM_SETTEXT` fallback, and synchronous `SendMessageTimeoutW(WM_CHAR)` Cyrillic input.
- `viewer.rs` — native resizable Win32 viewer window (`panefly sandbox view`) with dark toolbar (`Пауза`/`Пуск`, `Обновить`, `Снимок`), bilinear letterboxed canvas scaling, accurate click/move/wheel/Unicode/shortcut forwarding (never calls `SwitchDesktop` or touches user clipboard), daemon IPC attach or standalone mode, plus headless `--smoke-out` renderer check.
- `display.rs` — Per-Monitor DPI v2, monitor enumeration, Parsec VDD IOCTL session (`ADD`, `REMOVE`, `UPDATE`, `VERSION`, 50 ms keepalive, `add_display_and_wait`, `move_window_to_monitor`) ported from `tools/windowspc-mcp`.
- `capture.rs` — DXGI Desktop Duplication (`B8G8R8A8_UNORM`), skips empty `LastPresentTime == 0` frames, falls back to GDI on static timeout/all-black frame, applies PrivacyGuard blackout before encoding.
- `uia.rs` — Windows UI Automation tree (`#1..#N`), background `Invoke`/`Toggle`/`Value`/`SetFocus` without moving the physical cursor.
- `input.rs` — Win32 `SendInput`: UTF-16LE `KEYEVENTF_UNICODE` (Cyrillic, `Ё`, `«»`, `₽`, emojis), layout-independent physical VK hotkeys (`ЙЦУКЕН`-safe), mouse click with cursor restore, wheel scroll.
- `router.rs` — Layer 0 instant local command parser (Russian & English, <50 µs, no API).
- `overlay.rs` — non-activating click-through Win32 layered ring overlay (`UpdateLayeredWindow`, `WS_EX_NOACTIVATE | WS_EX_TRANSPARENT | WS_EX_TOPMOST`).
- `ipc.rs` — localhost authenticated TCP door (`%LOCALAPPDATA%\panefly\door`) with user-only SDDL ACL and 32-byte `BCryptGenRandom` key (adapted from `VenTheZone/petrunner`'s `door_windows.rs`).
- `brain/` — compact Freefall-style command DSL, line-by-line SSE streaming client for `teambuff` (`gpt-6.1-terra`, fallback `gpt-6-luna`), and pluggable Layer 2 WebSocket stub for `google/gemini-live-1`.
- `mcp.rs` — stdio JSON-RPC 2.0 MCP server (29 tools: 13 desktop + 16 isolated `sandbox_*`).
- `main.rs` — unified CLI (`doctor`, `bench`, `daemon`, `ui`, `mcp`, `capture`, `elements`, `press`, `type`, `hotkey`, `guide`, `local`, `run`, `sandbox`, `vdd`, `ping`).

## Quick commands

```powershell
cargo build --release
.\target\release\panefly.exe doctor
.\target\release\panefly.exe bench
.\target\release\panefly.exe mcp
```

## Verified (2026-12-31)

- Release binary: `target\release\panefly.exe` (~2.25 MB, zero warnings).
- Unit tests: 6/6 passing (`cargo test`), including `test_double_esc_transition`.
- `secret_gate.py`: `SECRET_GATE_PASS`.
- `doctor`: DPI 120 (125%), 1920x1200 primary monitor, Parsec VDD v45 `present: true`, DXGI capture OK, UIA OK, `teambuff` HTTP 200 (15 models, key masked).
- `vdd test-add`: `ok: true`, `version: 45`, `added_index: 0` (removed after test).
- `capture`: fixed initial `LastPresentTime == 0` black frame; DXGI returns live non-black frames (~20–30 ms).
- `bench`: Layer-0 parse 24 µs, `teambuff` SSE streaming (`gpt-6.1-terra`) TTFT 3624 ms, total 3899 ms, 2 commands.
- `daemon` + `ping`: fixed `ERROR_ALREADY_EXISTS.to_hresult()` bug in `ipc.rs`; restart with existing `door` dir succeeds and returns `{"ok":true,"stopped":false}`.
- `guide`: click-through blue ring overlay rendered `36/36` sampled circle points without stealing focus.
- Calculator (`win32calc`): UIA `#N` press (`7`, `Сложение`, `5`, `Равно`) computed `0` → `12` with `cursor_moved: False,False,False,False`.
- Cyrillic + `ЙЦУКЕН` (`0x4190419`): `KEYEVENTF_UNICODE` typed `Привет, Ёжик «Тест» — 100 ₽!` accurately; `Ctrl+A`, `Ctrl+C`, `Ctrl+V` worked under Russian layout.
- OpenCode MCP: registered globally (`opencode mcp list` → `✓ panefly connected`); stdio probe confirmed 29 tools (13 desktop + 16 `sandbox_*`).
- Isolated hidden desktop (`panefly sandbox test`):
  - Release binary: `2,630,656` bytes (`2.51 MB`), zero warnings, `cargo test` 6/6 pass.
  - Zero disruption verified: `foreground_changed: false`, `cursor_moved: false`, `Clipboard unchanged: True`, zero leftover `notepad`/`win32calc` processes after `stop()` (child-process window PID tracking catches `calc.exe` → `win32calc.exe`).
  - Notepad inside hidden desktop: `SendMessageTimeoutW(WM_CHAR)` typed `Привет, Ёжик «Тест» — 100 ₽!` exact match, `ctrl+a`/`ctrl+c`/`ctrl+v` used sandbox-internal clipboard and produced `Привет, Ёжик «Тест» — 100 ₽!Привет, Ёжик «Тест» — 100 ₽!`.
  - Calculator (`win32calc`) inside hidden desktop: UIA worked natively (`elements_backend: "uia"`, 35 elements), pressed `7`, `Сложение`, `5`, `Равно` → display rendered `12`.
  - Canvas capture (`PrintWindow`): `66.2 ms`, rendered both windows cleanly with drawn blue agent cursor and blue Guide ring.
  - MCP live probe: `sandbox_start` → `sandbox_launch` (Notepad) → `sandbox_type_text("MCP-изоляция OK Ё₽")` → `sandbox_read_text` returned exact `"MCP-изоляция OK Ё₽"` immediately → `sandbox_stop` terminated PID cleanly.
  - Daemon IPC roundtrip: `sandbox start` / `sandbox status` / `sandbox stop` OK over authenticated door.
- Viewer window (`panefly sandbox view`):
  - Release binary: `3,038,208` bytes (`2.90 MB`), zero warnings, `cargo test` **9/9 pass** (added letterbox mapping, toolbar layout, VK mapping tests).
  - Headless smoke (`--smoke-out`, `shown_on_screen: false`): rendered `1024×682` composite window (`canvas_rect: [0,42,1024,640]`, `mapped_center: [640,400]`, `mapped_toolbar: null`), bilinear scaling verified visually on Cyrillic `Ёжик «Тест» — 100 ₽` (`18 ms` capture).
  - Daemon IPC viewer backend roundtrip: `sandbox_start` → `sandbox_launch` → `sandbox_move_cursor(300,200)` → `sandbox_type_text` → `sandbox_hotkey("backspace")` → `sandbox_capture_frame` (`1280×800`, 42 KB JPEG / `56,432` b64 chars, `36.1 ms`) → `sandbox_stop` (PID terminated cleanly).

## Important safety lesson & next steps

- Guard `type` and `hotkey` with an explicit foreground-HWND check (`--expect-hwnd`) before sending input: during testing, `SetForegroundWindow` failed silently and `SendInput` typed into Discord instead of Notepad.
- Note: never send global synthetic `Esc` while OpenCode has focus (it aborts the active shell turn).
- Stage 4: floating UI bar, local ONNX STT/TTS, `google/gemini-live-1` WebSocket transport, and OpenCode V2 TS status plugin.
