//! Persisted UI preferences and transactional global shortcut registration.
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::ptr::null_mut;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
pub const MONITOR_ID: i32 = 1;
pub const MIXER_ID: i32 = 2;
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemeMode {
    #[default]
    System,
    Dark,
    Light,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Shortcut {
    pub modifiers: u32,
    pub key: u32,
}
impl Shortcut {
    pub fn valid(self) -> bool {
        self.modifiers != 0
            && self.modifiers & !(MOD_ALT | MOD_CONTROL | MOD_SHIFT | MOD_WIN) == 0
            && matches!(self.key,0x30..=0x39|0x41..=0x5a|0x70..=0x87|0xba..=0xc0|0xdb..=0xde)
            && self.key != 0x7b // F12 reserved for debugger
    }
    pub fn display(self) -> String {
        let mut parts = Vec::new();
        for (flag, name) in [
            (MOD_CONTROL, "Ctrl"),
            (MOD_ALT, "Alt"),
            (MOD_SHIFT, "Shift"),
            (MOD_WIN, "Win"),
        ] {
            if self.modifiers & flag != 0 {
                parts.push(name.to_owned());
            }
        }
        parts.push(match self.key {
            0x30..=0x39 | 0x41..=0x5a => char::from_u32(self.key).unwrap_or('?').to_string(),
            0x70..=0x87 => format!("F{}", self.key - 0x6f),
            0xba => ";".into(),
            0xbb => "=".into(),
            0xbc => ",".into(),
            0xbd => "-".into(),
            0xbe => ".".into(),
            0xbf => "/".into(),
            0xc0 => "\u{0060}".into(),
            0xdb => "[".into(),
            0xdc => "\\".into(),
            0xdd => "]".into(),
            0xde => "'".into(),
            _ => format!("VK {}", self.key),
        });
        parts.join(" + ")
    }
    pub fn from_key(key: u32) -> Option<Self> {
        let mut modifiers = 0;
        unsafe {
            for (vk, flag) in [
                (VK_CONTROL, MOD_CONTROL),
                (VK_MENU, MOD_ALT),
                (VK_SHIFT, MOD_SHIFT),
                (VK_LWIN, MOD_WIN),
                (VK_RWIN, MOD_WIN),
            ] {
                if GetKeyState(vk as i32) < 0 {
                    modifiers |= flag;
                }
            }
        }
        let result = Self { modifiers, key };
        result.valid().then_some(result)
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Preferences {
    pub monitor: Shortcut,
    pub mixer: Shortcut,
    pub theme: ThemeMode,
    pub wheel_tray: bool,
    pub wheel_mixer: bool,
    pub latency: crate::latency::Mode,
}
impl Default for Preferences {
    fn default() -> Self {
        Self {
            monitor: Shortcut {
                modifiers: MOD_WIN,
                key: VK_OEM_2 as u32,
            },
            mixer: Shortcut {
                modifiers: MOD_ALT,
                key: b'M' as u32,
            },
            theme: ThemeMode::System,
            wheel_tray: true,
            wheel_mixer: false,
            latency: crate::latency::Mode::Balanced,
        }
    }
}
impl Preferences {
    fn path() -> Result<std::path::PathBuf> {
        Ok(crate::config::Config::path()?.with_file_name("preferences.toml"))
    }
    pub fn validate(&self) -> Result<()> {
        if !self.monitor.valid() || !self.mixer.valid() {
            bail!("Use a modifier and a letter, number, function or punctuation key.")
        }
        if self.monitor == self.mixer {
            bail!("The two shortcuts must be different.")
        }
        Ok(())
    }
    pub fn load() -> Self {
        let result = (|| -> Result<Self> {
            let p: Self = toml::from_str(&std::fs::read_to_string(Self::path()?)?)?;
            p.validate()?;
            Ok(p)
        })();
        result.unwrap_or_default()
    }
    pub fn save(&self) -> Result<()> {
        self.validate()?;
        let path = Self::path()?;
        std::fs::create_dir_all(path.parent().unwrap())?;
        let temp = path.with_extension("toml.tmp");
        std::fs::write(&temp, toml::to_string_pretty(self)?)?;
        std::fs::rename(&temp, path).context("Save preferences")
    }
}
pub struct Hotkeys {
    active: [bool; 2],
    pub prefs: Preferences,
}
impl Hotkeys {
    pub fn new(prefs: Preferences) -> Self {
        let mut this = Self {
            active: [false; 2],
            prefs,
        };
        this.register_missing();
        this
    }
    pub fn register_missing(&mut self) {
        for (i, (id, s)) in [
            (MONITOR_ID, self.prefs.monitor),
            (MIXER_ID, self.prefs.mixer),
        ]
        .into_iter()
        .enumerate()
        {
            if self.active[i] {
                continue;
            }
            self.active[i] =
                unsafe { RegisterHotKey(null_mut(), id, s.modifiers | MOD_NOREPEAT, s.key) } != 0;
            if !self.active[i] {
                crate::log(&format!(
                    "Shortcut {} registration failed: {}",
                    s.display(),
                    std::io::Error::last_os_error()
                ));
            }
            crate::log(&format!(
                "Shortcut {}: {}",
                s.display(),
                if self.active[i] {
                    "registered"
                } else {
                    "unavailable"
                }
            ));
        }
    }
    fn unregister(&mut self) {
        for (i, id) in [MONITOR_ID, MIXER_ID].into_iter().enumerate() {
            if self.active[i] {
                unsafe {
                    UnregisterHotKey(null_mut(), id);
                }
                self.active[i] = false;
            }
        }
    }
    pub fn status(&self) -> String {
        let mut missing = Vec::new();
        if !self.active[0] {
            missing.push(self.prefs.monitor.display());
        }
        if !self.active[1] {
            missing.push(self.prefs.mixer.display());
        }
        if missing.is_empty() {
            String::new()
        } else {
            format!("Unavailable: {}", missing.join(", "))
        }
    }
    pub fn apply(&mut self, next: Preferences) -> Result<()> {
        next.validate()?;
        let old = self.prefs.clone();
        if next.monitor == old.monitor && next.mixer == old.mixer {
            next.save()?;
            self.prefs = next;
            self.register_missing();
            return Ok(());
        }
        self.unregister();
        self.prefs = next;
        self.register_missing();
        if (!self.active[0] && self.prefs.monitor != old.monitor)
            || (!self.active[1] && self.prefs.mixer != old.mixer)
        {
            let error = self.status();
            self.unregister();
            self.prefs = old;
            self.register_missing();
            bail!("{error}. Previous shortcuts restored.")
        }
        if let Err(e) = self.prefs.save() {
            self.unregister();
            self.prefs = old;
            self.register_missing();
            return Err(e);
        }
        Ok(())
    }
}
impl Drop for Hotkeys {
    fn drop(&mut self) {
        self.unregister();
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn legacy_preferences_keep_mouse_defaults() {
        let p: Preferences = toml::from_str("theme = \"dark\"").unwrap();
        assert!(p.wheel_tray);
        assert!(!p.wheel_mixer);
        assert_eq!(p.theme, ThemeMode::Dark);
    }
    #[test]
    fn defaults_and_validation() {
        let p = Preferences::default();
        assert_eq!(p.mixer.display(), "Alt + M");
        assert_eq!(p.monitor.display(), "Win + /");
        p.validate().unwrap();
        let mut p = p;
        p.mixer = p.monitor;
        assert!(p.validate().is_err());
    }
    #[test]
    fn preferences_roundtrip() {
        let mut p = Preferences::default();
        p.theme = ThemeMode::Light;
        p.wheel_tray = false;
        p.wheel_mixer = true;
        p.latency = crate::latency::Mode::UltraLow;
        assert_eq!(
            toml::from_str::<Preferences>(&toml::to_string(&p).unwrap()).unwrap(),
            p
        );
    }
}
