//! Monitor controls and a separate preferences window; native GDI only.
use crate::{
    audio, dsp,
    mixer_theme::Theme,
    panel_ui::*,
    preferences::{Preferences, Shortcut, ThemeMode},
};
use anyhow::Result;
use std::{
    cell::{Cell, RefCell},
    ptr::{null, null_mut},
    sync::atomic::Ordering,
};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM},
    Graphics::Gdi::*,
    UI::{
        Input::KeyboardAndMouse::{
            ReleaseCapture, SetCapture, SetFocus, VK_DOWN, VK_ESCAPE, VK_LEFT, VK_RETURN, VK_RIGHT,
            VK_SPACE, VK_TAB, VK_UP,
        },
        WindowsAndMessaging::*,
    },
};
const CLASS: &str = "SoundFlow.Popup";
const SETTINGS_CLASS: &str = "SoundFlow.Settings";
const W: i32 = 430;
const H: i32 = 450;
const SH: i32 = 550;
pub const SHOW_MESSAGE: u32 = WM_APP + 20;
pub const OUTPUT_MESSAGE: u32 = WM_APP + 21;
pub const MONITOR_MENU_MESSAGE: u32 = WM_APP + 22;
pub const SETTINGS_MESSAGE: u32 = WM_APP + 23;
pub const QUIT_MESSAGE: u32 = WM_APP + 25;

pub enum Action {
    Toggle,
    Refresh,
    Input(usize),
    Output(usize),
    Volume(u32),
    Delay(u32),
    Show,
    SystemOutput,
    MonitorMenu,
    Settings,
    ApplyPreferences(Preferences),
    TrayWheel(i32),
}
#[derive(Clone)]
struct OutputOption {
    choice: crate::config::OutputChoice,
    label: String,
}
fn output_options(choice: &crate::config::OutputChoice) -> (Vec<OutputOption>, usize) {
    use crate::config::OutputChoice::*;
    use crate::system_output;
    let endpoints = system_output::list().unwrap_or_default();
    let mut result = vec![
        OutputOption {
            choice: FollowSoundFlow,
            label: "Follow SoundFlow Output".into(),
        },
        OutputOption {
            choice: WindowsDefault,
            label: "Windows default".into(),
        },
    ];
    for ep in &endpoints {
        let duplicate = endpoints
            .iter()
            .filter(|other| other.name == ep.name)
            .count()
            > 1;
        // Suffix duplicates with a stable piece of the ID, not an unstable index.
        let suffix = ep
            .id
            .chars()
            .rev()
            .take(9)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect::<String>();
        let label = if duplicate {
            format!("{} [{}]", ep.name, suffix.trim_end_matches('}'))
        } else {
            ep.name.clone()
        };
        result.push(OutputOption {
            choice: Fixed {
                id: ep.id.clone(),
                name: ep.name.clone(),
            },
            label,
        });
    }
    let index = result
        .iter()
        .position(|o| match (&o.choice, choice) {
            (Fixed { id: a, .. }, Fixed { id: b, .. }) => a == b,
            _ => &o.choice == choice,
        })
        .or_else(|| {
            if let LegacyName(name) = choice {
                let matches: Vec<_> = result
                    .iter()
                    .enumerate()
                    .filter(|(_, o)| matches!(&o.choice,Fixed{name:n,..} if n==name))
                    .collect();
                if matches.len() == 1 {
                    return Some(matches[0].0);
                }
            }
            None
        })
        .unwrap_or_else(|| {
            let label = match choice {
                Fixed { name, .. } | LegacyName(name) => {
                    format!("{name} (unavailable / ambiguous)")
                }
                _ => "Unavailable".into(),
            };
            result.push(OutputOption {
                choice: choice.clone(),
                label,
            });
            result.len() - 1
        });
    (result, index)
}
#[derive(Default)]
struct Monitor {
    inputs: Vec<InputOption>,
    outputs: Vec<OutputOption>,
    input: usize,
    output: usize,
    volume: u32,
    delay: u32,
    enabled: bool,
    connected: bool,
    peak: f32,
    engine_delay_ms: Option<u64>,
    drag: Option<bool>,
    focus: usize,
}
#[derive(Default)]
struct Settings {
    draft: Preferences,
    capture: Option<bool>,
    status: String,
    focus: usize,
    error: bool,
}
thread_local! {
    static ACTIONS:RefCell<Vec<Action>>=const{RefCell::new(Vec::new())};
    static MON:RefCell<Monitor>=RefCell::new(Monitor::default());
    static SET:RefCell<Settings>=RefCell::new(Settings::default());
    static SETTINGS_HWND:Cell<HWND>=const{Cell::new(null_mut())};
}
fn push(action: Action) {
    ACTIONS.with(|a| a.borrow_mut().push(action));
}
pub fn actions() -> Vec<Action> {
    ACTIONS.with(|a| std::mem::take(&mut *a.borrow_mut()))
}
struct InputOption {
    mic: Option<crate::mic_levels::Mic>,
    label: String,
}
fn input_options(
    inputs: &[crate::system_output::Endpoint],
    fixed: Option<&crate::mic_levels::Mic>,
) -> (Vec<InputOption>, usize) {
    use crate::mic_levels::Mic;
    let mut options = vec![InputOption {
        mic: None,
        label: "Windows default".into(),
    }];
    for ep in inputs {
        let mut label = ep.name.clone();
        if inputs
            .iter()
            .any(|other| other.id != ep.id && other.name == ep.name)
        {
            let id = ep.id.trim_end_matches('}');
            let suffix = id.get(id.len().saturating_sub(6)..).unwrap_or(id);
            label = format!("[{suffix}] {label}");
        }
        options.push(InputOption {
            mic: Some(Mic::from(ep)),
            label,
        });
    }
    let Some(mic) = fixed else {
        return (options, 0);
    };
    if let Some(resolved) = mic.resolve(inputs)
        && let Some(index) = options
            .iter()
            .position(|o| o.mic.as_ref() == Some(&resolved))
    {
        return (options, index);
    }
    let index = options.len();
    options.push(InputOption {
        mic: Some(mic.clone()),
        label: format!("{} (unavailable)", mic.name),
    });
    (options, index)
}
unsafe fn paint_monitor(hwnd: HWND) {
    unsafe {
        paint(hwnd, |h, rect| {
            let t = Theme::current();
            MON.with(|m| {
                let m = m.borrow();
                fill(h, rect, t.bg);
                header(h, W, "Monitor", "Listen to your microphone in real time", t);
                field(
                    h,
                    65,
                    "Microphone",
                    m.inputs
                        .get(m.input)
                        .map(|o| o.label.as_str())
                        .unwrap_or("Windows default"),
                    W,
                    t,
                );
                field(
                    h,
                    139,
                    "Playback device",
                    m.outputs
                        .get(m.output)
                        .map(|o| o.label.as_str())
                        .unwrap_or("Follow SoundFlow Output"),
                    W,
                    t,
                );
                slider(h, 216, "Monitor volume", m.volume, 200, "%", W, t);
                slider(h, 276, "Monitor delay", m.delay, 200, " ms", W, t);
                let db = (20.0 * m.peak.max(0.001).log10()).clamp(-60.0, 0.0);
                text(
                    h,
                    "Input signal",
                    r(20, 337, 260, 358),
                    t.muted,
                    13,
                    500,
                    DT_LEFT,
                );
                text(
                    h,
                    &format!("{db:.0} dBFS"),
                    r(270, 337, W - 20, 358),
                    t.muted,
                    13,
                    400,
                    DT_RIGHT,
                );
                round(h, r(20, 361, W - 20, 367), t.track, 5);
                let end = 20 + (((db + 60.0) / 60.0) * (W - 40) as f32) as i32;
                if end > 20 {
                    round(h, r(20, 361, end, 367), t.accent, 5);
                }
                let status = if !m.enabled {
                    "Off - microphone released".to_owned()
                } else if m.connected {
                    match m.engine_delay_ms {
                        Some(ms) => format!("Live monitoring | Engine ~{ms} ms"),
                        None => "Live monitoring".into(),
                    }
                } else {
                    "Connecting to selected devices...".into()
                };
                let dot = if m.enabled && m.connected {
                    0x62bd57
                } else {
                    t.muted
                };
                round(h, r(21, 378, 29, 386), dot, 8);
                text(
                    h,
                    &status,
                    r(37, 373, W - 20, 392),
                    t.muted,
                    12,
                    400,
                    DT_LEFT,
                );
                button(
                    h,
                    r(20, 396, W - 68, 438),
                    if m.enabled {
                        "Stop monitoring"
                    } else {
                        "Start monitoring"
                    },
                    if m.enabled { t.surface } else { t.accent },
                    if m.enabled { t.fg } else { t.on_accent },
                );
                round(h, r(W - 58, 396, W - 20, 438), t.surface, 8);
                icon(h, 0xe72c, r(W - 58, 396, W - 20, 438), t.fg, 16);
                if m.focus > 0 {
                    let y = match m.focus {
                        1 => 90,
                        2 => 164,
                        3 => 246,
                        4 => 306,
                        5 => 396,
                        _ => 396,
                    };
                    round(h, r(8, y, 11, y + 24), t.accent, 3);
                }
            });
        })
    }
}
fn pick(hwnd: HWND, input: bool) {
    let (labels, index) = MON.with(|m| {
        let m = m.borrow();
        if input {
            (
                m.inputs.iter().map(|o| o.label.clone()).collect::<Vec<_>>(),
                m.input,
            )
        } else {
            (
                m.outputs
                    .iter()
                    .map(|o| o.label.clone())
                    .collect::<Vec<_>>(),
                m.output,
            )
        }
    });
    let mut p = POINT {
        x: 20,
        y: if input { 130 } else { 204 },
    };
    unsafe {
        ClientToScreen(hwnd, &mut p);
    }
    if let Ok(Some(i)) = crate::output_menu::choose_option(hwnd, &labels, index, p) {
        if input {
            push(Action::Input(i))
        } else {
            push(Action::Output(i))
        }
    }
}
fn slider_action(input: bool, x: i32) {
    let v = slider_value(x, W, 200);
    if input {
        push(Action::Volume(v))
    } else {
        push(Action::Delay(v))
    }
}
fn edit_number(hwnd: HWND, volume: bool) {
    let value = MON.with(|m| {
        let mut m = m.borrow_mut();
        m.focus = if volume { 3 } else { 4 };
        if volume { m.volume } else { m.delay }
    });
    let y = if volume { 216 } else { 276 };
    crate::number_edit::open(
        hwnd,
        r(W - 105, y, W - 20, y + 24),
        value,
        200,
        Theme::current(),
        move |v| {
            push(if volume {
                Action::Volume(v)
            } else {
                Action::Delay(v)
            });
        },
    );
}
fn hide_monitor(hwnd: HWND) {
    crate::number_edit::finish(hwnd, false, false);
    remember(hwnd, Panel::Monitor);
    unsafe {
        KillTimer(hwnd, 1);
        ShowWindow(hwnd, SW_HIDE);
    }
    MON.with(|m| m.borrow_mut().drag = None);
}
unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            crate::number_edit::BLUR_MESSAGE => {
                crate::number_edit::blur(hwnd, w as HWND);
                0
            }
            WM_CTLCOLOREDIT => crate::number_edit::color(w as HDC, l as HWND)
                .unwrap_or_else(|| DefWindowProcW(hwnd, msg, w, l)),
            WM_MEASUREITEM if crate::output_menu::measure(l) => 1,
            WM_DRAWITEM if crate::output_menu::draw(l) => 1,
            MONITOR_MENU_MESSAGE => {
                push(Action::MonitorMenu);
                0
            }
            OUTPUT_MESSAGE => {
                push(Action::SystemOutput);
                0
            }
            crate::mouse_wheel::TRAY_WHEEL_MESSAGE => {
                push(Action::TrayWheel(w as isize as i32));
                0
            }
            QUIT_MESSAGE => {
                PostQuitMessage(0);
                0
            }
            SETTINGS_MESSAGE => {
                push(Action::Settings);
                0
            }
            SHOW_MESSAGE => {
                push(Action::Show);
                0
            }
            WM_ERASEBKGND => 1,
            WM_PAINT => {
                paint_monitor(hwnd);
                0
            }
            WM_NCHITTEST => hit_test(hwnd, l),
            WM_EXITSIZEMOVE => {
                remember(hwnd, Panel::Monitor);
                0
            }
            WM_CLOSE => {
                hide_monitor(hwnd);
                0
            }
            WM_TIMER => 0,
            WM_LBUTTONDOWN => {
                let (x, y) = coords(l);
                crate::number_edit::finish(hwnd, false, false);
                if contains(r(W - 105, 216, W - 20, 240), x, y) {
                    edit_number(hwnd, true);
                } else if contains(r(W - 105, 276, W - 20, 300), x, y) {
                    edit_number(hwnd, false);
                } else if contains(r(W - 48, 0, W, 44), x, y) {
                    hide_monitor(hwnd);
                } else if contains(r(20, 90, W - 20, 130), x, y) {
                    pick(hwnd, true);
                } else if contains(r(20, 164, W - 20, 204), x, y) {
                    pick(hwnd, false);
                } else if x >= 14
                    && x <= W - 14
                    && ((246..269).contains(&y) || (306..329).contains(&y))
                {
                    let volume = y < 276;
                    MON.with(|m| m.borrow_mut().drag = Some(volume));
                    SetCapture(hwnd);
                    slider_action(volume, x);
                } else if contains(r(20, 396, W - 68, 438), x, y) {
                    push(Action::Toggle);
                } else if contains(r(W - 58, 396, W - 20, 438), x, y) {
                    push(Action::Refresh);
                }
                0
            }
            WM_MOUSEMOVE => {
                let (x, _) = coords(l);
                if let Some(v) = MON.with(|m| m.borrow().drag) {
                    slider_action(v, x);
                }
                0
            }
            WM_LBUTTONUP => {
                let (x, _) = coords(l);
                if let Some(v) = MON.with(|m| m.borrow_mut().drag.take()) {
                    slider_action(v, x);
                    ReleaseCapture();
                }
                0
            }
            WM_CAPTURECHANGED => {
                MON.with(|m| m.borrow_mut().drag = None);
                0
            }
            WM_KEYDOWN => {
                if w as u16 == VK_ESCAPE {
                    hide_monitor(hwnd);
                    return 0;
                }
                if w as u16 == VK_TAB {
                    MON.with(|m| {
                        let mut m = m.borrow_mut();
                        m.focus = m.focus % 6 + 1;
                    });
                    InvalidateRect(hwnd, null(), 0);
                    return 0;
                }
                let (f, vol, delay) = MON.with(|m| {
                    let m = m.borrow();
                    (m.focus, m.volume, m.delay)
                });
                if w as u16 == VK_RETURN || w as u16 == VK_SPACE {
                    match f {
                        1 => pick(hwnd, true),
                        2 => pick(hwnd, false),
                        3 => edit_number(hwnd, true),
                        4 => edit_number(hwnd, false),
                        5 => push(Action::Toggle),
                        6 => push(Action::Refresh),
                        _ => {}
                    }
                } else if [VK_LEFT, VK_RIGHT, VK_UP, VK_DOWN].contains(&(w as u16)) {
                    let inc = matches!(w as u16, VK_RIGHT | VK_UP);
                    let value = if f == 3 { vol } else { delay };
                    let v = if inc {
                        (value + 1).min(200)
                    } else {
                        value.saturating_sub(1)
                    };
                    if f == 3 {
                        push(Action::Volume(v));
                    } else if f == 4 {
                        push(Action::Delay(v));
                    }
                }
                0
            }
            _ => DefWindowProcW(hwnd, msg, w, l),
        }
    }
}
unsafe fn paint_settings(hwnd: HWND) {
    unsafe {
        paint(hwnd, |h, rect| {
            let t = Theme::current();
            SET.with(|s| {
                let s = s.borrow();
                fill(h, rect, t.bg);
                header(h, W, "Settings", "Customize shortcuts and appearance", t);
                text(
                    h,
                    "KEYBOARD SHORTCUTS",
                    r(20, 64, W - 20, 85),
                    t.muted,
                    12,
                    600,
                    DT_LEFT,
                );
                for (i, (label, shortcut)) in [
                    ("Toggle microphone monitor", s.draft.monitor),
                    ("Open / close volume mixer", s.draft.mixer),
                ]
                .into_iter()
                .enumerate()
                {
                    let y = 91 + i as i32 * 55;
                    round(h, r(20, y, W - 20, y + 46), t.surface, 10);
                    text(h, label, r(32, y, W - 166, y + 46), t.fg, 14, 400, DT_LEFT);
                    let editing = s.capture == Some(i == 0);
                    let active = editing || s.focus == i + 1;
                    let chip = if active { t.selected } else { t.bg };
                    round(h, r(W - 159, y + 6, W - 28, y + 40), chip, 8);
                    let display = if editing {
                        "Press keys...".into()
                    } else {
                        shortcut.display()
                    };
                    text(
                        h,
                        &display,
                        r(W - 154, y + 6, W - 33, y + 40),
                        t.fg,
                        14,
                        600,
                        DT_CENTER,
                    );
                }
                text(
                    h,
                    "APPEARANCE",
                    r(20, 204, W - 20, 225),
                    t.muted,
                    12,
                    600,
                    DT_LEFT,
                );
                for (i, (title, mode)) in [
                    ("System", ThemeMode::System),
                    ("Dark", ThemeMode::Dark),
                    ("Light", ThemeMode::Light),
                ]
                .into_iter()
                .enumerate()
                {
                    let x = 20 + i as i32 * 132;
                    let selected = s.draft.theme == mode;
                    let boxr = r(x, 230, x + 126, 266);
                    round(
                        h,
                        boxr,
                        if selected {
                            t.selected
                        } else if s.focus == 3 {
                            t.hover
                        } else {
                            t.surface
                        },
                        8,
                    );
                    if selected {
                        round(h, r(x + 1, 263, x + 125, 266), t.accent, 3);
                    }
                    text(
                        h,
                        title,
                        boxr,
                        t.fg,
                        14,
                        if selected { 600 } else { 400 },
                        DT_CENTER,
                    );
                }
                text(
                    h,
                    "MOUSE",
                    r(20, 276, W - 20, 298),
                    t.muted,
                    12,
                    600,
                    DT_LEFT,
                );
                for (i, (title, on)) in [
                    ("Scroll over tray icon", s.draft.wheel_tray),
                    ("Scroll over mixer sliders", s.draft.wheel_mixer),
                ]
                .into_iter()
                .enumerate()
                {
                    let y = 302 + i as i32 * 43;
                    let bg = if s.focus == 4 + i {
                        t.selected
                    } else {
                        t.surface
                    };
                    round(h, r(20, y, W - 20, y + 38), bg, 8);
                    text(h, title, r(32, y, W - 120, y + 38), t.fg, 14, 400, DT_LEFT);
                    text(
                        h,
                        if on { "On" } else { "Off" },
                        r(W - 112, y, W - 78, y + 38),
                        t.muted,
                        12,
                        500,
                        DT_CENTER,
                    );
                    let track = r(W - 70, y + 9, W - 30, y + 29);
                    round(h, track, if on { t.accent } else { t.track }, 20);
                    let x = if on { track.right - 18 } else { track.left + 2 };
                    round(
                        h,
                        r(x, y + 11, x + 16, y + 27),
                        if on { t.on_accent } else { t.bg },
                        16,
                    );
                }
                text(
                    h,
                    "2% per notch. Shift + scroll to browse the mixer.",
                    r(20, 387, W - 20, 407),
                    t.muted,
                    12,
                    400,
                    DT_LEFT,
                );
                text(
                    h,
                    "MONITOR LATENCY",
                    r(20, 408, W - 20, 429),
                    t.muted,
                    12,
                    600,
                    DT_LEFT,
                );
                for (i, mode) in crate::latency::Mode::ALL.into_iter().enumerate() {
                    let x = 20 + i as i32 * 132;
                    let selected = s.draft.latency == mode;
                    let rect = r(x, 433, x + 126, 469);
                    round(
                        h,
                        rect,
                        if selected {
                            t.selected
                        } else if s.focus == 6 {
                            t.hover
                        } else {
                            t.surface
                        },
                        8,
                    );
                    if selected {
                        round(h, r(x + 1, 466, x + 125, 469), t.accent, 3);
                    }
                    text(
                        h,
                        mode.label(),
                        rect,
                        t.fg,
                        14,
                        if selected { 600 } else { 400 },
                        DT_CENTER,
                    );
                }
                text(
                    h,
                    "Adaptive buffer; hardware latency is additional.",
                    r(20, 473, W - 20, 493),
                    t.muted,
                    12,
                    400,
                    DT_LEFT,
                );
                let message = if s.capture.is_some() {
                    "Press a key combination. Esc cancels."
                } else if s.status.is_empty() {
                    "Shortcuts must include Ctrl, Alt, Shift or Win."
                } else {
                    &s.status
                };
                text(
                    h,
                    message,
                    r(20, 495, W - 20, 515),
                    if s.error { t.red } else { t.muted },
                    12,
                    400,
                    DT_LEFT,
                );
                button(
                    h,
                    r(20, 518, 153, 544),
                    "Reset defaults",
                    if s.focus == 7 { t.selected } else { t.surface },
                    t.fg,
                );
                button(
                    h,
                    r(W - 153, 518, W - 20, 544),
                    "Apply",
                    t.accent,
                    t.on_accent,
                );
            });
        })
    }
}
fn accept_shortcut(shortcut: Shortcut) -> bool {
    let changed = SET.with(|s| {
        let mut s = s.borrow_mut();
        if let Some(monitor) = s.capture.take() {
            if monitor {
                s.draft.monitor = shortcut;
            } else {
                s.draft.mixer = shortcut;
            }
            s.status.clear();
            s.error = false;
            true
        } else {
            false
        }
    });
    if changed {
        let h = SETTINGS_HWND.with(Cell::get);
        unsafe {
            InvalidateRect(h, null(), 0);
        }
    }
    changed
}
pub fn capture_hotkey(shortcut: Shortcut) -> bool {
    let h = SETTINGS_HWND.with(Cell::get);
    if h.is_null() || unsafe { IsWindowVisible(h) == 0 || GetForegroundWindow() != h } {
        return false;
    }
    accept_shortcut(shortcut)
}
fn hide_settings(hwnd: HWND) {
    remember(hwnd, Panel::Settings);
    SET.with(|s| s.borrow_mut().capture = None);
    unsafe {
        ShowWindow(hwnd, SW_HIDE);
    }
}
fn toggle_mouse(tray: bool) {
    SET.with(|s| {
        let mut s = s.borrow_mut();
        s.capture = None;
        s.focus = if tray { 4 } else { 5 };
        if tray {
            s.draft.wheel_tray = !s.draft.wheel_tray;
        } else {
            s.draft.wheel_mixer = !s.draft.wheel_mixer;
        }
        s.status.clear();
        s.error = false;
    });
}
fn apply_draft() {
    SET.with(|s| push(Action::ApplyPreferences(s.borrow().draft.clone())));
}
unsafe extern "system" fn settings_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_ERASEBKGND => 1,
            WM_PAINT => {
                paint_settings(hwnd);
                0
            }
            WM_NCHITTEST => hit_test(hwnd, l),
            WM_EXITSIZEMOVE => {
                remember(hwnd, Panel::Settings);
                0
            }
            WM_CLOSE => {
                hide_settings(hwnd);
                0
            }
            WM_LBUTTONDOWN => {
                let (x, y) = coords(l);
                if contains(r(W - 48, 0, W, 44), x, y) {
                    hide_settings(hwnd);
                    return 0;
                }
                if contains(r(20, 91, W - 20, 137), x, y) || contains(r(20, 146, W - 20, 192), x, y)
                {
                    SET.with(|s| {
                        let mut s = s.borrow_mut();
                        s.capture = Some(y < 140);
                        s.focus = if y < 140 { 1 } else { 2 };
                        s.status.clear();
                        s.error = false;
                    });
                    SetFocus(hwnd);
                } else if (230..266).contains(&y) && (20..W - 20).contains(&x) {
                    SET.with(|s| {
                        let mut s = s.borrow_mut();
                        s.capture = None;
                        s.focus = 3;
                        s.draft.theme = match (x - 20) / 132 {
                            0 => ThemeMode::System,
                            1 => ThemeMode::Dark,
                            _ => ThemeMode::Light,
                        };
                        s.status.clear();
                        s.error = false;
                    });
                } else if contains(r(20, 302, W - 20, 340), x, y)
                    || contains(r(20, 345, W - 20, 383), x, y)
                {
                    toggle_mouse(y < 343);
                } else if (433..469).contains(&y) && (20..W - 20).contains(&x) {
                    SET.with(|s| {
                        let mut s = s.borrow_mut();
                        s.capture = None;
                        s.focus = 6;
                        s.draft.latency =
                            crate::latency::Mode::ALL[((x - 20) / 132).clamp(0, 2) as usize];
                        s.status.clear();
                        s.error = false;
                    });
                } else if contains(r(20, 518, 153, 544), x, y) {
                    SET.with(|s| {
                        let mut s = s.borrow_mut();
                        s.focus = 7;
                        s.draft = Preferences::default();
                        s.capture = None;
                        s.status = "Defaults selected. Click Apply.".into();
                        s.error = false;
                    });
                } else if contains(r(W - 153, 518, W - 20, 544), x, y) {
                    SET.with(|s| s.borrow_mut().capture = None);
                    apply_draft();
                }
                InvalidateRect(hwnd, null(), 0);
                0
            }
            WM_KEYDOWN | WM_SYSKEYDOWN => {
                let capturing = SET.with(|s| s.borrow().capture.is_some());
                if w as u16 == VK_ESCAPE {
                    if capturing {
                        SET.with(|s| s.borrow_mut().capture = None);
                        InvalidateRect(hwnd, null(), 0);
                    } else {
                        hide_settings(hwnd);
                    }
                    return 0;
                }
                if capturing {
                    if let Some(shortcut) = Shortcut::from_key(w as u32) {
                        accept_shortcut(shortcut);
                    }
                    return 0;
                }
                if w as u16 == VK_TAB {
                    SET.with(|s| {
                        let mut s = s.borrow_mut();
                        s.focus = s.focus % 8 + 1;
                    });
                    InvalidateRect(hwnd, null(), 0);
                } else if [VK_RETURN, VK_SPACE, VK_LEFT, VK_RIGHT].contains(&(w as u16)) {
                    let f = SET.with(|s| s.borrow().focus);
                    let activate = [VK_RETURN, VK_SPACE].contains(&(w as u16));
                    match f {
                        1 | 2 if activate => SET.with(|s| s.borrow_mut().capture = Some(f == 1)),
                        3 => SET.with(|s| {
                            let mut s = s.borrow_mut();
                            s.draft.theme = match (s.draft.theme, w as u16 == VK_LEFT) {
                                (ThemeMode::System, true) => ThemeMode::Light,
                                (ThemeMode::Dark, true) => ThemeMode::System,
                                (ThemeMode::Light, true) => ThemeMode::Dark,
                                (ThemeMode::System, false) => ThemeMode::Dark,
                                (ThemeMode::Dark, false) => ThemeMode::Light,
                                (ThemeMode::Light, false) => ThemeMode::System,
                            };
                        }),
                        4 | 5 if activate => toggle_mouse(f == 4),
                        6 => SET.with(|s| {
                            let mut s = s.borrow_mut();
                            let modes = crate::latency::Mode::ALL;
                            let i = modes
                                .iter()
                                .position(|m| *m == s.draft.latency)
                                .unwrap_or(1);
                            s.draft.latency =
                                modes[(i + if w as u16 == VK_LEFT { 2 } else { 1 }) % 3];
                        }),
                        7 if activate => SET.with(|s| {
                            let mut s = s.borrow_mut();
                            s.draft = Preferences::default();
                            s.status = "Defaults selected. Click Apply.".into();
                            s.error = false;
                        }),
                        0 | 8 if activate => apply_draft(),
                        _ => {}
                    }
                    InvalidateRect(hwnd, null(), 0);
                }
                0
            }
            WM_SYSCHAR => 0,
            _ => DefWindowProcW(hwnd, msg, w, l),
        }
    }
}

pub struct Popup {
    hwnd: HWND,
}
impl Popup {
    pub fn hwnd(&self) -> HWND {
        self.hwnd
    }
    pub fn new() -> Result<Self> {
        Ok(Self {
            hwnd: window(CLASS, "SoundFlow", W, H, Some(window_proc))?,
        })
    }
    pub fn refresh_devices(&mut self, selection: &audio::Selection) {
        let inputs = crate::system_output::list_inputs().unwrap_or_default();
        MON.with(|m| {
            let mut m = m.borrow_mut();
            (m.inputs, m.input) = input_options(&inputs, selection.input.as_ref());
            (m.outputs, m.output) = output_options(&selection.output);
        });
        unsafe {
            InvalidateRect(self.hwnd, null(), 0);
        }
    }
    pub fn selected_input(&self, index: usize) -> Option<Option<crate::mic_levels::Mic>> {
        let result = MON.with(|m| {
            let mut m = m.borrow_mut();
            let v = m.inputs.get(index).map(|o| o.mic.clone());
            if v.is_some() {
                m.input = index;
            }
            v
        });
        if result.is_some() {
            unsafe {
                InvalidateRect(self.hwnd, null(), 0);
            }
        }
        result
    }
    pub fn selected_output(&self, index: usize) -> Option<crate::config::OutputChoice> {
        let result = MON.with(|m| {
            let mut m = m.borrow_mut();
            let v = m.outputs.get(index).map(|o| o.choice.clone());
            if v.is_some() {
                m.output = index;
            }
            v
        });
        if result.is_some() {
            unsafe {
                InvalidateRect(self.hwnd, null(), 0);
            }
        }
        result
    }
    pub fn show(&mut self, selection: &audio::Selection) {
        crate::mixer_ui::close();
        self.refresh_devices(selection);
        show(self.hwnd, W, H, Panel::Monitor);
        unsafe {
            SetTimer(self.hwnd, 1, 50, None);
            SetFocus(self.hwnd);
        }
    }
    pub fn show_settings(&self, prefs: &Preferences, status: &str) {
        crate::mixer_ui::close();
        let result = (|| -> Result<()> {
            let mut hwnd = SETTINGS_HWND.with(Cell::get);
            if hwnd.is_null() {
                hwnd = window(
                    SETTINGS_CLASS,
                    "SoundFlow - Settings",
                    W,
                    SH,
                    Some(settings_proc),
                )?;
                SETTINGS_HWND.with(|v| v.set(hwnd));
            }
            // Bringing an already open Settings window forward must not
            // discard edits the user has not applied yet.
            if unsafe { IsWindowVisible(hwnd) == 0 } {
                SET.with(|s| {
                    *s.borrow_mut() = Settings {
                        draft: prefs.clone(),
                        status: status.to_owned(),
                        error: !status.is_empty(),
                        ..Settings::default()
                    }
                });
            }
            show(hwnd, W, SH, Panel::Settings);
            unsafe {
                SetFocus(hwnd);
            }
            Ok(())
        })();
        if let Err(e) = result {
            crate::log(&format!("Settings UI: {e}"));
        }
    }
    pub fn preference_result(&self, result: Result<()>, prefs: &Preferences, status: &str) {
        SET.with(|s| {
            let mut s = s.borrow_mut();
            match result {
                Ok(()) => {
                    s.draft = prefs.clone();
                    s.status = if status.is_empty() {
                        "Settings saved.".into()
                    } else {
                        format!("Saved. {status}")
                    };
                    s.error = !status.is_empty();
                }
                Err(e) => {
                    s.status = format!("{e}");
                    s.error = true;
                }
            }
        });
        let h = SETTINGS_HWND.with(Cell::get);
        unsafe {
            if !h.is_null() {
                InvalidateRect(h, null(), 0);
            }
            InvalidateRect(self.hwnd, null(), 0);
        }
    }
    pub fn system_output_menu(
        &self,
        rect: Option<tray_icon::Rect>,
        config: &mut crate::config::Config,
        link: &mut crate::mirror::Link,
    ) {
        crate::mixer_ui::close();
        if let Err(e) = crate::output_menu::show(self.hwnd, rect, config, link) {
            crate::log(&format!("System output picker: {e}"));
            unsafe {
                MessageBoxW(
                    self.hwnd,
                    wide(&e.to_string()).as_ptr(),
                    wide("Windows playback").as_ptr(),
                    MB_OK | MB_ICONWARNING,
                );
            }
        }
    }
    pub fn monitor_menu(&self, rect: Option<tray_icon::Rect>) {
        if let Err(e) = crate::mixer_ui::toggle(rect) {
            crate::log(&format!("Volume mixer: {e}"));
            unsafe {
                MessageBoxW(
                    self.hwnd,
                    wide(&e.to_string()).as_ptr(),
                    wide("Volume mixer").as_ptr(),
                    MB_OK | MB_ICONWARNING,
                );
            }
        }
    }
    pub fn update_delay(&self, delay: u32) {
        let changed = MON.with(|m| {
            let mut m = m.borrow_mut();
            let changed = m.delay != delay;
            m.delay = delay;
            changed
        });
        if changed && unsafe { IsWindowVisible(self.hwnd) != 0 } {
            unsafe {
                InvalidateRect(self.hwnd, null(), 0);
            }
        }
    }
    pub fn update(&mut self, state: &dsp::MonitorState, counters: Option<&audio::Counters>) {
        if unsafe { IsWindowVisible(self.hwnd) == 0 } {
            return;
        }
        let changed = MON.with(|m| {
            let mut m = m.borrow_mut();
            let previous = (m.enabled, m.connected, m.volume, m.peak, m.engine_delay_ms);
            m.enabled = state.enabled;
            m.connected = counters.is_some();
            m.engine_delay_ms = if state.enabled {
                counters
                    .map(|c| c.engine_delay_us.load(Ordering::Relaxed))
                    .filter(|v| *v > 0)
                    .map(|us| (us + 500) / 1000)
            } else {
                None
            };
            m.volume = state.volume_percent.min(200);
            let peak = if state.enabled {
                counters
                    .map(|c| f32::from_bits(c.peak.swap(0, Ordering::Relaxed)))
                    .unwrap_or(0.0)
            } else {
                0.0
            };
            m.peak = if state.enabled {
                peak.max(m.peak * 0.78).clamp(0.0, 1.0)
            } else {
                0.0
            };
            previous != (m.enabled, m.connected, m.volume, m.peak, m.engine_delay_ms)
        });
        if changed {
            unsafe {
                InvalidateRect(self.hwnd, null(), 0);
            }
        }
    }
}
impl Drop for Popup {
    fn drop(&mut self) {
        unsafe {
            crate::number_edit::finish(self.hwnd, false, false);
            remember(self.hwnd, Panel::Monitor);
            KillTimer(self.hwnd, 1);
            DestroyWindow(self.hwnd);
            let h = SETTINGS_HWND.with(Cell::get);
            if !h.is_null() {
                remember(h, Panel::Settings);
                DestroyWindow(h);
            }
        }
    }
}
pub fn show_existing(output_menu: bool, monitor_menu: bool, settings: bool) {
    unsafe {
        let hwnd = FindWindowW(wide(CLASS).as_ptr(), null());
        if !hwnd.is_null() {
            PostMessageW(
                hwnd,
                if settings {
                    SETTINGS_MESSAGE
                } else if monitor_menu {
                    MONITOR_MENU_MESSAGE
                } else if output_menu {
                    OUTPUT_MESSAGE
                } else {
                    SHOW_MESSAGE
                },
                0,
                0,
            );
        }
    }
}

pub fn request_quit() {
    unsafe {
        let hwnd = FindWindowW(wide(CLASS).as_ptr(), null());
        if !hwnd.is_null() {
            PostMessageW(hwnd, QUIT_MESSAGE, 0, 0);
        }
    }
}
