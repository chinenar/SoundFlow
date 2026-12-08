//! Inline native numeric editing. Keyboard conversion is confined to this
//! control; neither the global keyboard layout nor keyboard hooks are used.
use crate::{mixer_theme::Theme, panel_ui};
use std::{
    cell::RefCell,
    ptr::{null, null_mut},
};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM},
    Graphics::Gdi::*,
    System::LibraryLoader::GetModuleHandleW,
    UI::{
        Controls::{EM_GETSEL, EM_SETLIMITTEXT, EM_SETSEL},
        Input::KeyboardAndMouse::SetFocus,
        Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
        WindowsAndMessaging::*,
    },
};
pub const BLUR_MESSAGE: u32 = WM_APP + 26;
const SUBCLASS: usize = 1;
struct Editor {
    owner: HWND,
    hwnd: HWND,
    font: HFONT,
    brush: HBRUSH,
    theme: Theme,
    max: u32,
    apply: Box<dyn FnOnce(u32)>,
}
thread_local! {static EDITOR:RefCell<Option<Editor>>=const{RefCell::new(None)};}
fn ascii_digit(ch: char) -> Option<char> {
    if ch.is_ascii_digit() {
        Some(ch)
    } else if ('\u{0e50}'..='\u{0e59}').contains(&ch) {
        char::from_u32('0' as u32 + ch as u32 - 0x0e50)
    } else {
        None
    }
}
fn digit_key(ch: char, l: LPARAM) -> Option<char> {
    // Set-1 make codes for the physical top row, independent of Kedmanee,
    // Pattachote, or another active layout. Do not reinterpret control keys.
    if ch.is_control() {
        return None;
    }
    if l & (1 << 24) == 0 {
        let scan = (l >> 16) & 0xff;
        if (2..=10).contains(&scan) {
            return char::from_u32('1' as u32 + (scan - 2) as u32);
        }
        if scan == 11 {
            return Some('0');
        }
    }
    ascii_digit(ch)
}
fn normalize(s: &str) -> Option<String> {
    s.chars().map(ascii_digit).collect()
}
fn parse(s: &str, max: u32) -> Option<u32> {
    let text = normalize(s.trim())?;
    if text.is_empty() {
        return None;
    }
    let value = text.bytes().fold(0u32, |n, b| {
        n.saturating_mul(10).saturating_add((b - b'0') as u32)
    });
    Some(value.min(max))
}
unsafe fn read(hwnd: HWND) -> String {
    let mut buf = [0u16; 128];
    let n = unsafe { GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}
pub fn active(owner: HWND) -> bool {
    EDITOR.with(|s| s.borrow().as_ref().is_some_and(|e| e.owner == owner))
}
pub fn finish(owner: HWND, apply: bool, focus_owner: bool) {
    let editor = EDITOR.with(|s| {
        let mut s = s.borrow_mut();
        if s.as_ref().is_some_and(|e| e.owner == owner) {
            s.take()
        } else {
            None
        }
    });
    let Some(e) = editor else { return };
    let value = if apply {
        parse(&unsafe { read(e.hwnd) }, e.max)
    } else {
        None
    };
    unsafe {
        RemoveWindowSubclass(e.hwnd, Some(edit_proc), SUBCLASS);
        DestroyWindow(e.hwnd);
        if !e.font.is_null() {
            DeleteObject(e.font as _);
        }
        if !e.brush.is_null() {
            DeleteObject(e.brush as _);
        }
        if focus_owner && IsWindowVisible(owner) != 0 {
            SetFocus(owner);
        }
        InvalidateRect(owner, null(), 0);
    }
    if let Some(value) = value {
        (e.apply)(value);
    }
}
pub fn blur(owner: HWND, child: HWND) {
    if EDITOR.with(|s| {
        s.borrow()
            .as_ref()
            .is_some_and(|e| e.owner == owner && e.hwnd == child)
    }) {
        finish(owner, false, false);
    }
}
pub fn color(hdc: HDC, hwnd: HWND) -> Option<LRESULT> {
    EDITOR.with(|s| {
        s.borrow()
            .as_ref()
            .filter(|e| e.hwnd == hwnd)
            .map(|e| unsafe {
                SetTextColor(hdc, e.theme.fg);
                SetBkColor(hdc, e.theme.selected);
                e.brush as LRESULT
            })
    })
}
pub fn open(
    owner: HWND,
    rect: RECT,
    value: u32,
    max: u32,
    theme: Theme,
    apply: impl FnOnce(u32) + 'static,
) -> bool {
    let old = EDITOR.with(|s| s.borrow().as_ref().map(|e| e.owner));
    if let Some(old) = old {
        finish(old, false, false);
    }
    unsafe {
        let class = wide("EDIT");
        let text = wide(&value.min(max).to_string());
        let hwnd = CreateWindowExW(
            0,
            class.as_ptr(),
            text.as_ptr(),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | ES_CENTER as u32 | ES_AUTOHSCROLL as u32,
            rect.left,
            rect.top,
            rect.right - rect.left,
            rect.bottom - rect.top,
            owner,
            null_mut(),
            GetModuleHandleW(null()),
            null(),
        );
        if hwnd.is_null() {
            return false;
        }
        let font = panel_ui::font("Segoe UI", 15, 500);
        let brush = CreateSolidBrush(theme.selected);
        if SetWindowSubclass(hwnd, Some(edit_proc), SUBCLASS, 0) == 0 {
            DestroyWindow(hwnd);
            if !font.is_null() {
                DeleteObject(font as _);
            }
            if !brush.is_null() {
                DeleteObject(brush as _);
            }
            return false;
        }
        EDITOR.with(|s| {
            *s.borrow_mut() = Some(Editor {
                owner,
                hwnd,
                font,
                brush,
                theme,
                max,
                apply: Box::new(apply),
            })
        });
        SendMessageW(
            hwnd,
            WM_SETFONT,
            if font.is_null() {
                GetStockObject(DEFAULT_GUI_FONT as i32) as usize
            } else {
                font as usize
            },
            1,
        );
        SendMessageW(hwnd, EM_SETLIMITTEXT, 12, 0);
        SetFocus(hwnd);
        SendMessageW(hwnd, EM_SETSEL, 0, -1);
        InvalidateRect(owner, null(), 0);
        true
    }
}
unsafe extern "system" fn edit_proc(
    hwnd: HWND,
    msg: u32,
    w: WPARAM,
    l: LPARAM,
    _id: usize,
    _data: usize,
) -> LRESULT {
    unsafe {
        let owner = GetParent(hwnd);
        match msg {
            WM_CHAR => {
                match w {
                    13 | 9 => {
                        finish(owner, true, true);
                        return 0;
                    }
                    27 => {
                        finish(owner, false, true);
                        return 0;
                    }
                    1 => {
                        SendMessageW(hwnd, EM_SETSEL, 0, -1);
                        return 0;
                    }
                    8 | 3 | 22 | 24 | 26 => {} // backspace/copy/paste/cut/undo
                    _ => {
                        if let Some(d) = char::from_u32(w as u32).and_then(|c| digit_key(c, l)) {
                            return DefSubclassProc(hwnd, msg, d as usize, l);
                        }
                        return 0;
                    }
                }
            }
            WM_PASTE => {
                let before = read(hwnd);
                let mut start = 0u32;
                let mut end = 0u32;
                SendMessageW(
                    hwnd,
                    EM_GETSEL,
                    (&mut start as *mut u32) as usize,
                    (&mut end as *mut u32) as isize,
                );
                let result = DefSubclassProc(hwnd, msg, w, l);
                let after = read(hwnd);
                if let Some(normalized) = normalize(&after) {
                    if normalized != after {
                        let mut pos = 0u32;
                        SendMessageW(hwnd, EM_GETSEL, (&mut pos as *mut u32) as usize, 0);
                        SetWindowTextW(hwnd, wide(&normalized).as_ptr());
                        SendMessageW(hwnd, EM_SETSEL, pos as usize, pos as isize);
                    }
                } else {
                    SetWindowTextW(hwnd, wide(&before).as_ptr());
                    SendMessageW(hwnd, EM_SETSEL, start as usize, end as isize);
                }
                return result;
            }
            WM_KILLFOCUS => {
                PostMessageW(owner, BLUR_MESSAGE, hwnd as usize, 0);
            }
            WM_NCDESTROY => {
                RemoveWindowSubclass(hwnd, Some(edit_proc), SUBCLASS);
                let e = EDITOR.with(|s| {
                    let mut s = s.borrow_mut();
                    if s.as_ref().is_some_and(|e| e.hwnd == hwnd) {
                        s.take()
                    } else {
                        None
                    }
                });
                if let Some(e) = e {
                    if !e.font.is_null() {
                        DeleteObject(e.font as _);
                    }
                    if !e.brush.is_null() {
                        DeleteObject(e.brush as _);
                    }
                }
            }
            _ => {}
        }
        DefSubclassProc(hwnd, msg, w, l)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn physical_number_row_independent_of_layout() {
        // Thai Kedmanee unshifted number-row characters.
        for (i, ch) in "ๅ/-ภถุึคตจ".chars().enumerate() {
            assert_eq!(
                digit_key(ch, ((i + 2) << 16) as isize),
                Some(if i == 9 {
                    '0'
                } else {
                    char::from(b'1' + i as u8)
                })
            );
        }
        assert_eq!(digit_key('๔', 0), Some('4'));
        assert_eq!(digit_key('ก', 0x1e0000), None);
        assert_eq!(digit_key('\u{8}', 0x020000), None);
        assert_eq!(digit_key('7', 0x470000), Some('7'));
    }
    #[test]
    fn numeric_limits_and_thai_paste() {
        assert_eq!(parse("๗๕", 100), Some(75));
        assert_eq!(parse("๑2๕", 200), Some(125));
        assert_eq!(parse("300", 100), Some(100));
        assert_eq!(parse("999999999999", 200), Some(200));
        assert_eq!(parse("", 100), None);
        assert_eq!(parse("12a", 100), None);
        assert_eq!(parse("-1", 100), None);
        assert_eq!(parse("0", 100), Some(0));
    }
}
