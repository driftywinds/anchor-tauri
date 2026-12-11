//! App-specific Ctrl+Q / Ctrl+, handling.
//!
//! `RegisterHotKey` is system wide: it grabs the combination from every other
//! application. The approach here mirrors what a well-behaved desktop app
//! does instead — a low-level keyboard hook that only *observes* the key and
//! always forwards it with `CallNextHookEx`, acting solely when Anchor's own
//! top-level window owns the foreground.
//!
//! WebView2 runs the page in a separate process, so the foreground window is
//! often the WebView2 child HWND rather than our own. Its owning process is
//! therefore resolved through `GetAncestor(.., GA_ROOT)`: the top-level window
//! always belongs to this process.

use std::sync::OnceLock;

use tauri::AppHandle;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::GetCurrentProcessId;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, VK_CONTROL, VK_OEM_COMMA, VK_Q,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetAncestor, GetForegroundWindow, GetMessageW,
    GetWindowThreadProcessId, SetWindowsHookExW, TranslateMessage, GA_ROOT, HC_ACTION,
    KBDLLHOOKSTRUCT, MSG, WH_KEYBOARD_LL, WM_KEYDOWN, WM_SYSKEYDOWN,
};

static APP: OnceLock<AppHandle> = OnceLock::new();

/// Installs the hook on a dedicated thread owning a message loop (required by
/// low-level hooks). Safe to call once; later calls are ignored.
pub fn install(app: AppHandle) {
    if APP.set(app).is_err() {
        return;
    }
    let thread = std::thread::Builder::new()
        .name("anchor-keyboard-hook".to_string())
        .spawn(|| unsafe {
            let module = GetModuleHandleW(std::ptr::null());
            let hook = SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_proc), module, 0);
            if hook.is_null() {
                super::debug_log_line("keyboard hook: SetWindowsHookExW failed");
                return;
            }
            super::debug_log_line("keyboard hook installed");

            // The thread must keep pumping messages for the hook to stay live,
            // and it has to outlive the app, so it simply runs until exit.
            let mut message: MSG = std::mem::zeroed();
            while GetMessageW(&mut message, std::ptr::null_mut(), 0, 0) > 0 {
                TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        });
    if let Err(error) = thread {
        super::debug_log_line(&format!("keyboard hook thread failed: {error}"));
    }
}

/// True when the foreground window belongs to this process, resolving
/// WebView2's child windows up to their top-level owner.
unsafe fn foreground_is_ours() -> bool {
    let foreground = GetForegroundWindow();
    if foreground.is_null() {
        return false;
    }
    let mut pid: u32 = 0;
    GetWindowThreadProcessId(foreground, &mut pid);
    if pid == GetCurrentProcessId() {
        return true;
    }
    let root = GetAncestor(foreground, GA_ROOT);
    if root.is_null() {
        return false;
    }
    let mut root_pid: u32 = 0;
    GetWindowThreadProcessId(root, &mut root_pid);
    root_pid == GetCurrentProcessId()
}

unsafe extern "system" fn keyboard_proc(code: i32, wparam: usize, lparam: isize) -> isize {
    if code == HC_ACTION as i32
        && (wparam == WM_KEYDOWN as usize || wparam == WM_SYSKEYDOWN as usize)
        && GetAsyncKeyState(VK_CONTROL as i32) < 0
        && foreground_is_ours()
    {
        let info = &*(lparam as *const KBDLLHOOKSTRUCT);
        if let Some(app) = APP.get() {
            if info.vkCode == VK_Q as u32 {
                let app = app.clone();
                std::thread::spawn(move || app.exit(0));
            } else if info.vkCode == VK_OEM_COMMA as u32 {
                let app = app.clone();
                std::thread::spawn(move || {
                    let _ = super::open_settings_impl(&app);
                });
            }
        }
    }
    // Always pass the key on — the hook observes, it never swallows.
    CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam)
}
