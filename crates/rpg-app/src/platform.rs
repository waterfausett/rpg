//! Platform-specific app tweaks (the only place for them besides `rpg_core::proc`).

/// Tray-only app: on macOS hide the Dock icon. Nothing to do elsewhere.
#[allow(unused_variables)]
pub fn configure_app(app: &mut tauri::App) {
    #[cfg(target_os = "macos")]
    app.set_activation_policy(tauri::ActivationPolicy::Accessory);
}

/// Make an overlay window never take focus: showing or clicking it leaves the
/// foreground window (e.g. the terminal) active, and keep it out of the taskbar and
/// Alt-Tab. Windows: `WS_EX_NOACTIVATE` and `WS_EX_TOOLWINDOW`, without `WS_EX_APPWINDOW`.
/// tao rewrites the extended style from its own flags on every show, hide, click-through
/// or focusable change (dropping the tool-window bit and adding the app-window bit), so a
/// subclass fixes up each such change as it happens.
/// macOS: `focusable(false)` already stops it becoming key or main (tao), so showing it
/// doesn't take focus; here it is also put on every Space and over full-screen apps, and
/// kept out of Cmd-` window cycling. Clicking it still activates the app (#64).
#[allow(unused_variables)]
pub fn make_non_activating(window: &tauri::WebviewWindow) -> anyhow::Result<()> {
    #[cfg(target_os = "macos")]
    {
        let win = window.clone();
        window.run_on_main_thread(move || {
            use objc2_app_kit::{NSWindow, NSWindowCollectionBehavior as B};
            let Ok(ptr) = win.ns_window() else { return };
            // SAFETY: `ptr` is the live NSWindow behind `win`, used on the main thread.
            let ns: &NSWindow = unsafe { &*ptr.cast::<NSWindow>() };
            ns.setCollectionBehavior(
                ns.collectionBehavior() | B::CanJoinAllSpaces | B::Stationary | B::FullScreenAuxiliary | B::IgnoresCycle,
            );
        })?;
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::Shell::SetWindowSubclass;
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            GetWindowLongPtrW, GetWindowThreadProcessId, SetWindowLongPtrW, GWL_EXSTYLE, WS_EX_NOACTIVATE,
        };
        let hwnd = window.hwnd()?.0 as windows_sys::Win32::Foundation::HWND;
        // SAFETY: `hwnd` is live; a null out-param for the process id is allowed.
        refuse_overlay_activation(unsafe { GetWindowThreadProcessId(hwnd, std::ptr::null_mut()) })?;
        // SAFETY: `hwnd` is the live window handle Tauri just gave us, and this runs on the
        // thread that created it (app setup), as `SetWindowSubclass` requires. The subclass
        // proc only edits the style change it is handed, then defers to the next proc.
        unsafe {
            if SetWindowSubclass(hwnd, Some(keep_tool_window), 1, 0) == 0 {
                anyhow::bail!("SetWindowSubclass failed");
            }
            // Goes through the subclass, which adds the tool-window bit.
            let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, style | WS_EX_NOACTIVATE as isize);
        }
    }
    Ok(())
}

/// The extended style an overlay window keeps whatever else changes: a tool window, never
/// an app window.
#[cfg(any(windows, test))]
fn tool_window_style(ex: u32) -> u32 {
    const WS_EX_TOOLWINDOW: u32 = 0x0000_0080;
    const WS_EX_APPWINDOW: u32 = 0x0004_0000;
    (ex | WS_EX_TOOLWINDOW) & !WS_EX_APPWINDOW
}

/// Whether a window with extended style `ex` is kept from becoming the active window: a
/// non-activating overlay. tao shows a hidden window with `ShowWindow(SW_SHOW)` (all but the
/// first time, and it rewrites the style first, so showing it beforehand doesn't help), which
/// activates it whenever this app owns the foreground, as it does while the quest card is open,
/// and the card closes on that blur. `WS_EX_NOACTIVATE` only stops activation by a click.
#[cfg(any(windows, test))]
fn refuses_activation(ex: u32) -> bool {
    const WS_EX_NOACTIVATE: u32 = 0x0800_0000;
    ex & WS_EX_NOACTIVATE != 0
}

/// Refuse activation of non-activating overlays on the UI thread (`refuses_activation`). A CBT
/// hook sees every activation before it happens, whatever caused it.
#[cfg(windows)]
fn refuse_overlay_activation(ui_thread: u32) -> anyhow::Result<()> {
    use std::sync::atomic::{AtomicBool, Ordering};
    use windows_sys::Win32::UI::WindowsAndMessaging::{SetWindowsHookExW, WH_CBT};
    static INSTALLED: AtomicBool = AtomicBool::new(false);
    if INSTALLED.swap(true, Ordering::SeqCst) {
        return Ok(());
    }
    // SAFETY: a thread hook on this app's own UI thread (no module handle needed); the proc only
    // reads the style of the window it is handed, then defers to the next hook.
    let hook = unsafe { SetWindowsHookExW(WH_CBT, Some(cbt_hook), std::ptr::null_mut(), ui_thread) };
    if hook.is_null() {
        INSTALLED.store(false, Ordering::SeqCst);
        anyhow::bail!("SetWindowsHookExW failed");
    }
    Ok(())
}

#[cfg(windows)]
unsafe extern "system" fn cbt_hook(
    code: i32,
    wparam: windows_sys::Win32::Foundation::WPARAM,
    lparam: windows_sys::Win32::Foundation::LPARAM,
) -> windows_sys::Win32::Foundation::LRESULT {
    use windows_sys::Win32::UI::WindowsAndMessaging::{CallNextHookEx, GetWindowLongPtrW, GWL_EXSTYLE, HCBT_ACTIVATE};
    if code == HCBT_ACTIVATE as i32 {
        // SAFETY: for HCBT_ACTIVATE, wparam is the window about to be activated.
        let ex = unsafe { GetWindowLongPtrW(wparam as windows_sys::Win32::Foundation::HWND, GWL_EXSTYLE) };
        if refuses_activation(ex as u32) {
            return 1; // nonzero: prevent the activation
        }
    }
    // SAFETY: passes the event on unchanged.
    unsafe { CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam) }
}

#[cfg(windows)]
unsafe extern "system" fn keep_tool_window(
    hwnd: windows_sys::Win32::Foundation::HWND,
    msg: u32,
    wparam: windows_sys::Win32::Foundation::WPARAM,
    lparam: windows_sys::Win32::Foundation::LPARAM,
    _id: usize,
    _data: usize,
) -> windows_sys::Win32::Foundation::LRESULT {
    use windows_sys::Win32::UI::Shell::DefSubclassProc;
    use windows_sys::Win32::UI::WindowsAndMessaging::{GWL_EXSTYLE, STYLESTRUCT, WM_STYLECHANGING};
    if msg == WM_STYLECHANGING && wparam as i32 == GWL_EXSTYLE {
        // SAFETY: for WM_STYLECHANGING, lparam points to the STYLESTRUCT being applied.
        let s = unsafe { &mut *(lparam as *mut STYLESTRUCT) };
        s.styleNew = tool_window_style(s.styleNew);
    }
    // SAFETY: passes the message on unchanged to the next window proc.
    unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
}

/// Move and size `window` (physical pixels) in one step, so a window anchored by its
/// bottom-right corner doesn't jump for a frame between a move and a resize. Call on the
/// main thread. Windows: one `SetWindowPos`. Elsewhere: Tauri's size then position.
pub fn set_bounds(window: &tauri::WebviewWindow, x: i32, y: i32, w: u32, h: u32) -> anyhow::Result<()> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::WindowsAndMessaging::{SetWindowPos, SWP_NOACTIVATE, SWP_NOZORDER};
        let hwnd = window.hwnd()?.0 as windows_sys::Win32::Foundation::HWND;
        // SAFETY: `hwnd` is the live handle Tauri gave us; SetWindowPos only reads its arguments.
        let ok = unsafe { SetWindowPos(hwnd, std::ptr::null_mut(), x, y, w as i32, h as i32, SWP_NOZORDER | SWP_NOACTIVATE) };
        if ok == 0 {
            anyhow::bail!("SetWindowPos failed");
        }
    }
    #[cfg(not(windows))]
    {
        window.set_size(tauri::PhysicalSize::new(w, h))?;
        window.set_position(tauri::PhysicalPosition::new(x, y))?;
    }
    Ok(())
}

/// Reads where the pointer is relative to an overlay window, for the click-through
/// polling threads. On Windows it asks the OS directly (cursor, window rect, DPI), so a
/// poll never round-trips through the event loop: Tauri's getters post a message to the
/// main thread and block on a channel, and doing that dozens of times a second for a whole
/// quest went with intermittent crashes. Elsewhere it falls back to those getters.
/// The cursor and an overlay window's top-left, in physical desktop pixels, and the
/// window's scale factor.
pub struct Pointer {
    pub cursor: (f64, f64),
    pub window: (f64, f64),
    pub scale: f64,
}

pub struct PointerProbe {
    #[cfg(windows)]
    hwnd: isize,
    #[cfg(not(windows))]
    win: tauri::WebviewWindow,
}

impl PointerProbe {
    /// One getter call (for the window handle); `None` if the window is gone.
    pub fn new(win: &tauri::WebviewWindow) -> Option<PointerProbe> {
        #[cfg(windows)]
        return win.hwnd().ok().map(|h| PointerProbe { hwnd: h.0 as isize });
        #[cfg(not(windows))]
        return Some(PointerProbe { win: win.clone() });
    }

    /// Where the pointer is now; `None` if the OS can't say.
    pub fn read(&self) -> Option<Pointer> {
        #[cfg(windows)]
        {
            use windows_sys::Win32::Foundation::{HWND, POINT, RECT};
            use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
            use windows_sys::Win32::UI::WindowsAndMessaging::{GetCursorPos, GetWindowRect};
            let hwnd = self.hwnd as HWND;
            let mut p = POINT { x: 0, y: 0 };
            let mut r = RECT { left: 0, top: 0, right: 0, bottom: 0 };
            // SAFETY: plain reads into local out-params. The overlay windows live as long as
            // the app, and a stale handle only makes these calls fail, which we check.
            let (ok_p, ok_r, dpi) = unsafe { (GetCursorPos(&mut p), GetWindowRect(hwnd, &mut r), GetDpiForWindow(hwnd)) };
            if ok_p == 0 || ok_r == 0 || dpi == 0 {
                return None;
            }
            Some(Pointer { cursor: (p.x as f64, p.y as f64), window: (r.left as f64, r.top as f64), scale: dpi as f64 / 96.0 })
        }
        #[cfg(not(windows))]
        match (self.win.cursor_position(), self.win.outer_position(), self.win.scale_factor()) {
            (Ok(c), Ok(p), Ok(s)) => Some(Pointer { cursor: (c.x, c.y), window: (p.x as f64, p.y as f64), scale: s }),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlays_stay_tool_windows() {
        // tao's rewrite: WS_EX_APPWINDOW on, no WS_EX_TOOLWINDOW; NOACTIVATE/LAYERED/TRANSPARENT kept.
        assert_eq!(tool_window_style(0x080C_0138), 0x0808_01B8);
        assert_eq!(tool_window_style(0x0000_0080), 0x0000_0080);
    }

    #[test]
    fn non_activating_overlays_refuse_activation() {
        // A shown overlay (WS_EX_NOACTIVATE) never becomes the active window, even when tao
        // shows it with SW_SHOW while this app has the foreground.
        assert!(refuses_activation(0x0800_0198));
        // The pill while its card is open (focusable: no WS_EX_NOACTIVATE) can take focus, and
        // so can ordinary windows (the settings window).
        assert!(!refuses_activation(0x0000_0198));
        assert!(!refuses_activation(0x0020_0100));
    }
}
