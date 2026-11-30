//! Optional mouse-wheel volume controls. The dedicated hook thread never
//! processes keyboard input and consumes only vertical wheel events over
//! SoundFlow's own notification-area icon.
use anyhow::{Context, Result};
use std::{
    cell::RefCell,
    ptr::null_mut,
    sync::atomic::{AtomicBool, Ordering},
    thread::JoinHandle,
};
use windows_sys::{
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
        System::{LibraryLoader::GetModuleHandleW, Threading::GetCurrentThreadId},
        UI::{
            HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext},
            Shell::{NOTIFYICONIDENTIFIER, Shell_NotifyIconGetRect},
            WindowsAndMessaging::*,
        },
    },
    core::GUID,
};
pub const TRAY_WHEEL_MESSAGE: u32 = WM_APP + 24;
// Stable identity for upgrades, and a direct shell lookup without borrowing
// the UI thread's TrayIcon object.
pub const TRAY_GUID: u128 = 0x1ec40663_e1f8_43bf_ba15_b0675120413c;
pub const STEP: i32 = 2;
const WHEEL_DELTA: i32 = 120;
static MIXER: AtomicBool = AtomicBool::new(false);
// Only an event sent by our notification icon can establish genuine hover.
// Some shell versions return the hidden-icons chevron's rectangle when the
// requested icon is hidden. Do not treat that chevron as SoundFlow.
static HOVER: std::sync::Mutex<Option<[i32; 4]>> = std::sync::Mutex::new(None);
pub fn observe(event: &tray_icon::TrayIconEvent) {
    use tray_icon::TrayIconEvent::*;
    let Ok(mut hover) = HOVER.lock() else { return };
    match event {
        Enter { rect, .. } | Move { rect, .. } => {
            let x = rect.position.x.round() as i32;
            let y = rect.position.y.round() as i32;
            *hover = Some([
                x,
                y,
                x.saturating_add(rect.size.width as i32),
                y.saturating_add(rect.size.height as i32),
            ]);
        }
        Leave { .. } => *hover = None,
        _ => {}
    }
}
fn real_hover(rect: RECT) -> bool {
    HOVER
        .try_lock()
        .ok()
        .is_some_and(|h| *h == Some([rect.left, rect.top, rect.right, rect.bottom]))
}
// Windows 11 exposes promotion state for GUID-based notification icons.
// Read only this icon's entry; never change the user's shell settings.
fn promotion_key() -> Option<winreg::RegKey> {
    let hkcu = winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER);
    let parent = hkcu.open_subkey(r"Control Panel\NotifyIconSettings").ok()?;
    for key in parent.enum_keys().filter_map(Result::ok) {
        if let Ok(entry) = parent.open_subkey(key) {
            if entry
                .get_value::<String, _>("IconGuid")
                .ok()
                .is_some_and(|g| {
                    g.trim_matches(['{', '}'])
                        .eq_ignore_ascii_case("1ec40663-e1f8-43bf-ba15-b0675120413c")
                })
            {
                return Some(entry);
            }
        }
    }
    None
}
fn main_tray(root: HWND) -> bool {
    let mut buf = [0u16; 64];
    let len = unsafe { GetClassNameW(root, buf.as_mut_ptr(), buf.len() as i32) };
    len > 0
        && matches!(
            String::from_utf16_lossy(&buf[..len as usize]).as_str(),
            "Shell_TrayWnd" | "Shell_SecondaryTrayWnd"
        )
}
pub fn set_mixer(enabled: bool) {
    MIXER.store(enabled, Ordering::Relaxed);
}
pub fn mixer_enabled() -> bool {
    MIXER.load(Ordering::Relaxed)
}
pub fn next_volume(level: u32, steps: i32) -> u32 {
    (level.min(100) as i32 + steps.clamp(-100, 100) * STEP).clamp(0, 100) as u32
}
#[derive(Default, Debug)]
pub struct Wheel {
    remainder: i32,
}
impl Wheel {
    pub fn take(&mut self, delta: i32) -> i32 {
        let sum = self.remainder + delta.clamp(-32768, 32767);
        self.remainder = sum % WHEEL_DELTA;
        sum / WHEEL_DELTA
    }
    pub fn reset(&mut self) {
        self.remainder = 0;
    }
}
struct State {
    target: HWND,
    icon: HWND,
    rect: Option<RECT>,
    root: HWND,
    wheel: Wheel,
    promotion: Option<winreg::RegKey>,
}
impl Default for State {
    fn default() -> Self {
        Self {
            target: null_mut(),
            icon: null_mut(),
            rect: None,
            root: null_mut(),
            wheel: Wheel::default(),
            promotion: None,
        }
    }
}
thread_local! {static STATE:RefCell<State>=RefCell::new(State::default());}
fn contains(r: RECT, p: POINT) -> bool {
    p.x >= r.left && p.x < r.right && p.y >= r.top && p.y < r.bottom
}
fn tray_root(p: POINT) -> HWND {
    unsafe {
        let h = WindowFromPoint(p);
        if h.is_null() {
            return null_mut();
        }
        let root = GetAncestor(h, GA_ROOT);
        if root.is_null() {
            return null_mut();
        }
        let mut buf = [0u16; 96];
        let len = GetClassNameW(root, buf.as_mut_ptr(), buf.len() as i32);
        if len <= 0 {
            return null_mut();
        }
        let name = String::from_utf16_lossy(&buf[..len as usize]);
        if matches!(
            name.as_str(),
            "Shell_TrayWnd"
                | "Shell_SecondaryTrayWnd"
                | "NotifyIconOverflowWindow"
                | "TopLevelWindowForOverflowXamlIsland"
                | "OverflowFlyout"
        ) {
            root
        } else {
            null_mut()
        }
    }
}
fn clear(s: &mut State) {
    s.rect = None;
    s.root = null_mut();
    s.wheel.reset();
}
fn icon_rect(hwnd: HWND) -> Option<RECT> {
    let id = NOTIFYICONIDENTIFIER {
        cbSize: std::mem::size_of::<NOTIFYICONIDENTIFIER>() as u32,
        hWnd: hwnd,
        uID: 0,
        guidItem: GUID::from_u128(TRAY_GUID),
    };
    let mut rect: RECT = unsafe { std::mem::zeroed() };
    if unsafe { Shell_NotifyIconGetRect(&id, &mut rect) } == 0
        && rect.right > rect.left
        && rect.bottom > rect.top
    {
        Some(rect)
    } else {
        None
    }
}
unsafe extern "system" fn mouse_proc(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32
        && l != 0
        && (w == WM_MOUSEWHEEL as usize || w == WM_MOUSEMOVE as usize)
    {
        let info = unsafe { &*(l as *const MSLLHOOKSTRUCT) };
        let handled = STATE.with(|cell| {
            let Ok(mut s) = cell.try_borrow_mut() else {
                return false;
            };
            if w == WM_MOUSEMOVE as usize {
                if let Ok(mut hover) = HOVER.try_lock() {
                    if hover.is_some_and(|r| {
                        info.pt.x < r[0]
                            || info.pt.y < r[1]
                            || info.pt.x >= r[2]
                            || info.pt.y >= r[3]
                    }) {
                        *hover = None;
                    }
                }
                if s.rect.is_some_and(|r| !contains(r, info.pt)) {
                    clear(&mut s);
                }
                return false;
            }
            let root = tray_root(info.pt);
            if root.is_null() {
                clear(&mut s);
                return false;
            }
            let Some(rect) = icon_rect(s.icon) else {
                clear(&mut s);
                return false;
            };
            if !contains(rect, info.pt) {
                clear(&mut s);
                return false;
            }
            if main_tray(root)
                && !real_hover(rect)
                && !s
                    .promotion
                    .as_ref()
                    .is_some_and(|k| k.get_value::<u32, _>("IsPromoted").ok() == Some(1))
            {
                clear(&mut s);
                return false;
            }
            if s.root != root
                || s.rect.is_none_or(|r| {
                    r.left != rect.left
                        || r.top != rect.top
                        || r.right != rect.right
                        || r.bottom != rect.bottom
                })
            {
                s.wheel.reset();
            }
            s.root = root;
            s.rect = Some(rect);
            let delta = ((info.mouseData >> 16) as u16 as i16) as i32;
            if delta == 0 {
                return false;
            }
            let steps = s.wheel.take(delta);
            if steps == 0 {
                return true;
            }
            // Never run Core Audio, paint UI, write files or wait for the UI in
            // the callback. Windows may remove a slow WH_MOUSE_LL hook.
            unsafe { PostMessageW(s.target, TRAY_WHEEL_MESSAGE, steps as isize as usize, 0) != 0 }
        });
        if handled {
            return 1;
        }
    }
    unsafe { CallNextHookEx(null_mut(), code, w, l) }
}
struct Worker {
    thread_id: u32,
    thread: JoinHandle<()>,
}
pub struct TrayWheel {
    target: HWND,
    icon: HWND,
    worker: Option<Worker>,
}
impl TrayWheel {
    pub fn new(hwnd: HWND, tray: &tray_icon::TrayIcon) -> Self {
        Self {
            target: hwnd,
            icon: tray.window_handle(),
            worker: None,
        }
    }
    pub fn configure(&mut self, enabled: bool) -> Result<()> {
        if enabled && self.worker.is_none() {
            let target = self.target as usize;
            let icon = self.icon as usize;
            let (tx, rx) = std::sync::mpsc::sync_channel(1);
            let thread = std::thread::Builder::new()
                .name("tray-wheel".into())
                .spawn(move || unsafe {
                    SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
                    let mut msg: MSG = std::mem::zeroed();
                    PeekMessageW(&mut msg, null_mut(), 0, 0, PM_NOREMOVE);
                    STATE.with(|s| {
                        let mut s = s.borrow_mut();
                        s.target = target as HWND;
                        s.icon = icon as HWND;
                        s.promotion = promotion_key();
                    });
                    let hook = SetWindowsHookExW(
                        WH_MOUSE_LL,
                        Some(mouse_proc),
                        GetModuleHandleW(std::ptr::null()),
                        0,
                    );
                    if hook.is_null() {
                        let _ = tx.send(Err(std::io::Error::last_os_error()));
                        return;
                    }
                    if tx.send(Ok(GetCurrentThreadId())).is_ok() {
                        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
                            TranslateMessage(&msg);
                            DispatchMessageW(&msg);
                        }
                    }
                    UnhookWindowsHookEx(hook);
                })?;
            let thread_id = match rx.recv().context("Tray wheel thread stopped")? {
                Ok(id) => id,
                Err(e) => {
                    let _ = thread.join();
                    return Err(e.into());
                }
            };
            self.worker = Some(Worker { thread_id, thread });
            crate::log("Dedicated tray mouse-wheel hook registered");
        }
        if !enabled {
            if let Ok(mut h) = HOVER.lock() {
                *h = None;
            }
            if let Some(worker) = self.worker.take() {
                unsafe {
                    PostThreadMessageW(worker.thread_id, WM_QUIT, 0, 0);
                }
                let _ = worker.thread.join();
            }
        }
        Ok(())
    }
}
impl Drop for TrayWheel {
    fn drop(&mut self) {
        let _ = self.configure(false);
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn notches_accumulate_and_reverse() {
        let mut w = Wheel::default();
        assert_eq!(w.take(60), 0);
        assert_eq!(w.take(60), 1);
        assert_eq!(w.take(-240), -2);
        assert_eq!(w.take(90), 0);
        assert_eq!(w.take(-90), 0);
        assert_eq!(w.take(120), 1);
        w.take(100);
        w.reset();
        assert_eq!(w.take(20), 0);
    }
    #[test]
    fn windows_percentage_steps() {
        assert_eq!(next_volume(90, 1), 92);
        assert_eq!(next_volume(1, -1), 0);
        assert_eq!(next_volume(99, 2), 100);
        assert_eq!(next_volume(50, -3), 44);
    }
    #[test]
    fn only_exact_icon_bounds() {
        let r = RECT {
            left: 10,
            top: 20,
            right: 30,
            bottom: 40,
        };
        assert!(contains(r, POINT { x: 10, y: 20 }));
        assert!(!contains(r, POINT { x: 30, y: 20 }));
        assert!(!contains(r, POINT { x: 9, y: 20 }));
    }
}
