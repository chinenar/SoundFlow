//! Shared Windows-aware palette for every native surface.
use crate::preferences::ThemeMode;
use std::sync::atomic::{AtomicU8, Ordering};
use windows::UI::ViewManagement::{UIColorType, UISettings};
use winreg::{RegKey, enums::HKEY_CURRENT_USER};
static MODE: AtomicU8 = AtomicU8::new(0);
pub fn set_mode(mode: ThemeMode) {
    MODE.store(
        match mode {
            ThemeMode::System => 0,
            ThemeMode::Dark => 1,
            ThemeMode::Light => 2,
        },
        Ordering::Relaxed,
    );
}
#[derive(Clone, Copy, Debug)]
pub struct Theme {
    pub accent: u32,
    pub header: u32,
    pub selected: u32,
    pub divider: u32,
    pub mixed: u32,
    pub bg: u32,
    pub surface: u32,
    pub hover: u32,
    pub fg: u32,
    pub muted: u32,
    pub track: u32,
    pub peak: u32,
    pub red: u32,
    pub on_accent: u32,
}
pub fn blend(a: u32, b: u32, weight: u32) -> u32 {
    let w = weight.min(100);
    let mut result = 0;
    for shift in [0, 8, 16] {
        let c = (((a >> shift) & 255) * (100 - w) + ((b >> shift) & 255) * w + 50) / 100;
        result |= c << shift;
    }
    result
}
fn readable_on(color: u32) -> u32 {
    let r = (color & 255) as f32;
    let g = ((color >> 8) & 255) as f32;
    let b = ((color >> 16) & 255) as f32;
    if 0.299 * r + 0.587 * g + 0.114 * b > 155.0 {
        0x181818
    } else {
        0xffffff
    }
}
impl Theme {
    #[cfg(test)]
    pub fn from_accent(accent: u32) -> Self {
        Self::palette(accent, false)
    }
    pub fn palette(accent: u32, light: bool) -> Self {
        let accent = accent & 0xffffff;
        let (bg, surface, hover, fg, muted, track, peak, red) = if light {
            (
                0xf7f7f7, 0xffffff, 0xe7e7e7, 0x202020, 0x666666, 0xb6b6b6, 0x303030, 0x2727bf,
            )
        } else {
            (
                0x222222, 0x303030, 0x414141, 0xf4f4f4, 0xaaaaaa, 0x555555, 0xf4f4f4, 0x7272ff,
            )
        };
        Self {
            accent,
            bg,
            surface,
            hover,
            fg,
            muted,
            track,
            peak,
            red,
            on_accent: readable_on(accent),
            header: blend(bg, accent, if light { 13 } else { 27 }),
            selected: blend(surface, accent, 16),
            divider: blend(track, accent, 20),
            mixed: blend(accent, if light { 0x888888 } else { 0xdddddd }, 50),
        }
    }
    pub fn current() -> Self {
        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        let color = UISettings::new()
            .and_then(|s| s.GetColorValue(UIColorType::Accent))
            .ok()
            .map(|c| c.R as u32 | ((c.G as u32) << 8) | ((c.B as u32) << 16));
        let accent = color
            .or_else(|| {
                hkcu.open_subkey(r"Software\Microsoft\Windows\CurrentVersion\Explorer\Accent")
                    .ok()
                    .and_then(|k| k.get_value::<u32, _>("AccentColorMenu").ok())
            })
            .or_else(|| {
                hkcu.open_subkey(r"Software\Microsoft\Windows\DWM")
                    .ok()
                    .and_then(|k| k.get_value::<u32, _>("AccentColor").ok())
            })
            .unwrap_or(0xd77800);
        let light = match MODE.load(Ordering::Relaxed) {
            1 => false,
            2 => true,
            _ => {
                hkcu.open_subkey(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize")
                    .ok()
                    .and_then(|k| k.get_value::<u32, _>("AppsUseLightTheme").ok())
                    .unwrap_or(0)
                    != 0
            }
        };
        Self::palette(accent, light)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn blend_channels() {
        assert_eq!(blend(0, 0xffffff, 50), 0x808080);
        assert_eq!(blend(0x123456, 0xabcdef, 100), 0xabcdef);
        assert_eq!(Theme::from_accent(0xffb339c2).accent, 0xb339c2);
    }
    #[test]
    fn light_dark_share_accent() {
        let a = Theme::palette(0xb339c2, true);
        let b = Theme::palette(0xb339c2, false);
        assert_eq!(a.accent, b.accent);
        assert_ne!(a.bg, b.bg);
        assert_ne!(a.fg, b.fg);
    }
}
