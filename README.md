# Anchor desktop (anchor-tauri)

A frameless, portable Windows desktop wrapper around the [Anchor](https://github.com/ZhFahim/anchor) web app, built with [Tauri v2](https://v2.tauri.app/).

It does not bundle Anchor. It loads whichever Anchor server you point it at, so it stays current with the server's own web UI.

## Behaviour

- **First launch** asks for your server URL (for example `https://anchor.example.com`) and remembers it.
- **After that** it opens that server directly. The URL is never asked for again in the main UI.
- **Change server anytime** with `Ctrl+,` or from the tray icon menu ("Settings…").
- **Quit** with `Ctrl+Q` (there is no titlebar / close button) or from the tray menu.
- **Frameless window**: the top 15 px strip drags the window; everything below behaves normally.
- **Persistent session**: cookies, local storage and IndexedDB live in a WebView2 data directory, so you stay signed in across restarts.
- **Media uploads** use the normal file picker; **downloads** (exports, attachments) are saved to your Downloads folder with collision-safe names.

## Where data is stored

| What | Portable location (next to the exe) | Fallback |
| --- | --- | --- |
| Server URL | `anchor-tauri.json` | `%APPDATA%\com.anchor.tauri\anchor-tauri.json` |
| Cookies / session | `anchor-tauri-data\` | `%LOCALAPPDATA%\com.anchor.tauri\anchor-tauri-data\` |

The fallback is used automatically when the executable directory is read-only (for example under Program Files). Copy the whole folder to carry the app and your session to another machine.

## Development

Requirements: Node 22+, pnpm, Rust stable and the [Tauri prerequisites](https://v2.tauri.app/start/prerequisites/) for your platform.

```bash
pnpm install
pnpm tauri dev
```

## Building the portable exe

Bundling is disabled in `src-tauri/tauri.conf.json`, so `tauri build` produces only the standalone executable:

```bash
pnpm tauri build
# -> src-tauri/target/release/anchor-tauri.exe
```

The exe is fully self-contained apart from the WebView2 runtime that ships with Windows 10/11. No installer, no admin rights, no registry changes.

Prebuilt binaries are attached to [GitHub releases](https://github.com/driftywinds/anchor-tauri/releases).

### CI

`.github/workflows/build.yml` builds the exe on `windows-latest` for every push/PR to `main`, uploads it as an artifact, and attaches it to the GitHub release when a `v*` tag is pushed.

## Controls

| Shortcut | Action |
| --- | --- |
| `Ctrl+Q` | Quit |
| `Ctrl+,` | Server settings |

`Ctrl+Q` / `Ctrl+,` are handled by a low-level keyboard hook that only observes the keys and always forwards them, so they are app-specific: they act only while an Anchor window is in front, and keep their normal meaning in every other application. Because the hook is native, the shortcuts work immediately, even before the web UI has finished loading. The injected page script provides a second path to the same actions.

## Notes

- The remote Anchor page is given a minimal Tauri capability (window dragging only) so the injected shell script can keep the frameless window usable.
- External links and OAuth redirects stay inside the app window, which is what Anchor's own web flow expects.
