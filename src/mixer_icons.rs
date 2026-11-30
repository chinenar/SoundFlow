//! Resolve the icon that Windows associates with each actual audio session.
use crate::mixer_audio::Volume;
use std::ptr::{null, null_mut};
use windows::{
    Win32::{
        Foundation::SIZE,
        UI::Shell::{IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_ICONONLY},
    },
    core::PCWSTR,
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, HWND, LPARAM},
    Graphics::Gdi::{CreateBitmap, DeleteObject},
    Storage::Packaging::Appx::GetApplicationUserModelId,
    System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION},
    UI::{
        Shell::{ExtractIconExW, SHDefExtractIconW},
        WindowsAndMessaging::*,
    },
};

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}
pub fn app_id(pid: u32) -> String {
    if pid == 0 {
        return String::new();
    }
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return String::new();
        }
        let mut size = 0;
        GetApplicationUserModelId(h, &mut size, null_mut());
        let result = if size > 1 && size < 32768 {
            let mut data = vec![0u16; size as usize];
            if GetApplicationUserModelId(h, &mut size, data.as_mut_ptr()) == 0 {
                String::from_utf16_lossy(
                    &data[..data.iter().position(|&x| x == 0).unwrap_or(data.len())],
                )
            } else {
                String::new()
            }
        } else {
            String::new()
        };
        CloseHandle(h);
        result
    }
}
// Audio session icon locations can be quoted, indirect, environment-expanded,
// or use a negative resource ID. Do not interpret them as command lines.
fn parse_location(raw: &str) -> (String, i32) {
    let input = raw.trim().trim_start_matches('@');
    let (path, index) = input
        .rsplit_once(',')
        .and_then(|(p, i)| i.trim().parse::<i32>().ok().map(|i| (p, i)))
        .unwrap_or((input, 0));
    let path = path.trim().trim_matches('"');
    let mut out = String::new();
    let mut rest = path;
    while let Some(i) = rest.find('%') {
        out.push_str(&rest[..i]);
        rest = &rest[i + 1..];
        if let Some(j) = rest.find('%') {
            let var = &rest[..j];
            if let Ok(value) = std::env::var(var) {
                out.push_str(&value)
            } else {
                out.push('%');
                out.push_str(var);
                out.push('%')
            }
            rest = &rest[j + 1..];
        } else {
            out.push('%');
            break;
        }
    }
    out.push_str(rest);
    (out, index)
}
fn resource_icon(location: &str) -> HICON {
    if location.is_empty() {
        return null_mut();
    }
    let (path, index) = parse_location(location);
    if path.is_empty() {
        return null_mut();
    }
    unsafe {
        let path = wide(&path);
        let mut icon: HICON = null_mut();
        let hr = SHDefExtractIconW(path.as_ptr(), index, 0, &mut icon, null_mut(), 32);
        if hr >= 0 && !icon.is_null() {
            return icon;
        }
        if !icon.is_null() {
            DestroyIcon(icon);
            icon = null_mut();
        }
        ExtractIconExW(path.as_ptr(), index, null_mut(), &mut icon, 1);
        icon
    }
}
fn package_icon(aumid: &str) -> HICON {
    if aumid.is_empty() {
        return null_mut();
    }
    unsafe {
        let path = wide(&format!(r"shell:AppsFolder\{aumid}"));
        let Ok(item) = SHCreateItemFromParsingName::<_, _, IShellItemImageFactory>(
            PCWSTR(path.as_ptr()),
            None,
        ) else {
            return null_mut();
        };
        let Ok(bmp) = item.GetImage(SIZE { cx: 32, cy: 32 }, SIIGBF_ICONONLY) else {
            return null_mut();
        };
        let color = bmp.0 as windows_sys::Win32::Graphics::Gdi::HBITMAP;
        let mask = CreateBitmap(32, 32, 1, 1, null());
        let icon = if !mask.is_null() {
            let info = ICONINFO {
                fIcon: 1,
                xHotspot: 0,
                yHotspot: 0,
                hbmMask: mask,
                hbmColor: color,
            };
            CreateIconIndirect(&info)
        } else {
            null_mut()
        };
        if !mask.is_null() {
            DeleteObject(mask as _);
        }
        DeleteObject(color as _);
        icon
    }
}
struct Search {
    pid: u32,
    icon: HICON,
}
unsafe extern "system" fn window_icon_callback(hwnd: HWND, l: LPARAM) -> i32 {
    unsafe {
        let data = &mut *(l as *mut Search);
        let mut pid = 0;
        GetWindowThreadProcessId(hwnd, &mut pid);
        if pid != data.pid || IsWindowVisible(hwnd) == 0 {
            return 1;
        }
        let mut icon = 0usize;
        SendMessageTimeoutW(
            hwnd,
            WM_GETICON,
            ICON_SMALL2 as usize,
            0,
            SMTO_ABORTIFHUNG | SMTO_BLOCK,
            30,
            &mut icon,
        );
        if icon == 0 {
            icon = GetClassLongPtrW(hwnd, GCLP_HICONSM);
        }
        if icon == 0 {
            icon = GetClassLongPtrW(hwnd, GCLP_HICON);
        }
        if icon != 0 {
            data.icon = CopyIcon(icon as HICON);
        }
        if data.icon.is_null() { 1 } else { 0 }
    }
}
fn window_icon(pid: u32) -> HICON {
    if pid == 0 {
        return null_mut();
    }
    let mut data = Search {
        pid,
        icon: null_mut(),
    };
    unsafe {
        EnumWindows(
            Some(window_icon_callback),
            (&mut data as *mut Search) as isize,
        );
    }
    data.icon
}
pub fn key(v: &Volume) -> String {
    if v.system {
        "system-sounds".into()
    } else if !v.aumid.is_empty() {
        format!("app:{}", v.aumid)
    } else if !v.icon_path.is_empty() {
        format!("resource:{}", v.icon_path)
    } else if let Some(path) = &v.exe {
        format!("exe:{path}")
    } else {
        format!("pid:{}", v.pid)
    }
}
pub fn resolve(v: &Volume) -> HICON {
    // A packaged app can use a generic executable icon; the shell knows its logo.
    if !v.aumid.is_empty() {
        let icon = package_icon(&v.aumid);
        if !icon.is_null() {
            return icon;
        }
    }
    // Explicit session metadata, including system sounds.
    let icon = resource_icon(&v.icon_path);
    if !icon.is_null() {
        return icon;
    }
    if v.system {
        // AudioSrv publishes the system-sounds resource on supported Windows
        // builds. Keep a distinct system icon rather than reusing the speaker.
        for path in [
            r"%SystemRoot%\System32\AudioSrv.dll,-203",
            r"%SystemRoot%\System32\imageres.dll,-109",
        ] {
            let icon = resource_icon(path);
            if !icon.is_null() {
                return icon;
            }
        }
    }
    let icon = window_icon(v.pid);
    if !icon.is_null() {
        return icon;
    }
    if let Some(path) = &v.exe {
        let icon = resource_icon(path);
        if !icon.is_null() {
            return icon;
        }
    }
    // Copy the shared generic icon so all cached handles have the same ownership.
    unsafe { CopyIcon(LoadIconW(null_mut(), IDI_APPLICATION)) }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn signed_resource_id_and_quotes() {
        assert_eq!(
            parse_location(r#"@"C:\Windows\System32\AudioSrv.dll",-203"#),
            (r"C:\Windows\System32\AudioSrv.dll".into(), -203)
        );
        assert_eq!(parse_location(r"C:\app.exe"), (r"C:\app.exe".into(), 0));
    }
}
