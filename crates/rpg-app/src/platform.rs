//! Platform-specific app tweaks (the only place for them besides `rpg_core::proc`).

/// Tray-only app: on macOS hide the Dock icon. `LSUIElement` in Info.plist already does this
/// for the bundled app from launch; this covers `cargo run`. Nothing to do elsewhere.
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
/// doesn't take focus. A click would still activate the app, so the window is marked to
/// prevent activation, as a non-activating `NSPanel` is (#64): AppKit's private
/// `_setPreventsActivation:`, which `NSPanel` calls for its non-activating style mask. This
/// keeps tao's own window class (swapping it for an `NSPanel` subclass would break its
/// instance variables). Explicit activation still works, so the quest card can take focus.
/// The window is also put on every Space and over full-screen apps, and kept out of Cmd-`
/// window cycling.
#[allow(unused_variables)]
pub fn make_non_activating(window: &tauri::WebviewWindow) -> anyhow::Result<()> {
    #[cfg(target_os = "macos")]
    {
        use objc2::{sel, ClassType};
        use objc2_app_kit::NSWindow;
        let prevents = sel!(_setPreventsActivation:);
        let can_prevent = NSWindow::class().responds_to(prevents);
        let win = window.clone();
        window.run_on_main_thread(move || {
            use objc2_app_kit::NSWindowCollectionBehavior as B;
            let Ok(ptr) = win.ns_window() else { return };
            // SAFETY: `ptr` is the live NSWindow behind `win`, used on the main thread.
            let ns: &NSWindow = unsafe { &*ptr.cast::<NSWindow>() };
            ns.setCollectionBehavior(
                ns.collectionBehavior() | B::CanJoinAllSpaces | B::Stationary | B::FullScreenAuxiliary | B::IgnoresCycle,
            );
            if can_prevent {
                // SAFETY: NSWindow responds to this selector (checked above); it takes one BOOL.
                unsafe { objc2::msg_send![ns, _setPreventsActivation: true] }
            }
        })?;
        if !can_prevent {
            anyhow::bail!("this macOS has no _setPreventsActivation:, so clicking the window activates the app");
        }
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::Shell::SetWindowSubclass;
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            GetWindowLongPtrW, GetWindowThreadProcessId, SetWindowLongPtrW, SetWindowPos, GWL_EXSTYLE, GWL_STYLE,
            SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, WS_EX_NOACTIVATE,
        };
        let hwnd = window.hwnd()?.0 as windows_sys::Win32::Foundation::HWND;
        // SAFETY: `hwnd` is live; a null out-param for the process id is allowed.
        refuse_overlay_activation(unsafe { GetWindowThreadProcessId(hwnd, std::ptr::null_mut()) })?;
        track_foreground()?;
        // SAFETY: `hwnd` is the live window handle Tauri just gave us, and this runs on the
        // thread that created it (app setup), as `SetWindowSubclass` requires. The subclass
        // proc only edits the style change it is handed, then defers to the next proc.
        unsafe {
            if SetWindowSubclass(hwnd, Some(keep_tool_window), 1, 0) == 0 {
                anyhow::bail!("SetWindowSubclass failed");
            }
            // Both go through the subclass, which adds the tool-window bit and drops the caption.
            let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, style | WS_EX_NOACTIVATE as isize);
            SetWindowLongPtrW(hwnd, GWL_STYLE, GetWindowLongPtrW(hwnd, GWL_STYLE));
            // The frame is cached: make Windows recompute it for the new style.
            let flags = SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE;
            SetWindowPos(hwnd, std::ptr::null_mut(), 0, 0, 0, 0, flags);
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

/// The style an overlay window keeps whatever else changes: a bare popup with no title bar.
/// tao gives undecorated windows a caption, system menu and min/max boxes, and hides them only
/// by sizing the client area over them; Windows still paints that caption over the window now
/// and then (a click, for one), flashing a classic title bar and border.
#[cfg(any(windows, test))]
fn popup_style(style: u32) -> u32 {
    const WS_POPUP: u32 = 0x8000_0000;
    const WS_CAPTION: u32 = 0x00C0_0000;
    const WS_SYSMENU: u32 = 0x0008_0000;
    const WS_THICKFRAME: u32 = 0x0004_0000;
    const WS_MINIMIZEBOX: u32 = 0x0002_0000;
    const WS_MAXIMIZEBOX: u32 = 0x0001_0000;
    (style | WS_POPUP) & !(WS_CAPTION | WS_SYSMENU | WS_THICKFRAME | WS_MINIMIZEBOX | WS_MAXIMIZEBOX)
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

/// The last window outside the overlays to have the foreground (an `HWND`; 0 if none yet).
#[cfg(windows)]
static LAST_FOREGROUND: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

/// Posted to an overlay that was activated, to hand the foreground back afterwards.
#[cfg(windows)]
fn refocus_message() -> u32 {
    use std::sync::OnceLock;
    use windows_sys::Win32::UI::WindowsAndMessaging::RegisterWindowMessageW;
    static MSG: OnceLock<u32> = OnceLock::new();
    *MSG.get_or_init(|| {
        let name: Vec<u16> = "rpg-overlay-refocus\0".encode_utf16().collect();
        // SAFETY: `name` is a NUL-terminated UTF-16 string that outlives the call.
        unsafe { RegisterWindowMessageW(name.as_ptr()) }
    })
}

/// Remember the foreground window whenever it changes, overlays aside, so an overlay that gets
/// activated can hand it back. The CBT hook can't stop every activation: clicking an overlay's
/// page puts keyboard focus in WebView2's window, which belongs to another process, and the
/// activation that brings comes from there, not from this app's UI thread.
#[cfg(windows)]
fn track_foreground() -> anyhow::Result<()> {
    use std::sync::atomic::{AtomicBool, Ordering};
    use windows_sys::Win32::UI::Accessibility::SetWinEventHook;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, EVENT_SYSTEM_FOREGROUND, WINEVENT_OUTOFCONTEXT,
    };
    static INSTALLED: AtomicBool = AtomicBool::new(false);
    if INSTALLED.swap(true, Ordering::SeqCst) {
        return Ok(());
    }
    // SAFETY: an out-of-context hook, called on this (the UI) thread's message loop.
    let hook = unsafe {
        SetWinEventHook(EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND, std::ptr::null_mut(), Some(foreground_changed), 0, 0, WINEVENT_OUTOFCONTEXT)
    };
    if hook.is_null() {
        INSTALLED.store(false, Ordering::SeqCst);
        anyhow::bail!("SetWinEventHook failed");
    }
    // SAFETY: no arguments; a null result is handled by `remember_foreground`.
    remember_foreground(unsafe { GetForegroundWindow() });
    Ok(())
}

#[cfg(windows)]
unsafe extern "system" fn foreground_changed(
    _hook: windows_sys::Win32::UI::Accessibility::HWINEVENTHOOK,
    _event: u32,
    hwnd: windows_sys::Win32::Foundation::HWND,
    _object: i32,
    _child: i32,
    _thread: u32,
    _time: u32,
) {
    remember_foreground(hwnd);
}

#[cfg(windows)]
fn remember_foreground(hwnd: windows_sys::Win32::Foundation::HWND) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetWindowLongPtrW, GWL_EXSTYLE};
    if hwnd.is_null() {
        return;
    }
    // SAFETY: a stale handle only makes this read 0, which counts as not an overlay.
    let ex = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } as u32;
    if !refuses_activation(ex) {
        LAST_FOREGROUND.store(hwnd as isize, std::sync::atomic::Ordering::Relaxed);
    }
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
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetWindowLongPtrW, PostMessageW, SetForegroundWindow, GWL_EXSTYLE, GWL_STYLE, STYLESTRUCT, WA_INACTIVE,
        WM_ACTIVATE, WM_NCACTIVATE, WM_NCPAINT, WM_STYLECHANGING,
    };
    if msg == WM_ACTIVATE && (wparam & 0xFFFF) as u32 != WA_INACTIVE {
        // SAFETY: reads the style of the live window this proc belongs to.
        let ex = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } as u32;
        if refuses_activation(ex) {
            // Activated anyway (see `track_foreground`): give it back once this settles.
            // SAFETY: posts to the window this proc belongs to.
            unsafe { PostMessageW(hwnd, refocus_message(), 0, 0) };
        }
    } else if msg == refocus_message() {
        let prev = LAST_FOREGROUND.load(std::sync::atomic::Ordering::Relaxed);
        if prev != 0 {
            // SAFETY: a stale handle only makes the call fail. This app has the foreground
            // right now (the overlay was just activated), so it may hand it on.
            unsafe { SetForegroundWindow(prev as windows_sys::Win32::Foundation::HWND) };
        }
        return 0;
    }
    if msg == WM_STYLECHANGING {
        // SAFETY: for WM_STYLECHANGING, lparam points to the STYLESTRUCT being applied.
        let s = unsafe { &mut *(lparam as *mut STYLESTRUCT) };
        match wparam as i32 {
            GWL_EXSTYLE => s.styleNew = tool_window_style(s.styleNew),
            GWL_STYLE => s.styleNew = popup_style(s.styleNew),
            _ => {}
        }
    }
    // An overlay has no frame: tao gives the whole window to the client in WM_NCCALCSIZE, and
    // `popup_style` drops the caption tao keeps. Yet DefWindowProc still paints a classic title
    // bar over the page on every focus change: on the pill once it has a region
    // (`clip_to_bottom_right`), and on the banner when a click activates it.
    if msg == WM_NCPAINT {
        return 0;
    }
    if msg == WM_NCACTIVATE {
        // lparam -1: DefWindowProc updates the active state without repainting the frame.
        // SAFETY: passes the message on, with the documented no-repaint lparam.
        return unsafe { DefSubclassProc(hwnd, msg, wparam, -1) };
    }
    // SAFETY: passes the message on unchanged to the next window proc.
    unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
}

/// Turn off the system's own show and hide animation for an overlay, which would fade the
/// window in over the overlay's own entrance (Windows: `DWMWA_TRANSITIONS_FORCEDISABLED`).
/// Nothing to do elsewhere: macOS doesn't animate a borderless window's ordering in.
#[allow(unused_variables)]
pub fn disable_transitions(window: &tauri::WebviewWindow) -> anyhow::Result<()> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_TRANSITIONS_FORCEDISABLED};
        let hwnd = window.hwnd()?.0 as windows_sys::Win32::Foundation::HWND;
        let on: i32 = 1; // a Win32 BOOL
        // SAFETY: `hwnd` is live; the attribute takes a BOOL, passed by pointer with its size.
        let hr = unsafe {
            DwmSetWindowAttribute(hwnd, DWMWA_TRANSITIONS_FORCEDISABLED as u32, (&on as *const i32).cast(), size_of::<i32>() as u32)
        };
        if hr < 0 {
            anyhow::bail!("DwmSetWindowAttribute failed: {hr:#x}");
        }
    }
    Ok(())
}

/// Move and size `window` (physical pixels) in one step, so a window anchored by its
/// bottom-right corner doesn't jump for a frame between a move and a resize. Call on the
/// main thread. Windows: one `SetWindowPos`. Elsewhere: Tauri's size then position.
pub fn set_bounds(window: &tauri::WebviewWindow, x: i32, y: i32, w: u32, h: u32) -> anyhow::Result<()> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::RECT;
        use windows_sys::Win32::UI::WindowsAndMessaging::{GetWindowRect, SetWindowPos, SWP_NOACTIVATE, SWP_NOZORDER};
        let hwnd = window.hwnd()?.0 as windows_sys::Win32::Foundation::HWND;
        let mut r = RECT { left: 0, top: 0, right: 0, bottom: 0 };
        // SAFETY: a plain read into a local out-param; a failed call leaves `r` zeroed.
        let same = unsafe { GetWindowRect(hwnd, &mut r) } != 0
            && (r.left, r.top, r.right - r.left, r.bottom - r.top) == (x, y, w as i32, h as i32);
        if same {
            // Already there: a no-op resize could still have the webview redraw.
            return Ok(());
        }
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

/// Clip `window` to a `w` x `h` (physical pixels) rectangle in its bottom-right corner: it
/// neither draws nor catches the mouse outside it. Windows only: changing the region redraws
/// nothing, where resizing a WebView2 window shows a stale frame. Elsewhere a no-op.
#[allow(unused_variables)]
pub fn clip_to_bottom_right(window: &tauri::WebviewWindow, w: u32, h: u32) -> anyhow::Result<()> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::RECT;
        use windows_sys::Win32::Graphics::Gdi::{CreateRectRgn, DeleteObject, SetWindowRgn};
        use windows_sys::Win32::UI::WindowsAndMessaging::GetWindowRect;
        let hwnd = window.hwnd()?.0 as windows_sys::Win32::Foundation::HWND;
        let mut r = RECT { left: 0, top: 0, right: 0, bottom: 0 };
        // SAFETY: a plain read into a local out-param, checked.
        if unsafe { GetWindowRect(hwnd, &mut r) } == 0 {
            anyhow::bail!("GetWindowRect failed");
        }
        let (ww, wh) = (r.right - r.left, r.bottom - r.top);
        // SAFETY: a new region we own until SetWindowRgn takes it; on failure we free it.
        unsafe {
            let rgn = CreateRectRgn((ww - w as i32).max(0), (wh - h as i32).max(0), ww, wh);
            if rgn.is_null() {
                anyhow::bail!("CreateRectRgn failed");
            }
            if SetWindowRgn(hwnd, rgn, 1) == 0 {
                DeleteObject(rgn);
                anyhow::bail!("SetWindowRgn failed");
            }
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

/// macOS: an app started from Finder, the Dock or at login gets launchd's minimal `PATH`
/// (`/usr/bin:/bin:/usr/sbin:/sbin`), so `gh` and `claude` (and the `node` it runs on) from
/// Homebrew, npm or `~/.local/bin` aren't found. Take `PATH` from the user's login shell, as
/// a terminal has it, plus the usual install dirs. Call in `main` before any thread starts;
/// not on the hooks' `emit` path, which runs from a terminal and must stay fast.
pub fn inherit_shell_path() {
    #[cfg(target_os = "macos")]
    {
        let home = std::env::var("HOME").unwrap_or_default();
        let fallback = ["/opt/homebrew/bin".to_string(), "/usr/local/bin".into(), format!("{home}/.local/bin")];
        let current = std::env::var("PATH").unwrap_or_default();
        let shell = shell_path().unwrap_or_default();
        std::env::set_var("PATH", merge_paths(&[&shell, &current, &fallback.join(":")]));
    }
}

/// `PATH` as the user's login shell sets it, or `None` if the shell fails or takes over 5s.
#[cfg(target_os = "macos")]
fn shell_path() -> Option<String> {
    use std::io::Read;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};
    let shell = std::env::var("SHELL").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "/bin/zsh".into());
    // Interactive too: many people set PATH in ~/.zshrc (nvm, for one). `printenv` prints the
    // exported, colon-joined value in any shell, fish included. Markers skip rc-file chatter.
    let mut child = Command::new(shell)
        .args(["-ilc", &format!("echo {PATH_MARK}; /usr/bin/printenv PATH; echo {PATH_MARK}")])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    let mut out = String::new();
    child.stdout.take()?.read_to_string(&mut out).ok()?;
    marked_path(&out)
}

#[cfg(any(target_os = "macos", test))]
const PATH_MARK: &str = "__RPG_PATH__";

/// The line between the first two `PATH_MARK` lines of `out`.
#[cfg(any(target_os = "macos", test))]
fn marked_path(out: &str) -> Option<String> {
    let mut lines = out.lines().skip_while(|l| l.trim() != PATH_MARK).skip(1);
    let path = lines.next()?.trim();
    (lines.next()?.trim() == PATH_MARK && !path.is_empty()).then(|| path.to_string())
}

/// Join `PATH`-style lists in order, dropping empty and repeated entries.
#[cfg(any(target_os = "macos", test))]
fn merge_paths(lists: &[&str]) -> String {
    let mut seen = Vec::new();
    for dir in lists.iter().flat_map(|l| l.split(':')).filter(|d| !d.is_empty()) {
        if !seen.contains(&dir) {
            seen.push(dir);
        }
    }
    seen.join(":")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_path_is_read_between_the_markers() {
        let out = "Last login: today\n__RPG_PATH__\n/opt/homebrew/bin:/usr/bin\n__RPG_PATH__\n";
        assert_eq!(marked_path(out).as_deref(), Some("/opt/homebrew/bin:/usr/bin"));
        // rc files that print, or a shell that dies before the closing marker
        assert_eq!(marked_path("oh-my-zsh!\n__RPG_PATH__\n/usr/bin\n"), None);
        assert_eq!(marked_path("__RPG_PATH__\n\n__RPG_PATH__\n"), None);
        assert_eq!(marked_path("no markers"), None);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn login_shell_path_is_read() {
        let path = shell_path().expect("no PATH from the login shell");
        assert!(path.split(':').any(|d| d == "/usr/bin"), "{path}");
    }

    #[test]
    fn paths_merge_in_order_without_repeats() {
        let got = merge_paths(&["/opt/homebrew/bin:/usr/bin", "", "/usr/bin:/bin::/usr/sbin", "/opt/homebrew/bin:/usr/local/bin"]);
        assert_eq!(got, "/opt/homebrew/bin:/usr/bin:/bin:/usr/sbin:/usr/local/bin");
    }

    #[test]
    fn overlays_stay_tool_windows() {
        // tao's rewrite: WS_EX_APPWINDOW on, no WS_EX_TOOLWINDOW; NOACTIVATE/LAYERED/TRANSPARENT kept.
        assert_eq!(tool_window_style(0x080C_0138), 0x0808_01B8);
        assert_eq!(tool_window_style(0x0000_0080), 0x0000_0080);
    }

    #[test]
    fn overlays_have_no_title_bar() {
        // tao's undecorated overlay: clip-siblings, caption, system menu, min/max boxes. Kept:
        // clip-siblings (and visible when set); dropped: everything that draws a title bar.
        assert_eq!(popup_style(0x04CB_0000), 0x8400_0000);
        assert_eq!(popup_style(0x14CF_0000), 0x9400_0000);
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
