//! Raw mouse input while hovering over our tray icon; a lightweight legacy
//! wheel fallback covers translated input (e.g. some touchpads). No keyboard
//! registration, no mouse movement recording, and no global input suppression.
use anyhow::{Context, Result};
use std::{
    cell::RefCell,
    collections::VecDeque,
    ptr::null_mut,
    sync::atomic::{AtomicBool, Ordering},
    thread::JoinHandle,
    time::{Duration, Instant},
};
use windows_sys::{
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
        System::{LibraryLoader::GetModuleHandleW, Threading::GetCurrentThreadId},
        UI::{
            HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext},
            Input::{
                GetRawInputData, RAWINPUT, RAWINPUTDEVICE, RAWINPUTHEADER, RID_INPUT,
                RIDEV_INPUTSINK, RIDEV_REMOVE, RIM_TYPEMOUSE, RegisterRawInputDevices,
            },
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
    HOVER.try_lock().ok().is_some_and(|h| {
        h.is_some_and(|v| {
            (v[0] - rect.left).abs() <= 2
                && (v[1] - rect.top).abs() <= 2
                && (v[2] - rect.right).abs() <= 2
                && (v[3] - rect.bottom).abs() <= 2
        })
    })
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
const POLL_MS: u32 = 40;
const MATCH_TIME: Duration = Duration::from_millis(75);
const RAW_WHEEL_FLAG: u16 = 0x0400;
const WORKER_CLASS: &str = "SoundFlow.WheelInput";

#[derive(Default)]
struct Merge {
    legacy: VecDeque<(Instant, i32)>,
    raw: VecDeque<(Instant, i32)>,
}
impl Merge {
    fn match_units(queue: &mut VecDeque<(Instant, i32)>, now: Instant, mut delta: i32) -> i32 {
        queue.retain(|(time, _)| now.saturating_duration_since(*time) <= MATCH_TIME);
        for (_, value) in queue.iter_mut() {
            if delta == 0 {
                break;
            }
            if delta.signum() != value.signum() {
                continue;
            }
            let matched = delta.abs().min(value.abs()) * delta.signum();
            *value -= matched;
            delta -= matched;
        }
        queue.retain(|(_, v)| *v != 0);
        delta
    }
    fn legacy(&mut self, now: Instant, delta: i32) {
        let remaining = Self::match_units(&mut self.raw, now, delta);
        if remaining != 0 {
            self.legacy.push_back((now, remaining));
        }
    }
    fn raw(&mut self, now: Instant, delta: i32) -> i32 {
        let remaining = Self::match_units(&mut self.legacy, now, delta);
        if remaining != 0 {
            self.raw.push_back((now, remaining));
        }
        delta
    }
    fn flush(&mut self, now: Instant) -> Vec<i32> {
        let mut out = Vec::new();
        while self
            .legacy
            .front()
            .is_some_and(|(t, _)| now.saturating_duration_since(*t) >= MATCH_TIME)
        {
            if let Some((_, d)) = self.legacy.pop_front() {
                out.push(d);
            }
        }
        self.raw
            .retain(|(t, _)| now.saturating_duration_since(*t) <= MATCH_TIME);
        out
    }
    fn clear(&mut self) {
        self.raw.clear();
        self.legacy.clear();
    }
}
struct State {
    target: HWND,
    icon: HWND,
    rect: Option<RECT>,
    root: HWND,
    wheel: Wheel,
    promotion: Option<winreg::RegKey>,
    registered: bool,
    announced: bool,
    merge: Merge,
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
            registered: false,
            announced: false,
            merge: Merge::default(),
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
    s.merge.clear();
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
fn register_raw(hwnd: HWND, enable: bool) -> bool {
    let device = RAWINPUTDEVICE {
        usUsagePage: 1,
        usUsage: 2,
        dwFlags: if enable {
            RIDEV_INPUTSINK
        } else {
            RIDEV_REMOVE
        },
        hwndTarget: if enable { hwnd } else { null_mut() },
    };
    unsafe {
        RegisterRawInputDevices(&device, 1, std::mem::size_of::<RAWINPUTDEVICE>() as u32) != 0
    }
}
fn emit(s: &mut State, delta: i32) {
    let steps = s.wheel.take(delta);
    if steps != 0 {
        unsafe {
            PostMessageW(s.target, TRAY_WHEEL_MESSAGE, steps as isize as usize, 0);
        }
    }
}
fn update_target(s: &mut State, hwnd: HWND) {
    // All potentially slow shell calls stay outside the hook callback.
    let mut point: POINT = unsafe { std::mem::zeroed() };
    let root = if unsafe { GetCursorPos(&mut point) } != 0 {
        tray_root(point)
    } else {
        null_mut()
    };
    let found = if root.is_null() {
        None
    } else {
        icon_rect(s.icon).filter(|r| {
            contains(*r, point)
                && (!main_tray(root)
                    || real_hover(*r)
                    || s.promotion
                        .as_ref()
                        .is_some_and(|k| k.get_value::<u32, _>("IsPromoted").ok() == Some(1)))
        })
    };
    if let Some(rect) = found {
        if s.root != root
            || s.rect.is_none_or(|r| {
                r.left != rect.left
                    || r.top != rect.top
                    || r.right != rect.right
                    || r.bottom != rect.bottom
            })
        {
            s.wheel.reset();
            s.merge.clear();
        }
        s.rect = Some(rect);
        s.root = root;
        if !s.registered {
            s.registered = register_raw(hwnd, true);
            if s.registered && !s.announced {
                crate::log("Raw mouse input registered on tray hover");
                s.announced = true;
            }
        }
        let pending = s.merge.flush(Instant::now());
        for delta in pending {
            crate::log(&format!("Tray legacy wheel fallback: {delta}"));
            emit(s, delta);
        }
    } else {
        // Complete an already accepted legacy event before leaving the icon.
        for (_, delta) in std::mem::take(&mut s.merge.legacy) {
            emit(s, delta);
        }
        if s.registered {
            register_raw(hwnd, false);
            s.registered = false;
        }
        clear(s);
    }
}
fn wheel_delta(flags: u16, data: u16) -> Option<i32> {
    if flags & RAW_WHEEL_FLAG != 0 {
        let delta = data as i16 as i32;
        (delta != 0).then_some(delta)
    } else {
        None
    }
}
unsafe fn read_raw(l: LPARAM) -> Option<i32> {
    unsafe {
        let mut raw: RAWINPUT = std::mem::zeroed();
        let mut size = std::mem::size_of::<RAWINPUT>() as u32;
        let got = GetRawInputData(
            l as _,
            RID_INPUT,
            (&mut raw as *mut RAWINPUT).cast(),
            &mut size,
            std::mem::size_of::<RAWINPUTHEADER>() as u32,
        );
        if got == u32::MAX
            || got
                < std::mem::size_of::<RAWINPUTHEADER>() as u32
                    + std::mem::size_of::<windows_sys::Win32::UI::Input::RAWMOUSE>() as u32
            || raw.header.dwType != RIM_TYPEMOUSE
        {
            return None;
        }
        let buttons = raw.data.mouse.Anonymous.Anonymous;
        wheel_delta(buttons.usButtonFlags, buttons.usButtonData)
    }
}
unsafe extern "system" fn worker_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_TIMER => {
                STATE.with(|state| {
                    if let Ok(mut s) = state.try_borrow_mut() {
                        update_target(&mut s, hwnd);
                    }
                });
                0
            }
            WM_INPUT => {
                if let Some(delta) = read_raw(l) {
                    STATE.with(|state| {
                        if let Ok(mut s) = state.try_borrow_mut() {
                            let mut p: POINT = std::mem::zeroed();
                            if GetCursorPos(&mut p) != 0
                                && s.rect.is_some_and(|r| contains(r, p))
                                && tray_root(p) == s.root
                            {
                                let d = s.merge.raw(Instant::now(), delta);
                                crate::log(&format!("Tray raw wheel: {delta}"));
                                emit(&mut s, d);
                            }
                        }
                    });
                }
                DefWindowProcW(hwnd, msg, w, l)
            }
            _ => DefWindowProcW(hwnd, msg, w, l),
        }
    }
}
unsafe extern "system" fn mouse_proc(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    // Fallback only: the raw input route works even if Windows removes this
    // hook. No registry/shell IO, audio calls, or wait in this callback.
    if code == HC_ACTION as i32 && w == WM_MOUSEWHEEL as usize && l != 0 {
        let info = unsafe { &*(l as *const MSLLHOOKSTRUCT) };
        STATE.with(|cell| {
            if let Ok(mut s) = cell.try_borrow_mut() {
                if s.rect.is_some_and(|r| contains(r, info.pt)) {
                    let delta = (info.mouseData >> 16) as u16 as i16 as i32;
                    if s.registered {
                        s.merge.legacy(Instant::now(), delta);
                    } else {
                        emit(&mut s, delta);
                    }
                }
            }
        });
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
                    let module = GetModuleHandleW(std::ptr::null());
                    let class: Vec<u16> = WORKER_CLASS.encode_utf16().chain(Some(0)).collect();
                    let wc = WNDCLASSW {
                        lpfnWndProc: Some(worker_proc),
                        hInstance: module,
                        lpszClassName: class.as_ptr(),
                        ..std::mem::zeroed()
                    };
                    if RegisterClassW(&wc) == 0
                        && std::io::Error::last_os_error().raw_os_error() != Some(1410)
                    {
                        let _ = tx.send(Err(std::io::Error::last_os_error()));
                        return;
                    }
                    let window = CreateWindowExW(
                        0,
                        class.as_ptr(),
                        std::ptr::null(),
                        0,
                        0,
                        0,
                        0,
                        0,
                        HWND_MESSAGE,
                        null_mut(),
                        module,
                        std::ptr::null(),
                    );
                    if window.is_null() {
                        let _ = tx.send(Err(std::io::Error::last_os_error()));
                        return;
                    }
                    let timer = SetTimer(window, 1, POLL_MS, None);
                    if timer == 0 {
                        let _ = tx.send(Err(std::io::Error::last_os_error()));
                        DestroyWindow(window);
                        return;
                    }
                    let hook = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_proc), module, 0);
                    // Raw input remains usable if the optional fallback is unavailable.
                    if tx.send(Ok(GetCurrentThreadId())).is_ok() {
                        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
                            TranslateMessage(&msg);
                            DispatchMessageW(&msg);
                        }
                    }
                    if !hook.is_null() {
                        UnhookWindowsHookEx(hook);
                    }
                    KillTimer(window, timer);
                    STATE.with(|s| {
                        let mut s = s.borrow_mut();
                        if s.registered {
                            register_raw(window, false);
                            s.registered = false;
                        }
                    });
                    DestroyWindow(window);
                })?;
            let thread_id = match rx.recv().context("Tray wheel thread stopped")? {
                Ok(id) => id,
                Err(e) => {
                    let _ = thread.join();
                    return Err(e.into());
                }
            };
            self.worker = Some(Worker { thread_id, thread });
            crate::log("Tray raw-input worker started (legacy wheel fallback)");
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
    fn signed_raw_wheel_only() {
        assert_eq!(wheel_delta(0x0400, 120), Some(120));
        assert_eq!(wheel_delta(0x0400, (-120i16) as u16), Some(-120));
        assert_eq!(wheel_delta(0x0800, 120), None);
        assert_eq!(wheel_delta(0x0400, 0), None);
    }
    #[test]
    fn raw_and_legacy_do_not_double_count() {
        let t = Instant::now();
        let mut m = Merge::default();
        m.legacy(t, 120);
        assert_eq!(m.raw(t, 60), 60);
        assert_eq!(m.raw(t, 60), 60);
        assert!(m.flush(t + MATCH_TIME).is_empty());
        assert_eq!(m.raw(t + MATCH_TIME, 120), 120);
        m.legacy(t + MATCH_TIME, 120);
        assert!(m.flush(t + MATCH_TIME + MATCH_TIME).is_empty());
        m.legacy(t + MATCH_TIME + MATCH_TIME, -120);
        assert_eq!(
            m.flush(t + MATCH_TIME + MATCH_TIME + MATCH_TIME),
            vec![-120]
        );
    }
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
