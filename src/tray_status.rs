//! Tray tooltip reflects Windows playback and actual microphone monitor state.
use tray_icon::TrayIcon;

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
        read_output: bool,
    ) {
        if read_output {
            self.output = crate::system_output::default_name()
                .unwrap_or_else(|_| "No playback device".into());
        }
        let text = format_status(enabled, monitor, &self.output);
        if self.last != text {
            match tray.set_tooltip(Some(&text)) {
                Ok(()) => {
                    crate::log(&format!("Tray status: {}", text.replace('\n', " | ")));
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
