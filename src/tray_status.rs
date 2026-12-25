//! Tray tooltip reflects Windows playback and actual microphone monitor state.
use tray_icon::TrayIcon;
use windows_sys::{
    Win32::UI::Shell::{NIF_GUID, NIF_TIP, NIM_MODIFY, NOTIFYICONDATAW, Shell_NotifyIconW},
    core::GUID,
};
fn set_native_tooltip(tray: &TrayIcon, text: &str) -> std::io::Result<()> {
    // tray-icon 0.26.1 omits NIF_GUID in set_tooltip. Set the tooltip
    // using the same identity as the icon and wheel hit test.
    let mut data = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: tray.window_handle(),
        uFlags: NIF_TIP | NIF_GUID,
        guidItem: GUID::from_u128(crate::mouse_wheel::TRAY_GUID),
        ..unsafe { std::mem::zeroed() }
    };
    for (dst, ch) in data.szTip.iter_mut().take(127).zip(text.encode_utf16()) {
        *dst = ch;
    }
    if unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) } != 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

fn short(text: &str, units: usize) -> String {
    if text.encode_utf16().count() <= units {
        return text.to_owned();
    }
    let mut result = String::new();
    let mut left = units.saturating_sub(1);
    for ch in text.chars() {
        let n = ch.len_utf16();
        if n > left {
            break;
        }
        left -= n;
        result.push(ch);
    }
    if units > 0 {
        result.push('…');
    }
    result
}
pub fn format_status(enabled: bool, monitor: Option<&str>, output: &str) -> String {
    let status = if !enabled {
        "Off"
    } else if monitor.is_some() {
        "On"
    } else {
        "Connecting"
    };
    let header = format!("SoundFlow | Monitor: {status}");
    // NOTIFYICONDATA szTip fits 127 UTF-16 code units plus NUL.
    // Reserve room for both distinct playback names when monitoring is active.
    let rest = 127 - header.encode_utf16().count() - "\nOutput: ".len();
    if let Some(device) = monitor.filter(|_| enabled) {
        let available = rest - "\nMonitor to: ".len();
        let a = output.encode_utf16().count().min(available / 2);
        let b = device.encode_utf16().count().min(available - a);
        let a = available - b;
        format!(
            "{header}\nOutput: {}\nMonitor to: {}",
            short(output, a),
            short(device, b)
        )
    } else {
        format!("{header}\nOutput: {}", short(output, rest))
    }
}
pub struct Status {
    output: String,
    last: String,
}
impl Status {
    pub fn new() -> Self {
        Self {
            output: "No playback device".into(),
            last: String::new(),
        }
    }
    pub fn refresh(
        &mut self,
        tray: &TrayIcon,
        enabled: bool,
        monitor: Option<&str>,
        link: &str,
        read_output: bool,
    ) {
        if read_output {
            self.output = crate::system_output::default_status()
                .unwrap_or_else(|_| "No playback device".into());
        }
        let status = format_status(enabled, monitor, &self.output);
        let text = if link.is_empty() {
            status
        } else {
            short(
                &status.replacen("SoundFlow |", &format!("SoundFlow | {link} |"), 1),
                127,
            )
        };
        if read_output || self.last != text {
            // Also restore the current tooltip after Explorer recreates its
            // tray; do not spam logs when only reapplying the same text.
            match set_native_tooltip(tray, &text) {
                Ok(()) => {
                    if self.last != text {
                        crate::log(&format!("Tray status: {}", text.replace('\n', " | ")));
                    }
                    self.last = text;
                }
                Err(e) => crate::log(&format!("Tray tooltip: {e}")),
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reflects_playback_and_monitor() {
        assert_eq!(
            format_status(false, None, "Speakers"),
            "SoundFlow | Monitor: Off\nOutput: Speakers"
        );
        assert!(format_status(true, None, "Speakers").contains("Connecting"));
        assert!(
            format_status(true, Some("Headphones"), "Speakers").contains("Monitor to: Headphones")
        );
        assert!(!format_status(false, Some("Headphones"), "Speakers").contains("Monitor to:"));
    }
    #[test]
    fn fits_windows_unicode_limit() {
        let name = "Audio 🎧 ".repeat(100);
        for (enabled, monitor) in [(false, None), (true, None), (true, Some(name.as_str()))] {
            let value = format_status(enabled, monitor, &name);
            assert!(value.encode_utf16().count() <= 127);
            assert!(value.contains("Output:"));
            if monitor.is_some() {
                assert!(value.contains("Monitor to:"));
            }
        }
    }
}
