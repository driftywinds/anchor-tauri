// Prevents an additional console window on Windows in all builds.
#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use tauri::menu::{Menu, MenuItem};
use tauri::tray::TrayIconBuilder;
use tauri::webview::{DownloadEvent, NewWindowResponse};
use tauri::{Manager, WebviewUrl, WebviewWindowBuilder};
use tauri_plugin_global_shortcut::{Code, GlobalShortcutExt, Modifiers, Shortcut, ShortcutState};
use url::Url;

const MAIN_WINDOW: &str = "main";
const SETTINGS_WINDOW: &str = "settings";
const CONFIG_FILE: &str = "anchor-tauri.json";
const DATA_DIR: &str = "anchor-tauri-data";

/// Height, in CSS pixels, of the strip at the top of the frameless window that
/// drags the window. Everything below it behaves like normal page content.
const DRAG_REGION_HEIGHT_PX: u32 = 15;

#[derive(Clone, Default, Serialize, Deserialize)]
struct Config {
    #[serde(default)]
    server_url: Option<String>,
}

struct AppState {
    config: Mutex<Config>,
    /// Whether one of our windows currently has keyboard focus. Used by the
    /// native shortcut handler (and to decide when the shortcuts are
    /// registered at all).
    focused: AtomicBool,
}

// ---------------------------------------------------------------------------
// Config file
// ---------------------------------------------------------------------------

fn exe_dir() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf))
}

fn app_config_file(app: &tauri::AppHandle) -> PathBuf {
    app.path()
        .app_config_dir()
        .map(|dir| dir.join(CONFIG_FILE))
        .unwrap_or_else(|_| PathBuf::from(CONFIG_FILE))
}

/// Portable first: keep the settings file next to the executable so the app
/// can travel on a USB stick. Fall back to the OS config directory when the
/// executable lives somewhere read-only (e.g. Program Files).
fn config_candidates(app: &tauri::AppHandle) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Some(dir) = exe_dir() {
        paths.push(dir.join(CONFIG_FILE));
    }
    paths.push(app_config_file(app));
    paths
}

fn load_config(app: &tauri::AppHandle) -> Config {
    for path in config_candidates(app) {
        if let Ok(text) = fs::read_to_string(&path) {
            if let Ok(config) = serde_json::from_str::<Config>(&text) {
                return config;
            }
        }
    }
    Config::default()
}

fn save_config(app: &tauri::AppHandle, config: &Config) -> Result<(), String> {
    let text = serde_json::to_string_pretty(config).map_err(|err| err.to_string())?;
    let mut last_error = None;
    for path in config_candidates(app) {
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        match fs::write(&path, &text) {
            Ok(()) => return Ok(()),
            Err(err) => last_error = Some(err),
        }
    }
    Err(format!(
        "could not save settings: {}",
        last_error
            .map(|err| err.to_string())
            .unwrap_or_else(|| "unknown error".to_string())
    ))
}

fn dir_is_writable(dir: &Path) -> bool {
    let probe = dir.join(".anchor-tauri-write-test");
    match fs::write(&probe, b"ok") {
        Ok(()) => {
            let _ = fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

/// WebView2 user-data directory: cookies, local storage and IndexedDB live
/// here, so the Anchor session survives restarts. Portable next to the exe
/// when that directory is writable, otherwise the OS local-app-data folder.
fn webview_data_dir(app: &tauri::AppHandle) -> PathBuf {
    if let Some(dir) = exe_dir() {
        let candidate = dir.join(DATA_DIR);
        if fs::create_dir_all(&candidate).is_ok() && dir_is_writable(&candidate) {
            return candidate;
        }
    }
    app.path()
        .app_local_data_dir()
        .map(|dir| dir.join(DATA_DIR))
        .unwrap_or_else(|_| std::env::temp_dir().join(DATA_DIR))
}

// ---------------------------------------------------------------------------
// URL helpers
// ---------------------------------------------------------------------------

fn normalize_server_url(input: &str) -> Result<String, String> {
    let mut url = input.trim().to_string();
    if url.is_empty() {
        return Err("Enter your Anchor server URL.".to_string());
    }
    let lower = url.to_ascii_lowercase();
    if !lower.starts_with("http://") && !lower.starts_with("https://") {
        url = format!("https://{url}");
    }
    while url.ends_with('/') {
        url.pop();
    }
    let parsed =
        Url::parse(&url).map_err(|_| "That does not look like a valid URL.".to_string())?;
    match parsed.scheme() {
        "http" | "https" => {}
        _ => return Err("Only http and https servers are supported.".to_string()),
    }
    if parsed.host_str().map(str::is_empty).unwrap_or(true) {
        return Err("The URL is missing a host name.".to_string());
    }
    Ok(url)
}

// ---------------------------------------------------------------------------
// Injected shell script (drag region, Ctrl+Q, Ctrl+,)
// ---------------------------------------------------------------------------

/// Injected before every page load. Keeps the frameless window usable on the
/// remote Anchor UI: the top strip drags the window, Ctrl+Q quits the app and
/// Ctrl+, opens the server settings window.
fn shell_script() -> String {
    const TEMPLATE: &str = r#"
(function () {
    if (window.__anchorTauriShell) return;
    window.__anchorTauriShell = true;

    var DRAG_REGION_HEIGHT = __DRAG_HEIGHT__;
    var SKIP_TAGS = { A: 1, BUTTON: 1, INPUT: 1, TEXTAREA: 1, SELECT: 1, OPTION: 1, LABEL: 1 };

    function anchorInvoke(command, args) {
        try {
            if (window.__TAURI__ && window.__TAURI__.core && window.__TAURI__.core.invoke) {
                return window.__TAURI__.core.invoke(command, args);
            }
            if (window.__TAURI_INTERNALS__ && window.__TAURI_INTERNALS__.invoke) {
                return window.__TAURI_INTERNALS__.invoke(command, args);
            }
        } catch (error) {
            return Promise.reject(error);
        }
        return Promise.reject(new Error('Tauri IPC unavailable'));
    }

    function anchorDebug(message) {
        anchorInvoke('debug_log', { message: message }).catch(function () {});
    }

    function anchorStartDragging() {
        try {
            if (window.__TAURI__ && window.__TAURI__.window) {
                window.__TAURI__.window.getCurrentWindow().startDragging();
                return;
            }
            var internals = window.__TAURI_INTERNALS__;
            if (internals && internals.invoke && internals.metadata) {
                var current = internals.metadata.currentWindow || internals.metadata.currentWebview;
                internals.invoke('plugin:window|start_dragging', { label: current && current.label });
            }
        } catch (error) {
            anchorDebug('startDragging failed: ' + error);
        }
    }

    anchorDebug('shell installed href=' + location.href +
        ' global=' + !!(window.__TAURI__ && window.__TAURI__.core) +
        ' internals=' + !!window.__TAURI_INTERNALS__);

    window.addEventListener('mousedown', function (event) {
        if (event.button !== 0) return;
        if (event.clientY > DRAG_REGION_HEIGHT) return;
        var target = event.target;
        if (!target || SKIP_TAGS[target.tagName]) return;
        var classList = target.className;
        if (typeof classList === 'string' && classList.split(/\s+/).indexOf('no-drag') !== -1) return;
        var region = window.getComputedStyle(target).getPropertyValue('-webkit-app-region');
        if (region && region.trim() === 'no-drag') return;
        anchorStartDragging();
    }, true);

    window.addEventListener('keydown', function (event) {
        if (event.ctrlKey) {
            anchorDebug('keydown code=' + event.code + ' ctrl=' + event.ctrlKey +
                ' alt=' + event.altKey + ' meta=' + event.metaKey);
        }
        if (!event.ctrlKey || event.altKey || event.metaKey) return;
        if (event.code === 'KeyQ') {
            event.preventDefault();
            event.stopPropagation();
            anchorInvoke('quit_app').then(function () {
                anchorDebug('quit_app resolved');
            }).catch(function (error) {
                anchorDebug('quit_app failed: ' + error);
            });
        } else if (event.code === 'Comma') {
            event.preventDefault();
            event.stopPropagation();
            anchorInvoke('open_settings').then(function () {
                anchorDebug('open_settings resolved');
            }).catch(function (error) {
                anchorDebug('open_settings failed: ' + error);
            });
        }
    }, true);
})();
"#;
    TEMPLATE.replace("__DRAG_HEIGHT__", &DRAG_REGION_HEIGHT_PX.to_string())
}

// ---------------------------------------------------------------------------
// Native shortcuts (Ctrl+Q / Ctrl+,)
// ---------------------------------------------------------------------------

fn ctrl_q_shortcut() -> Shortcut {
    Shortcut::new(Some(Modifiers::CONTROL), Code::KeyQ)
}

fn ctrl_comma_shortcut() -> Shortcut {
    Shortcut::new(Some(Modifiers::CONTROL), Code::Comma)
}

/// Writes a diagnostics line when `ANCHOR_TAURI_DEBUG` is set. Shared by the
/// `debug_log` command and the native shortcut code.
fn debug_log_line(message: &str) {
    if std::env::var_os("ANCHOR_TAURI_DEBUG").is_none() {
        return;
    }
    use std::io::Write;
    let path = exe_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("anchor-tauri-debug.log");
    if let Ok(mut file) = fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(file, "{message}");
    }
}

/// Registers or unregisters the native shortcuts. They are only registered
/// while one of our windows is focused, so Ctrl+Q keeps its normal meaning in
/// every other application.
fn sync_shortcuts(app: &tauri::AppHandle, focused: bool) {
    let global = app.global_shortcut();
    for shortcut in [ctrl_q_shortcut(), ctrl_comma_shortcut()] {
        let result = if focused {
            global.register(shortcut.clone())
        } else {
            global.unregister(shortcut.clone())
        };
        debug_log_line(&format!(
            "sync_shortcuts focused={focused} shortcut={shortcut:?} result={result:?}"
        ));
    }
}

/// Recomputes focus from the real window state and updates the shortcuts.
/// Must run on a worker thread: the window queries dispatch to the main thread
/// and block until they complete.
fn refresh_focus(app: &tauri::AppHandle) {
    let focused = app
        .webview_windows()
        .values()
        .any(|window| window.is_focused().unwrap_or(false));
    app.state::<AppState>()
        .focused
        .store(focused, Ordering::SeqCst);
    debug_log_line(&format!("refresh_focus focused={focused}"));
    sync_shortcuts(app, focused);
}

/// Keeps the shortcut registration in sync with window focus. Debounced
/// because moving focus between our own windows emits several events in a row.
fn watch_focus(window: &tauri::WebviewWindow, app: tauri::AppHandle) {
    window.on_window_event(move |event| {
        if !matches!(
            event,
            tauri::WindowEvent::Focused(_) | tauri::WindowEvent::Destroyed
        ) {
            return;
        }
        let handle = app.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(100));
            refresh_focus(&handle);
        });
    });
}

// ---------------------------------------------------------------------------
// Downloads
// ---------------------------------------------------------------------------

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(byte) = u8::from_str_radix(hex, 16) {
                    out.push(byte);
                    i += 3;
                    continue;
                }
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn sanitize_download_filename(raw: Option<&str>) -> String {
    let decoded = raw.map(percent_decode).unwrap_or_default();
    let cleaned: String = decoded
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    let cleaned = cleaned.trim();
    if cleaned.is_empty() || cleaned == "." || cleaned == ".." {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        format!("download-{stamp}")
    } else {
        cleaned.to_string()
    }
}

fn unique_download_path(dir: &Path, filename: &str) -> PathBuf {
    let candidate = dir.join(filename);
    if !candidate.exists() {
        return candidate;
    }
    let path = Path::new(filename);
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("download");
    let ext = path.extension().and_then(|s| s.to_str());
    for n in 1..10_000 {
        let name = match ext {
            Some(ext) => format!("{stem} ({n}).{ext}"),
            None => format!("{stem} ({n})"),
        };
        let candidate = dir.join(name);
        if !candidate.exists() {
            return candidate;
        }
    }
    dir.join(filename)
}

// ---------------------------------------------------------------------------
// Commands
// ---------------------------------------------------------------------------

#[tauri::command]
fn get_config(state: tauri::State<'_, AppState>) -> Config {
    state.config.lock().unwrap().clone()
}

#[tauri::command]
fn app_version() -> String {
    env!("CARGO_PKG_VERSION").to_string()
}

/// Diagnostics sink, only active when `ANCHOR_TAURI_DEBUG` is set in the
/// environment. The injected shell script logs what it sees there so keyboard
/// issues can be investigated on a real WebView2 without a devtools build.
#[tauri::command]
fn debug_log(message: String) {
    debug_log_line(&message);
}

#[tauri::command]
fn set_server_url(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    url: String,
) -> Result<String, String> {
    let normalized = normalize_server_url(&url)?;
    {
        let mut config = state.config.lock().unwrap();
        config.server_url = Some(normalized.clone());
        save_config(&app, &config)?;
    }

    if let Some(main) = app.get_webview_window(MAIN_WINDOW) {
        let parsed = Url::parse(&normalized).map_err(|err| err.to_string())?;
        main.navigate(parsed).map_err(|err| err.to_string())?;
        let _ = main.unminimize();
        let _ = main.show();
        let _ = main.set_focus();
    }

    if let Some(settings) = app.get_webview_window(SETTINGS_WINDOW) {
        let _ = settings.close();
    }

    Ok(normalized)
}

fn open_settings_impl(app: &tauri::AppHandle) -> Result<(), String> {
    if let Some(window) = app.get_webview_window(SETTINGS_WINDOW) {
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
        return Ok(());
    }

    WebviewWindowBuilder::new(
        app,
        SETTINGS_WINDOW,
        WebviewUrl::App("settings.html".into()),
    )
    .title("Anchor settings")
    .inner_size(560.0, 450.0)
    .resizable(false)
    .maximizable(false)
    .minimizable(false)
    .decorations(false)
    .center()
    .data_directory(webview_data_dir(app))
    .initialization_script(shell_script())
    .enable_clipboard_access()
    .browser_accelerator_keys(false)
    .build()
    .map_err(|err| err.to_string())
    .map(|window| watch_focus(&window, app.clone()))?;

    Ok(())
}

/// Async so the settings window can be created off the main thread (creating a
/// webview window synchronously on Windows deadlocks).
#[tauri::command]
async fn open_settings(app: tauri::AppHandle) -> Result<(), String> {
    open_settings_impl(&app)
}

#[tauri::command]
fn close_settings(app: tauri::AppHandle) {
    if let Some(window) = app.get_webview_window(SETTINGS_WINDOW) {
        let _ = window.close();
    }
}

#[tauri::command]
fn quit_app(app: tauri::AppHandle) {
    app.exit(0);
}

// ---------------------------------------------------------------------------
// Tray
// ---------------------------------------------------------------------------

fn setup_tray(app: &tauri::App) -> tauri::Result<()> {
    let settings = MenuItem::with_id(app, "settings", "Settings…", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "Quit Anchor", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&settings, &quit])?;

    let mut builder = TrayIconBuilder::new()
        .tooltip("Anchor")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id().as_ref() {
            "settings" => {
                let app = app.clone();
                std::thread::spawn(move || {
                    let _ = open_settings_impl(&app);
                });
            }
            "quit" => app.exit(0),
            _ => {}
        });

    if let Some(icon) = app.default_window_icon() {
        builder = builder.icon(icon.clone());
    }

    builder.build(app)?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------

fn main() {
    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _argv, _cwd| {
            if let Some(window) = app.get_webview_window(MAIN_WINDOW) {
                let _ = window.unminimize();
                let _ = window.show();
                let _ = window.set_focus();
            }
        }))
        .plugin(
            tauri_plugin_global_shortcut::Builder::new()
                .with_handler(|app, shortcut, event| {
                    debug_log_line(&format!(
                        "hotkey shortcut={shortcut:?} state={:?}",
                        event.state()
                    ));
                    if !matches!(event.state(), ShortcutState::Pressed) {
                        return;
                    }
                    if !app.state::<AppState>().focused.load(Ordering::SeqCst) {
                        debug_log_line("hotkey ignored: window not focused");
                        return;
                    }
                    if shortcut == &ctrl_q_shortcut() {
                        app.exit(0);
                    } else if shortcut == &ctrl_comma_shortcut() {
                        let app = app.clone();
                        std::thread::spawn(move || {
                            let _ = open_settings_impl(&app);
                        });
                    }
                })
                .build(),
        )
        .manage(AppState {
            config: Mutex::new(Config::default()),
            // The window is focused on startup; focus events correct this if not.
            focused: AtomicBool::new(true),
        })
        .invoke_handler(tauri::generate_handler![
            get_config,
            app_version,
            debug_log,
            set_server_url,
            open_settings,
            close_settings,
            quit_app
        ])
        .setup(|app| {
            let handle = app.handle().clone();

            let config = load_config(&handle);
            *app.state::<AppState>().config.lock().unwrap() = config;

            let window_config = app
                .config()
                .app
                .windows
                .iter()
                .find(|window| window.label == MAIN_WINDOW)
                .expect("`main` window not found in tauri.conf.json")
                .clone();

            let downloads_dir = app
                .path()
                .download_dir()
                .unwrap_or_else(|_| std::env::temp_dir());

            let main_window = WebviewWindowBuilder::from_config(&handle, &window_config)?
                .data_directory(webview_data_dir(&handle))
                .initialization_script(shell_script())
                .enable_clipboard_access()
                .browser_accelerator_keys(false)
                .disable_drag_drop_handler()
                .on_download(move |_webview, event| {
                    match event {
                        DownloadEvent::Requested { url, destination } => {
                            // WebView2 usually fills in a suggested filename
                            // (from Content-Disposition or the anchor's
                            // `download` attribute) which is better than the
                            // URL for blob downloads such as note exports.
                            let suggested = destination
                                .file_name()
                                .and_then(|name| name.to_str())
                                .unwrap_or_default();
                            let filename = if suggested.trim().is_empty() {
                                sanitize_download_filename(
                                    url.path_segments()
                                        .and_then(|mut segments| segments.next_back()),
                                )
                            } else {
                                sanitize_download_filename(Some(suggested))
                            };
                            *destination = unique_download_path(&downloads_dir, &filename);
                        }
                        DownloadEvent::Finished { url, path, success } => {
                            if success {
                                eprintln!("[anchor-tauri] downloaded {url} -> {path:?}");
                            } else {
                                eprintln!("[anchor-tauri] download failed: {url}");
                            }
                        }
                        _ => {}
                    }
                    true
                })
                .on_new_window(|url, _features| {
                    // Links in notes (and anything using window.open) request a
                    // new window. A second Tauri webview would have neither the
                    // injected shell nor the capability, so hand http(s) URLs to
                    // the system browser instead.
                    if matches!(url.scheme(), "http" | "https") {
                        let _ = tauri_plugin_opener::open_url(url.as_str(), None::<&str>);
                    }
                    NewWindowResponse::Deny
                })
                .build()?;

            watch_focus(&main_window, handle.clone());
            // Register right away so Ctrl+Q works from the first paint, even
            // before any focus event arrives.
            let shortcut_handle = handle.clone();
            std::thread::spawn(move || sync_shortcuts(&shortcut_handle, true));

            setup_tray(app)?;
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error while building Anchor")
        .run(|_app, _event| {});
}
