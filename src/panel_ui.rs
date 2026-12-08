//! Shared lightweight Win32 painting primitives for Monitor and Settings.
use crate::mixer_theme::Theme;
use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use std::{
    cell::RefCell,
    ptr::{null, null_mut},
};
use windows_sys::Win32::{
    Foundation::{HWND, POINT, RECT},
    Graphics::Gdi::*,
    System::LibraryLoader::GetModuleHandleW,
    UI::WindowsAndMessaging::*,
};
pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}
pub fn r(l: i32, t: i32, rr: i32, b: i32) -> RECT {
    RECT {
        left: l,
        top: t,
        right: rr,
        bottom: b,
    }
}
pub fn contains(r: RECT, x: i32, y: i32) -> bool {
    x >= r.left && x < r.right && y >= r.top && y < r.bottom
}
pub fn coords(l: isize) -> (i32, i32) {
    ((l as u16 as i16) as i32, ((l >> 16) as u16 as i16) as i32)
}
pub unsafe fn font(face: &str, size: i32, weight: i32) -> HFONT {
    unsafe {
        CreateFontW(
            -size,
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            1,
            0,
            0,
            5,
            0,
            wide(face).as_ptr(),
        )
    }
}
pub unsafe fn text(
    h: HDC,
    s: &str,
    mut rect: RECT,
    color: u32,
    size: i32,
    weight: i32,
    flags: u32,
) {
    unsafe {
        let f = font("Segoe UI", size, weight);
        let old = SelectObject(
            h,
            if f.is_null() {
                GetStockObject(DEFAULT_GUI_FONT as i32)
            } else {
                f as _
            },
        );
        SetTextColor(h, color);
        SetBkMode(h, TRANSPARENT as i32);
        let v: Vec<u16> = s.encode_utf16().collect();
        DrawTextW(
            h,
            v.as_ptr(),
            v.len() as i32,
            &mut rect,
            flags | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
        );
        SelectObject(h, old);
        if !f.is_null() {
            DeleteObject(f as _);
        }
    }
}
pub unsafe fn fill(h: HDC, rect: RECT, color: u32) {
    unsafe {
        let b = CreateSolidBrush(color);
        if !b.is_null() {
            FillRect(h, &rect, b);
            DeleteObject(b as _);
        }
    }
}
pub unsafe fn round(h: HDC, rect: RECT, color: u32, radius: i32) {
    unsafe {
        let b = CreateSolidBrush(color);
        if b.is_null() {
            return;
        }
        let old = SelectObject(h, b as _);
        let pen = SelectObject(h, GetStockObject(NULL_PEN));
        RoundRect(
            h,
            rect.left,
            rect.top,
            rect.right,
            rect.bottom,
            radius,
            radius,
        );
        SelectObject(h, pen);
        SelectObject(h, old);
        DeleteObject(b as _);
    }
}
pub unsafe fn line(h: HDC, points: &[POINT], color: u32, width: i32) {
    unsafe {
        let p = CreatePen(PS_SOLID, width, color);
        if p.is_null() {
            return;
        }
        let old = SelectObject(h, p as _);
        Polyline(h, points.as_ptr(), points.len() as i32);
        SelectObject(h, old);
        DeleteObject(p as _);
    }
}
pub unsafe fn icon(h: HDC, glyph: u16, rect: RECT, color: u32, size: i32) {
    unsafe {
        let f = font("Segoe MDL2 Assets", size, 400);
        let old = SelectObject(h, f as _);
        SetTextColor(h, color);
        SetBkMode(h, TRANSPARENT as i32);
        let mut rect = rect;
        DrawTextW(
            h,
            &glyph,
            1,
            &mut rect,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
        );
        SelectObject(h, old);
        if !f.is_null() {
            DeleteObject(f as _);
        }
    }
}
pub unsafe fn chevron(h: HDC, x: i32, y: i32, color: u32) {
    unsafe {
        line(
            h,
            &[
                POINT { x: x - 5, y: y - 2 },
                POINT { x, y: y + 3 },
                POINT { x: x + 5, y: y - 2 },
            ],
            color,
            2,
        );
    }
}
pub unsafe fn header(h: HDC, w: i32, title: &str, subtitle: &str, t: Theme) {
    unsafe {
        text(h, title, r(20, 9, w - 54, 38), t.fg, 22, 600, DT_LEFT);
        text(
            h,
            subtitle,
            r(20, 38, w - 20, 60),
            t.muted,
            13,
            400,
            DT_LEFT,
        );
        icon(h, 0xe8bb, r(w - 44, 8, w - 8, 42), t.muted, 14);
    }
}
pub unsafe fn field(h: HDC, y: i32, label: &str, value: &str, w: i32, t: Theme) {
    unsafe {
        text(
            h,
            label,
            r(20, y, w - 20, y + 22),
            t.muted,
            13,
            500,
            DT_LEFT,
        );
        round(h, r(20, y + 25, w - 20, y + 65), t.surface, 9);
        text(
            h,
            value,
            r(32, y + 25, w - 54, y + 65),
            t.fg,
            15,
            400,
            DT_LEFT,
        );
        chevron(h, w - 37, y + 45, t.fg);
    }
}
pub unsafe fn slider(
    h: HDC,
    y: i32,
    label: &str,
    value: u32,
    max: u32,
    suffix: &str,
    w: i32,
    t: Theme,
) {
    unsafe {
        text(h, label, r(20, y, w - 112, y + 24), t.fg, 14, 500, DT_LEFT);
        round(h, r(w - 105, y, w - 20, y + 24), t.surface, 6);
        text(
            h,
            &format!("{value}{suffix}"),
            r(w - 101, y, w - 25, y + 24),
            t.fg,
            15,
            600,
            DT_RIGHT,
        );
        let x = 24 + ((w - 48) * value.min(max) as i32 / max as i32);
        round(h, r(24, y + 39, w - 24, y + 43), t.track, 4);
        if x > 24 {
            round(h, r(24, y + 39, x, y + 43), t.accent, 4);
        }
        round(h, r(x - 6, y + 30, x + 6, y + 52), t.accent, 8);
    }
}
pub fn slider_value(x: i32, w: i32, max: u32) -> u32 {
    (((x - 24).clamp(0, w - 48) as f32 / (w - 48) as f32) * max as f32).round() as u32
}
pub unsafe fn button(h: HDC, rect: RECT, label: &str, color: u32, fg: u32) {
    unsafe {
        round(h, rect, color, 10);
        text(h, label, rect, fg, 15, 600, DT_CENTER);
    }
}
pub unsafe fn paint(hwnd: HWND, draw: impl FnOnce(HDC, RECT)) {
    unsafe {
        let mut ps: PAINTSTRUCT = std::mem::zeroed();
        let screen = BeginPaint(hwnd, &mut ps);
        let mut rect: RECT = std::mem::zeroed();
        GetClientRect(hwnd, &mut rect);
        let h = CreateCompatibleDC(screen);
        let bmp = CreateCompatibleBitmap(screen, rect.right, rect.bottom);
        if !h.is_null() && !bmp.is_null() {
            let old = SelectObject(h, bmp as _);
            draw(h, rect);
            BitBlt(screen, 0, 0, rect.right, rect.bottom, h, 0, 0, SRCCOPY);
            SelectObject(h, old);
        } else {
            draw(screen, rect);
        }
        if !bmp.is_null() {
            DeleteObject(bmp as _);
        }
        if !h.is_null() {
            DeleteDC(h);
        }
        EndPaint(hwnd, &ps);
    }
}
pub fn window(class: &str, title: &str, w: i32, h: i32, proc: WNDPROC) -> Result<HWND> {
    unsafe {
        let instance = GetModuleHandleW(null());
        let cls = wide(class);
        let wc = WNDCLASSW {
            lpfnWndProc: proc,
            hInstance: instance,
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            lpszClassName: cls.as_ptr(),
            ..std::mem::zeroed()
        };
        if RegisterClassW(&wc) == 0 {
            bail!("Register {class}: {}", std::io::Error::last_os_error())
        }
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW,
            cls.as_ptr(),
            wide(title).as_ptr(),
            WS_POPUP | WS_CLIPCHILDREN,
            0,
            0,
            w,
            h,
            null_mut(),
            null_mut(),
            instance,
            null(),
        );
        if hwnd.is_null() {
            bail!("Create {class}: {}", std::io::Error::last_os_error())
        }
        let region = CreateRoundRectRgn(0, 0, w + 1, h + 1, 16, 16);
        if SetWindowRgn(hwnd, region, 1) == 0 {
            DeleteObject(region as _);
        }
        Ok(hwnd)
    }
}
// These are modeless floating utility windows, not tray flyouts.
#[derive(Clone, Copy)]
pub enum Panel {
    Monitor,
    Settings,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Position {
    x: i32,
    y: i32,
}
#[derive(Default, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct Positions {
    monitor: Option<Position>,
    settings: Option<Position>,
}
impl Positions {
    fn path() -> Result<std::path::PathBuf> {
        Ok(crate::config::Config::path()?.with_file_name("panel-positions.toml"))
    }
    fn load() -> Self {
        Self::path()
            .ok()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|s| toml::from_str(&s).ok())
            .unwrap_or_default()
    }
    fn get(&self, panel: Panel) -> Option<Position> {
        match panel {
            Panel::Monitor => self.monitor,
            Panel::Settings => self.settings,
        }
    }
    fn put(&mut self, panel: Panel, pos: Position) {
        match panel {
            Panel::Monitor => self.monitor = Some(pos),
            Panel::Settings => self.settings = Some(pos),
        }
    }
    fn save(&self) -> Result<()> {
        let path = Self::path()?;
        std::fs::create_dir_all(path.parent().unwrap())?;
        let temp = path.with_extension("toml.tmp");
        std::fs::write(&temp, toml::to_string_pretty(self)?)?;
        std::fs::rename(temp, path)?;
        Ok(())
    }
}
thread_local! {
    static POSITIONS:RefCell<Positions>=RefCell::new(Positions::load());
}
fn clamp_position(pos: Position, work: RECT, w: i32, h: i32) -> Position {
    Position {
        x: pos.x.clamp(work.left, (work.right - w).max(work.left)),
        y: pos.y.clamp(work.top, (work.bottom - h).max(work.top)),
    }
}
pub fn remember(hwnd: HWND, panel: Panel) {
    unsafe {
        if IsWindowVisible(hwnd) == 0 {
            return;
        }
        let mut bounds: RECT = std::mem::zeroed();
        if GetWindowRect(hwnd, &mut bounds) == 0 {
            return;
        }
        let pos = Position {
            x: bounds.left,
            y: bounds.top,
        };
        POSITIONS.with(|cell| {
            let mut positions = cell.borrow_mut();
            if positions.get(panel) == Some(pos) {
                return;
            }
            positions.put(panel, pos);
            if let Err(e) = positions.save() {
                crate::log(&format!("Floating window position: {e}"));
            }
        });
    }
}
// Keep the custom close button and all content interactive. The remaining
// title/subtitle region behaves like an ordinary native Windows title bar.
pub fn hit_test(hwnd: HWND, l: isize) -> isize {
    unsafe {
        let (x, y) = coords(l);
        let mut point = POINT { x, y };
        ScreenToClient(hwnd, &mut point);
        let mut rect: RECT = std::mem::zeroed();
        GetClientRect(hwnd, &mut rect);
        if point.x >= 0 && point.x < rect.right - 48 && point.y >= 0 && point.y < 60 {
            HTCAPTION as isize
        } else {
            HTCLIENT as isize
        }
    }
}
pub fn show(hwnd: HWND, w: i32, h: i32, panel: Panel) {
    unsafe {
        if IsWindowVisible(hwnd) == 0 {
            let saved = POSITIONS.with(|p| p.borrow().get(panel));
            let mut pt: POINT = std::mem::zeroed();
            GetCursorPos(&mut pt);
            let monitor = if let Some(pos) = saved {
                let rect = r(
                    pos.x,
                    pos.y,
                    pos.x.saturating_add(w),
                    pos.y.saturating_add(h),
                );
                MonitorFromRect(&rect, MONITOR_DEFAULTTONEAREST)
            } else {
                MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST)
            };
            let mut info: MONITORINFO = std::mem::zeroed();
            info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
            if GetMonitorInfoW(monitor, &mut info) != 0 {
                let pos = saved.unwrap_or(Position {
                    x: info.rcWork.left + (info.rcWork.right - info.rcWork.left - w) / 2,
                    y: info.rcWork.top + (info.rcWork.bottom - info.rcWork.top - h) / 2,
                });
                let pos = clamp_position(pos, info.rcWork, w, h);
                SetWindowPos(hwnd, HWND_NOTOPMOST, pos.x, pos.y, w, h, SWP_NOACTIVATE);
            }
            ShowWindow(hwnd, SW_SHOW);
        }
        SetWindowPos(
            hwnd,
            HWND_TOP,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        );
        SetForegroundWindow(hwnd);
        InvalidateRect(hwnd, null(), 0);
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn independent_positions_and_legacy_default() {
        let mut p = Positions::default();
        p.put(Panel::Monitor, Position { x: -1200, y: 80 });
        p.put(Panel::Settings, Position { x: 200, y: 350 });
        let read: Positions = toml::from_str(&toml::to_string(&p).unwrap()).unwrap();
        assert_eq!(p, read);
        assert_eq!(read.get(Panel::Monitor), Some(Position { x: -1200, y: 80 }));
        assert_eq!(read.get(Panel::Settings), Some(Position { x: 200, y: 350 }));
        assert_eq!(
            toml::from_str::<Positions>("").unwrap(),
            Positions::default()
        );
    }
    #[test]
    fn saved_positions_are_recovered_when_monitor_changes() {
        assert_eq!(
            clamp_position(Position { x: -2000, y: 900 }, r(0, 0, 1920, 1040), 430, 450),
            Position { x: 0, y: 590 }
        );
        assert_eq!(
            clamp_position(Position { x: -1500, y: 80 }, r(-1920, 0, 0, 1040), 430, 450),
            Position { x: -1500, y: 80 }
        );
    }
}
