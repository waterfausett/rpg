//! Platform-specific app tweaks (the only place for them besides `rpg_core::proc`).

/// Tray-only app: on macOS hide the Dock icon. Nothing to do elsewhere.
#[allow(unused_variables)]
pub fn configure_app(app: &mut tauri::App) {
    #[cfg(target_os = "macos")]
    app.set_activation_policy(tauri::ActivationPolicy::Accessory);
}

/// Make an overlay window never take focus: showing or clicking it leaves the
/// foreground window (e.g. the terminal) active. Windows: `WS_EX_NOACTIVATE`.
/// macOS: stub for now (#4).
#[allow(unused_variables)]
pub fn make_non_activating(window: &tauri::WebviewWindow) -> anyhow::Result<()> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            GetWindowLongPtrW, SetWindowLongPtrW, GWL_EXSTYLE, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
        };
        let hwnd = window.hwnd()?.0 as windows_sys::Win32::Foundation::HWND;
        // SAFETY: `hwnd` is the live window handle Tauri just gave us; these calls only
        // read and update its extended style bits.
        unsafe {
            let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, style | (WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW) as isize);
        }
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
