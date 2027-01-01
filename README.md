# panefly

Pure Rust desktop AI agent (no Python, no Electron, no autostart). Windows 11 is the full native build (DXGI, UIA, Parsec VDD, hidden desktop). Linux and Mac ship the same CLI with the closest working backends.

## Download

Ready-made packages (no Rust toolchain needed):

- Windows: `panefly-v0.4.0-windows-x64.zip` — unpack and run `panefly.exe`. Keep `paneflyw.exe` next to it. Unsigned, so SmartScreen may warn.
- Linux: `panefly-v0.4.0-linux-x64.tar.gz` — unpack and run `./panefly`. Optional `./install.sh` copies binaries to `~/.local/bin`.
- Mac: `panefly-v0.4.0-macos-*.tar.gz` — unpack and open `Panefly.app`, or run `./panefly`.

Until a GitHub Release is published, download the matching artifact from the pull request checks, or from [Releases](https://github.com/niko-vr/panefly/releases) after it is tagged. Building from source is optional (`cargo build --release`).

## Linux and Mac

What works: `doctor`, `help`, Layer-0 `local`, MCP stdio, config, kill-switch flag file, daemon IPC, screen capture, window listing, mouse/keyboard on the current session, `sandbox` start/launch/capture/stop.

Closest paths and gaps:

- **Parsec VDD** — Windows driver only. `vdd` reports that it is missing.
- **DXGI Desktop Duplication** — Linux uses X11 `GetImage` (needs `DISPLAY`). Mac uses `screencapture` (needs Screen Recording permission). Wayland portal capture is not wired.
- **UIA** — Linux/Mac list windows and click by coordinates. AT-SPI and the macOS Accessibility tree are not wired.
- **Hidden desktop** — Linux starts **Xvfb** when it is installed. Mac has no nested desktop; launches share the user session.
- **Win32 viewer, floating bar, tray, Guide overlay, desktop `.lnk`** — Windows-only. Linux/Mac `ui` is a terminal prompt; `sandbox view` writes a capture PNG; `shortcut` writes a `.desktop` file or a `.command` file.
- **SAPI5 / WinMM** — Mac TTS uses `say`. Linux TTS uses `espeak`/`spd-say` when installed. Mic capture uses `arecord` or `ffmpeg`.
- **Emergency stop keys** — the shared flag file works. Global `Ctrl+Alt+Pause` is Windows-only; on Linux/Mac resume with the flag file or the viewer's stop path.
- **Input** — Linux uses XTest. Mac uses CGEvent and needs Accessibility permission.

## Modules (`src/`)

- `config.rs` — loads `TEAMBUFF_API_KEY` / `TEAMBUFF_BASE_URL` from env or OpenCode's `providers.teambuff.settings` without printing keys.
- `i18n.rs` — EN/RU localization auto-detected from Windows UI language (`GetUserDefaultUILanguage`), overrideable via `--lang en|ru` or `PANEFLY_LANG`, with live `EN`/`RU` toggle in both UI windows.
- `safety.rs` — `KillSwitch` (emergency stop shared by all panefly processes, see below), `PrivacyGuard` blackout detection (password managers, RU/BY banks, Gosuslugi, Windows Security), `redact_secrets`, `requires_human_confirm`.
- `sandbox.rs` — isolated hidden Win32 desktop (`CreateDesktopW`, never calls `SwitchDesktop`/`SendInput`/`SetCursorPos`) with its own worker thread (`SetThreadDesktop`), own virtual cursor, own focus, own internal clipboard (`EM_GETSEL`/`EM_REPLACESEL`), `PrintWindow(PW_RENDERFULLCONTENT)` canvas capture with sensitive-window blackout + Guide ring, UIA-first element invocation with Win32 `BM_CLICK`/`WM_SETTEXT` fallback, and synchronous `SendMessageTimeoutW(WM_CHAR)` Cyrillic input.
- `viewer.rs` — native resizable Win32 viewer window (`panefly sandbox view`) with EN/RU dark toolbar (`Stop agents`/`Allow agents`, `Pause`/`Resume`, `Refresh`, `Snapshot`, `EN`/`RU`), bilinear letterboxed canvas scaling, accurate click/move/wheel/Unicode/shortcut forwarding (never calls `SwitchDesktop`; reads the user's clipboard only when they press `Ctrl+V` in it), a Run bar to open things there, shows the shared hidden desktop through the daemon (`--standalone` starts a private one), plus headless `--smoke-out` renderer check.
- `bar.rs` — native Win32 floating chat bar (`panefly ui`) with draggable header, `Sandbox`/`Screen` mode toggle, `View`, `EN`/`RU`, native Cyrillic-safe `EDIT` input (`Enter` to run), background Layer-0 + `teambuff` streaming runner, `Say` (SAPI5 TTS), and the emergency stop, plus headless `--smoke-out` renderer check.
- `voice.rs` — pure-Rust Windows voice I/O: offline TTS via SAPI5 COM `IDispatch` (`panefly voice speak`, `--wav` file output), 16 kHz mono PCM16 mic capture via `winmm.dll`, and OpenAI-compatible `/v1/audio/transcriptions` STT upload (`PANEFLY_STT_URL` / `PANEFLY_STT_API_KEY` / `OPENAI_API_KEY`).
- `display.rs` — Per-Monitor DPI v2, monitor enumeration, Parsec VDD IOCTL session (`ADD`, `REMOVE`, `UPDATE`, `VERSION`, 50 ms keepalive, `add_display_and_wait`, `move_window_to_monitor`) ported from `tools/windowspc-mcp`.
- `capture.rs` — DXGI Desktop Duplication (`B8G8R8A8_UNORM`), skips empty `LastPresentTime == 0` frames, falls back to GDI on static timeout/all-black frame, applies PrivacyGuard blackout before encoding.
- `uia.rs` — Windows UI Automation tree (`#1..#N`), background `Invoke`/`Toggle`/`Value`/`SetFocus` without moving the physical cursor.
- `input.rs` — Win32 `SendInput`: UTF-16LE `KEYEVENTF_UNICODE` (Cyrillic, `Ё`, `«»`, `₽`, emojis), layout-independent physical VK hotkeys (`ЙЦУКЕН`-safe), mouse click with cursor restore, wheel scroll.
- `router.rs` — Layer 0 instant local command parser (Russian & English, <50 µs, no API).
- `overlay.rs` — non-activating click-through Win32 layered ring overlay (`UpdateLayeredWindow`, `WS_EX_NOACTIVATE | WS_EX_TRANSPARENT | WS_EX_TOPMOST`).
- `ipc.rs` — localhost authenticated TCP door (`%LOCALAPPDATA%\panefly\door`) with user-only SDDL ACL and 32-byte `BCryptGenRandom` key (adapted from `VenTheZone/petrunner`'s `door_windows.rs`).
- `brain/` — compact Freefall-style command DSL, line-by-line SSE streaming client for `teambuff` (`gpt-6.1-terra`, fallback `gpt-6-luna`), and Layer 2 Gemini Live WebSocket client (`realtime_ws.rs`, `setup` + `contextWindowCompression` + `sessionResumption` + `realtimeInput` + `toolCall`/`toolResponse`, configurable via `PANEFLY_REALTIME_WS_URL`, `GEMINI_API_KEY`, or `OPENROUTER_API_KEY`).
- `mcp.rs` — stdio JSON-RPC 2.0 MCP server (29 tools: 13 desktop + 16 `sandbox_*`, which work on the shared desktop owned by the daemon).
- `daemon.rs` / `client.rs` - one local process owns the hidden desktop; MCP servers, the CLI and the viewer are its clients. It is started on demand (never at logon) and leaves after 10 minutes without clients and without programs.
- `host.rs` - the `sandbox_*` tool implementations run inside the daemon.
- `job.rs` - job object holding everything started on the hidden desktop, so `stop` ends whole process trees.
- `guard.rs` - keeps launches off the user's screen: a separate browser profile for agents, classic console host, refusal of programs that hand their window to a copy on the real screen (and of `operguard`, whose dialog must stay there).
- `exec.rs` - `sandbox exec`.
- `tray.rs` - tray icon of the daemon.
- `shell.rs` - shortcuts, file associations, command line splitting, icon; `panefly shortcut`.
- `bin/paneflyw.rs` - `paneflyw.exe`, opens the viewer without a console window (what the desktop shortcut runs).
- `main.rs` — unified CLI (`doctor`, `bench`, `daemon`, `ui`, `voice`, `live`, `mcp`, `capture`, `elements`, `press`, `type`, `hotkey`, `guide`, `local`, `run`, `sandbox`, `vdd`, `ping`).

## Watching and using the screen

`panefly shortcut` puts a `Panefly` shortcut on the desktop. It opens the viewer, or brings it to the front if it is already open. Keep `paneflyw.exe` next to `panefly.exe`.

While the daemon runs it keeps a tray icon. When programs appear on the hidden desktop and no viewer is open, it shows a notification; nothing opens by itself. Click the icon or the notification to see the screen; the menu also stops the agents or closes everything there. Set `PANEFLY_NO_TRAY` to run without the icon.

The second row of the viewer opens things on the hidden desktop: type a program, file, web address or command line and press `Enter`, pick a file with `File…`, drop files on the window, or press `Browser`. Store apps, Windows Terminal and Explorer windows cannot open there. A document that Windows would open in a Store app goes to Notepad or a browser instead. An app that keeps a single copy can be opened from the viewer only while it is not already running. A viewer that is itself running on a hidden desktop is operated by agents, so it follows their rules and cannot resume them.

## Emergency stop

`Ctrl+Alt+Pause` (or `Ctrl+Alt+Backspace`) stops the agents: every process of panefly then refuses launches, clicks, typing and other actions until the user resumes, also after a restart. Resume with the `Allow agents` button in the viewer or `Ctrl+Alt+Shift+Pause` (`Backspace`). No tool or command resumes. The keys work while an MCP server, the daemon, the bar, a viewer or a panefly command that acts is running; Windows does not pass them on while a program run as administrator has focus.

The stop refuses new actions and cuts typing short. Programs already running keep running; `panefly sandbox stop` ends them.

The stop is a flag file (`%LOCALAPPDATA%\panefly\stopped`): it holds back an agent that uses panefly, not a program that deletes the file.

## Browser logins

Chrome, Edge and other browsers opened on the hidden desktop use a separate profile in `%LOCALAPPDATA%\panefly\browser-profiles`, never the user's own. Sign in once there (`panefly sandbox view --launch https://example.com`) and agents stay signed in. On this profile only pages and a few window switches are accepted: switches for debugging, logging, extensions or proxies are refused, because they could copy the logins out. Agents can read anything that profile can open, so sign in only to accounts they may use.

## Quick commands

```powershell
cargo build --release
.\target\release\panefly.exe doctor
.\target\release\panefly.exe ui
.\target\release\panefly.exe shortcut                              # desktop shortcut that opens the screen
.\target\release\panefly.exe sandbox view                          # watch and use the shared hidden desktop
.\target\release\panefly.exe sandbox launch https://example.com    # open something there (any agent or shell)
.\target\release\panefly.exe sandbox exec -- pwsh -NoProfile -Command "..."
.\target\release\panefly.exe sandbox stop                          # end everything on it
.\target\release\panefly.exe voice status
.\target\release\panefly.exe live status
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

## Verified (2027-01-01, v0.1.0)

- Release binary: `target\release\panefly.exe` (`3,304,960` bytes / `3.15 MB`), **0 warnings**, no Python/Electron/autostart.
- Unit tests: **14/14 passing** (`cargo test`), including `test_mock_ws_roundtrip`, `test_wav_header_and_rms`, `test_bar_layout_no_overlap`, `test_lang_parse_and_toggle`, `test_toolbar_buttons_layout`.
- EN/RU i18n (`i18n.rs`, `viewer.rs`, `bar.rs`): verified both languages headlessly (`1-viewer.png` EN with live `10 fps`, `18 ms`, `Pause`/`Refresh`/`Snapshot`/`EN`; RU `Пауза`/`Обновить`/`Снимок`/`RU`; floating bar EN `Sandbox`/`View`/`EN`/`Run`/`Say`, RU `Песочница`/`Окно`/`RU`/`Пуск`/`Голос`).
- Floating chat bar (`panefly ui`): native Win32 dark bar (`660×108`), rendered headlessly (`shown_on_screen: false`) with zero clipping or overlap.
- Voice I/O (`panefly voice`):
  - `voice status`: `tts_ok: true`, detected `Microsoft Zira Desktop - English (United States)` via SAPI5 COM `IDispatch`.
  - `voice speak --wav`: synthesized real speech WAV (`105,852` bytes, 22,050 Hz mono 16-bit PCM, `2.40 s`, `rms=0.0923`, `peak=20645`).
  - WinMM mic capture + HTTP `/v1/audio/transcriptions` client implemented; note that `teambuff` currently denies `whisper-1` (`403`), so STT needs `PANEFLY_STT_URL` + key or `OPENAI_API_KEY`.
- Layer 2 WebSocket (`panefly live`): full Gemini Live `BidiGenerateContent` client (`setup`, `contextWindowCompression`, `sessionResumption`, `realtimeInput`, `toolCall`/`toolResponse`) verified against an in-process mock WS server; `live status` masks endpoint and detects `env:GEMINI_API_KEY` without printing secrets.

## Verified (2027-01-01, shared hidden desktop, debug build, unreleased)

- `cargo test` 23/23.
- A Notepad opened with `sandbox launch` was visible to a separate `panefly mcp` process and in the viewer's headless render (`source: daemon`).
- Chrome with a temporary profile on the hidden desktop: click, Cyrillic typing and `enter` changed the page as expected.
- `sandbox stop` ended the whole Chrome tree and removed the temporary profile; other Chrome processes were left alone.
- `sandbox exec` returned the command's output and exit code; `sandbox stop` also ended a still running command and processes an already finished one had left behind.
- Batch files and quoted arguments reach programs unchanged, both with `exec` and in a console window on the hidden desktop.
- `operguard`, `explorer`, `wt`, `code`, `ms-settings:`, a desktop named `Default` and `cmd /c start <url>` were refused.
- Not checked: the 10-minute idle exit, Firefox and Edge, a long session.

## Verified (2027-01-02, v0.2.0, debug build)

- `cargo test` 26/26.
- A cookie and `localStorage` set in the agent profile were still there after `sandbox stop` and a new launch.
- Chrome on the hidden desktop: typing (Latin and Cyrillic), `Backspace`, `Tab` and `Enter` sent one right after another arrived in order.
- A stop raised while a long text was being typed cut it off, and a paused viewer switched its button to `Allow agents`.
- The viewer's `Stop agents` button made `sandbox_launch`, `sandbox_type_text`, `sandbox launch` and `sandbox exec` refuse, and `stop_agent` could not resume.
- Not checked: the keyboard chords on a real keyboard, the 10-minute idle exit, Firefox and Edge, a long session.

## Verified (2027-01-02, v0.3.0, run bar and tray, debug build)

- `cargo test` 31/31.
- In a viewer running on the hidden desktop, an app that only the user may open was refused.
- With the viewer itself running on the hidden desktop: a program name, a `.txt` path, a shortcut with arguments, the `File…` button and the `Browser` button opened what was asked, and the title bar close button closed a window.
- The daemon added its tray icon.
- Not checked: clicking the tray icon and its menu, how the notification looks, drag and drop.

## Known limits & next steps

- The hidden desktop is not a security boundary: programs on it run as the same user with the same files and app data. Only browsers get a separate profile.
- The browser address bar cannot be typed into on the hidden desktop, and `Ctrl`/`Alt` shortcuts do not reach browser windows. Open pages with `sandbox launch <url>`.
- Typing into a browser runs at a few hundred characters per second. One call stops after 12 seconds and reports how much it typed.
- `sandbox stop` ends everything on the hidden desktop, including what other agents opened there.
- Only the command line of a launch is checked. A script or an encoded command run by a shell can still start a browser with the user's own profile.
- A console program started by a graphical app or by `start` from a shell that is already on the hidden desktop may still open in Windows Terminal on the real screen.
- Apps that keep a single running copy can pass a launch to the real screen; the known ones are refused for agents (and for the user while they are running), the list is not complete.
- What the user opens and signs into on the hidden desktop can be used by agents too.

- Full Win32 path is Windows 11 (`CreateDesktopW`, DXGI, UIA, `SendInput`). Linux and Mac use the closest backends listed above.
- Guard main-screen `type` and `hotkey` with an explicit foreground-HWND check (`--expect-hwnd`) before sending input: during early testing, `SetForegroundWindow` failed silently and `SendInput` typed into Discord instead of Notepad.
- Note: never send global synthetic `Esc` while OpenCode has focus (it aborts the active shell turn).
- Local offline STT (e.g. bundled ONNX model) and OpenCode V2 TS status plugin remain optional future additions.
