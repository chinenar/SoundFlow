//! Compact native mixer: default endpoint + selector, optional other-device pane.
use crate::{
    app_route::{self, AppTarget},
    mixer_audio::{self, Device, Volume},
    mixer_icons,
    mixer_theme::Theme,
    output_menu, system_output,
};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet},
    ptr::{null, null_mut},
};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM},
    Graphics::Gdi::*,
    System::LibraryLoader::GetModuleHandleW,
    UI::{
        Input::KeyboardAndMouse::{
            ReleaseCapture, SetCapture, SetFocus, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent,
            VK_DOWN, VK_ESCAPE, VK_LEFT, VK_RETURN, VK_RIGHT, VK_SPACE, VK_TAB, VK_UP,
        },
        WindowsAndMessaging::*,
    },
};
const CLASS: &str = "SoundFlow.Mixer";
const W: i32 = 390;
const GAP: i32 = 8;
const TITLE: i32 = 40;
const HEADER: i32 = 34;
const MASTER: i32 = 49;
const SESSION: i32 = 48;
const EMPTY: i32 = 30;
const TIMER: usize = 2;
const PEAK_TIMER: usize = 3;
const HANDLE: i32 = 28;
const DROP_ROW: i32 = 34;
const ICON_X: i32 = 18;
const ICON_SIZE: i32 = 24;
const ICON_HIT_END: i32 = 56;
const SLIDER_START: i32 = 62;
const SLIDER_END: i32 = 292;
const ROUTE_X: i32 = 352;
const SLIDER_SPAN: i32 = SLIDER_END - SLIDER_START;
const TIP_CLASS: &str = "SoundFlow.MixerTip";
const MOUSE_LEAVE: u32 = 0x02a3;

#[derive(Default, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct LayoutState {
    side_open: bool,
    expanded_endpoints: Vec<String>,
}
impl LayoutState {
    fn path() -> Result<std::path::PathBuf> {
        Ok(crate::config::Config::path()?.with_file_name("mixer-ui.toml"))
    }
    fn load() -> Self {
        let result = (|| -> Result<Self> {
            let text = match std::fs::read_to_string(Self::path()?) {
                Ok(text) => text,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
                Err(e) => return Err(e.into()),
            };
            Ok(toml::from_str(&text)?)
        })();
        result.unwrap_or_else(|e| {
            crate::log(&format!("Mixer layout load failed: {e}"));
            Self::default()
        })
    }
    fn save(&self) -> Result<()> {
        self.save_to(&Self::path()?)
    }
    fn save_to(&self, path: &std::path::Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let temp = path.with_extension("toml.tmp");
        std::fs::write(&temp, toml::to_string_pretty(self)?)?;
        std::fs::rename(&temp, path)?;
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pane {
    Main,
    Side,
}
#[derive(Clone)]
enum Kind {
    Header(String),
    Slider(Volume, bool),
    Empty,
}
#[derive(Clone)]
struct Row {
    y: i32,
    h: i32,
    kind: Kind,
}
fn add(rows: &mut Vec<Row>, h: i32, kind: Kind) {
    let y = rows.last().map(|r| r.y + r.h).unwrap_or(0);
    rows.push(Row { y, h, kind });
}
fn total(rows: &[Row]) -> i32 {
    rows.last().map(|r| r.y + r.h).unwrap_or(0)
}
struct Model {
    devices: Vec<Device>,
    side_expanded: HashSet<String>,
    selector: bool,
    dropdown_scroll: usize,
    dropdown_hover: Option<usize>,
    side_open: bool,
    side_left: bool,
    main_scroll: i32,
    side_scroll: i32,
    drag: Option<(Volume, i32)>,
    focused: Option<String>,
    max_height: i32,
    anchor_y: i32,
    main_left: i32,
    work_left: i32,
    work_right: i32,
    bottom_aligned: bool,
    status: String,
    icons: HashMap<String, HICON>,
    theme: Theme,
    peaks: HashMap<String, f32>,
    wheel_target: Option<String>,
    wheel: crate::mouse_wheel::Wheel,
    _com: system_output::Com,
}
impl Model {
    fn new() -> Result<Self> {
        let com = system_output::Com::new()?;
        let devices = mixer_audio::snapshot()?;
        let layout = LayoutState::load();
        let mut m = Self {
            devices,
            side_expanded: layout.expanded_endpoints.into_iter().collect(),
            selector: false,
            dropdown_scroll: 0,
            dropdown_hover: None,
            side_open: layout.side_open,
            side_left: true,
            main_scroll: 0,
            side_scroll: 0,
            drag: None,
            focused: None,
            max_height: 580,
            anchor_y: 0,
            main_left: 0,
            work_left: 0,
            work_right: 1920,
            bottom_aligned: true,
            status: String::new(),
            icons: HashMap::new(),
            theme: Theme::current(),
            peaks: HashMap::new(),
            wheel_target: None,
            wheel: crate::mouse_wheel::Wheel::default(),
            _com: com,
        };
        m.refresh_icons();
        Ok(m)
    }
    fn save_layout(&self) {
        let mut expanded_endpoints: Vec<_> = self.side_expanded.iter().cloned().collect();
        expanded_endpoints.sort();
        if let Err(e) = (LayoutState {
            side_open: self.side_open,
            expanded_endpoints,
        })
        .save()
        {
            crate::log(&format!("Mixer layout save failed: {e}"));
        }
    }
    fn choose_side_direction(&mut self) {
        self.side_left = self.main_left - self.work_left >= W + GAP + 6
            || self.work_right - (self.main_left + W) < W + GAP + 6;
    }
    fn toggle_selector(&mut self) {
        self.selector = !self.selector;
        self.dropdown_scroll = 0;
        self.dropdown_hover = None;
        self.focused = None;
    }
    fn dropdown_capacity(&self) -> usize {
        ((self.height(Pane::Main) - TITLE - 4) / DROP_ROW).max(1) as usize
    }
    fn dropdown_rect(&self) -> RECT {
        r(
            6,
            TITLE,
            W - 6,
            TITLE + 4 + DROP_ROW * (self.devices.len().min(self.dropdown_capacity()) as i32),
        )
    }
    fn dropdown_index(&self, px: i32, py: i32) -> Option<usize> {
        let rect = self.dropdown_rect();
        if !self.selector
            || px < rect.left
            || px >= rect.right
            || py < rect.top + 2
            || py >= rect.bottom - 2
        {
            return None;
        }
        let i = self.dropdown_scroll + ((py - rect.top - 2) / DROP_ROW) as usize;
        (i < self.devices.len()).then_some(i)
    }
    fn dropdown_wheel(&mut self, delta: i32) {
        let max = self.devices.len().saturating_sub(self.dropdown_capacity());
        self.dropdown_scroll =
            (self.dropdown_scroll as i32 - delta / 120).clamp(0, max as i32) as usize;
        self.dropdown_hover = None;
    }
    fn handle_rect(&self) -> RECT {
        let p = self.panel(Pane::Main);
        let x = if self.side_left {
            p.left
        } else {
            p.right - HANDLE
        };
        r(x, p.top, x + HANDLE, p.top + TITLE)
    }
    fn hit_handle(&self, x: i32, y: i32) -> bool {
        let r = self.handle_rect();
        x >= r.left && x < r.right && y >= r.top && y < r.bottom
    }
    fn sample_peaks(&mut self) -> bool {
        let mut next = HashMap::new();
        for d in &self.devices {
            if !d.default && !self.side_open {
                continue;
            }
            let sessions = d.default || self.side_expanded.contains(&d.id);
            for v in d
                .master
                .iter()
                .chain(d.sessions.iter().filter(|_| sessions))
            {
                let previous = self.peaks.get(&v.key).copied().unwrap_or(0.0);
                let value = decay_peak(previous, v.peak());
                next.insert(v.key.clone(), value);
            }
        }
        let changed = next.len() != self.peaks.len()
            || next.iter().any(|(key, v)| {
                peak_pixels(*v) != peak_pixels(self.peaks.get(key).copied().unwrap_or(0.0))
            });
        self.peaks = next;
        changed
    }
    fn toggle_endpoint(&mut self, id: String) {
        if !self.side_expanded.remove(&id) {
            self.side_expanded.insert(id);
        }
        self.clamp();
        self.save_layout();
    }
    fn hover(&self, x: i32, y: i32) -> Option<(String, POINT)> {
        if self.drag.is_some() {
            return None;
        }
        if self.hit_handle(x, y) {
            let h = self.handle_rect();
            return Some((
                if self.side_open {
                    "Hide other devices"
                } else {
                    "Show other devices"
                }
                .into(),
                POINT {
                    x: (h.left + h.right) / 2,
                    y: h.top,
                },
            ));
        }
        if self.navigation(x, y) {
            return Some(("Open playback device menu".into(), POINT { x, y: y - 20 }));
        }
        if let Some((v, rect)) = self.number_at(x, y) {
            return Some((
                format!("{}: click to type volume", v.name),
                POINT {
                    x: (rect.left + rect.right) / 2,
                    y: rect.top,
                },
            ));
        }
        if let Some(app) = self.route_at(x, y, true) {
            return Some((
                format!("Move {} to output device", app.name),
                POINT { x, y: y - 20 },
            ));
        }
        let (pane, px, py) = self.hit(x, y)?;
        if pane == Pane::Main && self.selector {
            return None;
        }
        if !(8..ICON_HIT_END).contains(&px) || py < TITLE || py >= TITLE + self.view(pane) {
            return None;
        }
        let yy = py - TITLE + self.scroll(pane);
        let row = self
            .rows(pane)
            .into_iter()
            .find(|r| yy >= r.y && yy < r.y + r.h)?;
        if let Kind::Slider(v, master) = row.kind {
            let panel = self.panel(pane);
            let row_top = TITLE + row.y - self.scroll(pane);
            let name = if master {
                v.name
            } else {
                v.name
                    .strip_suffix("-Win64-Shipping")
                    .unwrap_or(&v.name)
                    .to_owned()
            };
            let pt = POINT {
                x: panel.left + ICON_X + ICON_SIZE / 2,
                y: panel.top + (row_top + (row.h - ICON_SIZE) / 2).max(TITLE),
            };
            Some((name, pt))
        } else {
            None
        }
    }
    fn active(&self) -> Option<&Device> {
        self.devices.iter().find(|d| d.default)
    }
    fn refresh_icons(&mut self) {
        let mut sessions = HashMap::new();
        for v in self.devices.iter().flat_map(|d| d.sessions.iter()) {
            sessions.entry(mixer_icons::key(v)).or_insert(v);
        }
        self.icons.retain(|key, icon| {
            if sessions.contains_key(key) {
                true
            } else {
                unsafe {
                    if !icon.is_null() {
                        DestroyIcon(*icon);
                    }
                }
                false
            }
        });
        for (key, v) in sessions {
            self.icons
                .entry(key)
                .or_insert_with(|| mixer_icons::resolve(v));
        }
    }
    fn device_rows(rows: &mut Vec<Row>, dev: &Device, sessions: bool) {
        if let Some(v) = &dev.master {
            add(rows, MASTER, Kind::Slider(v.clone(), true));
        }
        if sessions {
            if dev.sessions.is_empty() {
                add(rows, EMPTY, Kind::Empty);
            }
            for v in &dev.sessions {
                add(rows, SESSION, Kind::Slider(v.clone(), false));
            }
        }
    }
    fn rows(&self, pane: Pane) -> Vec<Row> {
        let mut rows = Vec::new();
        match pane {
            Pane::Main => {
                if let Some(d) = self.active() {
                    Self::device_rows(&mut rows, d, true);
                } else {
                    add(&mut rows, EMPTY, Kind::Empty);
                }
            }
            Pane::Side => {
                for d in self.devices.iter().filter(|d| !d.default) {
                    add(&mut rows, HEADER, Kind::Header(d.id.clone()));
                    Self::device_rows(&mut rows, d, self.side_expanded.contains(&d.id));
                }
                if rows.is_empty() {
                    add(&mut rows, EMPTY, Kind::Empty);
                }
            }
        }
        rows
    }
    fn footer(&self, pane: Pane) -> i32 {
        if pane == Pane::Main && !self.status.is_empty() {
            24
        } else {
            0
        }
    }
    fn height(&self, pane: Pane) -> i32 {
        let min = if pane == Pane::Main {
            TITLE + DROP_ROW + 6
        } else {
            TITLE + EMPTY
        };
        (TITLE + total(&self.rows(pane)) + self.footer(pane)).clamp(min, self.max_height)
    }
    fn view(&self, pane: Pane) -> i32 {
        (self.height(pane) - TITLE - self.footer(pane)).max(1)
    }
    fn scroll(&self, pane: Pane) -> i32 {
        match pane {
            Pane::Main => self.main_scroll,
            Pane::Side => self.side_scroll,
        }
    }
    fn set_scroll(&mut self, pane: Pane, value: i32) {
        let max = (total(&self.rows(pane)) - self.view(pane)).max(0);
        let v = value.clamp(0, max);
        match pane {
            Pane::Main => self.main_scroll = v,
            Pane::Side => self.side_scroll = v,
        }
    }
    fn clamp(&mut self) {
        self.set_scroll(Pane::Main, self.main_scroll);
        self.set_scroll(Pane::Side, self.side_scroll);
    }
    fn width(&self) -> i32 {
        if self.side_open { 2 * W + GAP } else { W }
    }
    fn window_height(&self) -> i32 {
        if self.side_open {
            self.height(Pane::Main).max(self.height(Pane::Side))
        } else {
            self.height(Pane::Main)
        }
    }
    fn panel(&self, pane: Pane) -> RECT {
        let x = match pane {
            Pane::Main if self.side_left && self.side_open => W + GAP,
            Pane::Side if !self.side_left => W + GAP,
            _ => 0,
        };
        let h = self.height(pane);
        let y = if self.bottom_aligned {
            self.window_height() - h
        } else {
            0
        };
        r(x, y, x + W, y + h)
    }
    fn bounds(&self) -> RECT {
        let main_x = self.panel(Pane::Main).left;
        let x = (self.main_left - main_x).clamp(
            self.work_left + 6,
            (self.work_right - self.width() - 6).max(self.work_left + 6),
        );
        let h = self.window_height();
        let y = if self.bottom_aligned {
            self.anchor_y - h
        } else {
            self.anchor_y
        };
        r(x, y, x + self.width(), y + h)
    }
    fn hit(&self, x: i32, y: i32) -> Option<(Pane, i32, i32)> {
        for pane in [Pane::Main, Pane::Side] {
            if pane == Pane::Side && !self.side_open {
                continue;
            }
            let p = self.panel(pane);
            if x >= p.left && x < p.right && y >= p.top && y < p.bottom {
                return Some((pane, x - p.left, y - p.top));
            }
        }
        None
    }
    fn nav_right(&self) -> i32 {
        if self.side_left { W } else { W - HANDLE }
    }
    fn navigation(&self, x: i32, y: i32) -> bool {
        self.hit(x, y).is_some_and(|(pane, px, py)| {
            let right = self.nav_right();
            pane == Pane::Main && py < TITLE && px >= right - 104 && px < right - 39
        })
    }
    fn number_rect(&self, pane: Pane, row: &Row, master: bool) -> RECT {
        let p = self.panel(pane);
        let y = p.top + TITLE + row.y - self.scroll(pane) + row.h / 2;
        r(
            p.left + SLIDER_END + 8,
            y - 13,
            p.left + if master { W - 10 } else { ROUTE_X - 5 },
            y + 13,
        )
    }
    fn number_at(&self, x: i32, y: i32) -> Option<(Volume, RECT)> {
        let (pane, _, py) = self.hit(x, y)?;
        if (pane == Pane::Main && self.selector) || py < TITLE || py >= TITLE + self.view(pane) {
            return None;
        }
        let yy = py - TITLE + self.scroll(pane);
        let row = self
            .rows(pane)
            .into_iter()
            .find(|r| yy >= r.y && yy < r.y + r.h)?;
        if let Kind::Slider(v, master) = &row.kind {
            let rect = self.number_rect(pane, &row, *master);
            let p = self.panel(pane);
            // Do not place a child edit over clipped or partially visible rows.
            if rect.top >= p.top + TITLE
                && rect.bottom <= p.top + TITLE + self.view(pane)
                && x >= rect.left
                && x < rect.right
                && y >= rect.top
                && y < rect.bottom
            {
                return Some((v.clone(), rect));
            }
        }
        None
    }
    fn route_at(&self, x: i32, y: i32, button_only: bool) -> Option<AppTarget> {
        let (pane, px, py) = self.hit(x, y)?;
        if (pane == Pane::Main && self.selector) || py < TITLE || py >= TITLE + self.view(pane) {
            return None;
        }
        if button_only && !(ROUTE_X..W - 7).contains(&px) {
            return None;
        }
        let yy = py - TITLE + self.scroll(pane);
        match self
            .rows(pane)
            .into_iter()
            .find(|r| yy >= r.y && yy < r.y + r.h)?
            .kind
        {
            Kind::Slider(v, false) => AppTarget::from_volume(&v),
            _ => None,
        }
    }
    fn refresh(&mut self) {
        self.theme = Theme::current();
        if self.drag.is_some() {
            return;
        }
        let old = self.active().map(|d| d.id.clone());
        if let Ok(devices) = mixer_audio::snapshot() {
            self.devices = devices;
            // Remember endpoint folds even when disconnected or temporarily default.
            if old != self.active().map(|d| d.id.clone()) {
                self.main_scroll = 0;
                self.focused = None;
            }
            self.refresh_icons();
            self.dropdown_scroll = self
                .dropdown_scroll
                .min(self.devices.len().saturating_sub(self.dropdown_capacity()));
            self.clamp();
        }
    }
    fn choose(&mut self, id: &str) {
        // Selection always affects the actual default Windows playback endpoint.
        // Do not touch monitor configuration or the individual endpoint volumes.
        if !self.active().is_some_and(|d| d.id == id) {
            if let Err(e) = system_output::set_default(id) {
                self.status = format!("Switch failed: {e}");
                return;
            }
        }
        self.selector = false;
        self.dropdown_scroll = 0;
        self.dropdown_hover = None;
        self.main_scroll = 0;
        self.focused = None;
        self.status.clear();
        self.refresh();
    }
    fn patch(&mut self, v: &Volume) {
        for d in &mut self.devices {
            for t in d.master.iter_mut().chain(d.sessions.iter_mut()) {
                if t.key == v.key {
                    t.level = v.level;
                    t.max_level = v.max_level;
                    t.muted = v.muted;
                    t.mixed_mute = v.mixed_mute;
                    return;
                }
            }
        }
    }
    fn set_at(&mut self, mut v: Volume, origin: i32, x: i32) {
        let next = slider_value(x - origin);
        if next == v.level && next == v.max_level {
            return;
        }
        if let Err(e) = v.set(next).and_then(|_| v.refresh()) {
            self.status = format!("Volume unavailable: {e}");
        } else {
            self.status.clear();
            self.patch(&v);
            if self.drag.is_some() {
                self.drag = Some((v, origin));
            }
        }
    }
    fn wheel_scroll(&mut self, pane: Pane, px: i32, py: i32, delta: i32, force_scroll: bool) {
        if self.drag.is_some() {
            return;
        }
        if pane == Pane::Main && self.selector {
            self.wheel_target = None;
            self.wheel.reset();
            self.dropdown_wheel(delta);
            return;
        }
        if crate::mouse_wheel::mixer_enabled()
            && !force_scroll
            && px >= SLIDER_START - 6
            && px < ROUTE_X
            && py >= TITLE
            && py < TITLE + self.view(pane)
        {
            let yy = py - TITLE + self.scroll(pane);
            if let Some(Kind::Slider(mut v, _)) = self
                .rows(pane)
                .into_iter()
                .find(|r| yy >= r.y && yy < r.y + r.h)
                .map(|r| r.kind)
            {
                if self.wheel_target.as_deref() != Some(&v.key) {
                    self.wheel_target = Some(v.key.clone());
                    self.wheel.reset();
                }
                let steps = self.wheel.take(delta);
                if steps != 0 {
                    let result = v.refresh().and_then(|_| {
                        let next = crate::mouse_wheel::next_volume(v.level, steps);
                        if next != v.level || next != v.max_level {
                            v.set(next)?;
                        }
                        v.refresh()
                    });
                    match result {
                        Ok(()) => {
                            self.status.clear();
                            self.patch(&v);
                        }
                        Err(e) => self.status = format!("Volume unavailable: {e}"),
                    }
                }
                return;
            }
        }
        self.wheel_target = None;
        self.wheel.reset();
        self.set_scroll(pane, self.scroll(pane) - delta * 72 / 120);
    }
    fn mute(&mut self, mut v: Volume) {
        if let Err(e) = v.mute(!v.muted).and_then(|_| v.refresh()) {
            self.status = format!("Mute unavailable: {e}");
        } else {
            self.status.clear();
            self.patch(&v);
        }
    }
    fn toggle_side(&mut self) {
        self.side_open = !self.side_open;
        if !self.side_open {
            self.side_scroll = 0;
        }
        self.clamp();
        self.save_layout();
    }
}
impl Drop for Model {
    fn drop(&mut self) {
        for icon in self.icons.values() {
            unsafe {
                if !icon.is_null() {
                    DestroyIcon(*icon);
                }
            }
        }
    }
}
fn decay_peak(previous: f32, raw: f32) -> f32 {
    let value = raw.clamp(0.0, 1.0).max(previous * 0.80);
    if value < 0.004 { 0.0 } else { value }
}
fn peak_pixels(peak: f32) -> i32 {
    (peak.clamp(0.0, 1.0) * SLIDER_SPAN as f32).round() as i32
}
fn slider_value(x: i32) -> u32 {
    (((x - SLIDER_START).clamp(0, SLIDER_SPAN) as f32 / SLIDER_SPAN as f32) * 100.0).round() as u32
}
thread_local! {
    static ROUTE_MENU:Cell<bool>=const{Cell::new(false)};
    static NAV_PRESS:Cell<bool>=const{Cell::new(false)};
    static ROUTE_PRESS:RefCell<Option<AppTarget>>=const{RefCell::new(None)};
    static WINDOW:Cell<HWND>=const{Cell::new(null_mut())};
    static MODEL:RefCell<Option<Model>>=const{RefCell::new(None)};
    static TIP:Cell<HWND>=const{Cell::new(null_mut())};
    static TIP_LAST:RefCell<Option<(String,i32,i32)>>=const{RefCell::new(None)};
    static HOVER_POINT:Cell<Option<(i32,i32)>>=const{Cell::new(None)};
    static LAST_LAYOUT:RefCell<Option<([i32;4],[i32;4],Option<[i32;4]>)>>=const{RefCell::new(None)};
}
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}
fn model<T>(f: impl FnOnce(&mut Model) -> T) -> Option<T> {
    MODEL.with(|m| m.try_borrow_mut().ok().and_then(|mut m| m.as_mut().map(f)))
}
fn r(left: i32, top: i32, right: i32, bottom: i32) -> RECT {
    RECT {
        left,
        top,
        right,
        bottom,
    }
}
unsafe fn fill(hdc: HDC, rect: RECT, c: u32) {
    unsafe {
        let b = CreateSolidBrush(c);
        if !b.is_null() {
            FillRect(hdc, &rect, b);
            DeleteObject(b as _);
        }
    }
}
unsafe fn label(hdc: HDC, text: &str, mut rect: RECT, color: u32, flags: u32) {
    unsafe {
        let v: Vec<u16> = text.encode_utf16().collect();
        SetTextColor(hdc, color);
        DrawTextW(
            hdc,
            v.as_ptr(),
            v.len() as i32,
            &mut rect,
            flags | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_END_ELLIPSIS,
        );
    }
}
unsafe fn rounded(hdc: HDC, rect: RECT, color: u32, radius: i32) {
    unsafe {
        let b = CreateSolidBrush(color);
        let old = SelectObject(hdc, b as _);
        let pen = SelectObject(hdc, GetStockObject(NULL_PEN));
        RoundRect(
            hdc,
            rect.left,
            rect.top,
            rect.right,
            rect.bottom,
            radius,
            radius,
        );
        SelectObject(hdc, pen);
        SelectObject(hdc, old);
        DeleteObject(b as _);
    }
}
// A symmetric rounded 14 x 8 chevron, rasterized with subpixel coverage
// instead of relying on the tiny, font-dependent text glyph.
fn segment_distance(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let dx = bx - ax;
    let dy = by - ay;
    let t = (((px - ax) * dx + (py - ay) * dy) / (dx * dx + dy * dy)).clamp(0.0, 1.0);
    ((px - ax - t * dx).powi(2) + (py - ay - t * dy).powi(2)).sqrt()
}
unsafe fn draw_chevron(hdc: HDC, rect: RECT, open: bool, bg: u32, fg: u32) {
    let cx = (rect.left + rect.right) as f32 / 2.0;
    let cy = (rect.top + rect.bottom) as f32 / 2.0;
    let direction = if open { -1.0 } else { 1.0 };
    let ay = cy - 3.0 * direction;
    let by = cy + 3.0 * direction;
    for y in (cy as i32 - 5)..=(cy as i32 + 5) {
        for x in (cx as i32 - 8)..=(cx as i32 + 8) {
            let px = x as f32 + 0.5;
            let py = y as f32 + 0.5;
            let distance = segment_distance(px, py, cx - 6.0, ay, cx, by).min(segment_distance(
                px,
                py,
                cx,
                by,
                cx + 6.0,
                ay,
            ));
            let coverage = (1.4 - distance).clamp(0.0, 1.0);
            if coverage > 0.0 {
                let color = crate::mixer_theme::blend(bg, fg, (coverage * 100.0).round() as u32);
                unsafe {
                    SetPixelV(hdc, x, y, color);
                }
            }
        }
    }
}
unsafe fn paint_panel(hdc: HDC, m: &Model, pane: Pane) {
    unsafe {
        let p = m.panel(pane);
        let save = SaveDC(hdc);
        SetViewportOrgEx(hdc, p.left, p.top, null_mut());
        let h = p.bottom - p.top;
        fill(hdc, r(0, 0, W, h), m.theme.bg);
        if pane == Pane::Main {
            fill(hdc, r(0, 0, W, TITLE), m.theme.header);
            let name = m
                .active()
                .map(|d| d.name.as_str())
                .unwrap_or("Select playback device");
            let left = if m.side_left { HANDLE + 5 } else { 13 };
            let right = if m.side_left { W } else { W - HANDLE };
            label(
                hdc,
                name,
                r(left, 0, right - 108, TITLE),
                m.theme.fg,
                DT_LEFT,
            );
            rounded(
                hdc,
                r(right - 104, 6, right - 42, TITLE - 6),
                m.theme.surface,
                8,
            );
            label(
                hdc,
                "Menu",
                r(right - 104, 0, right - 42, TITLE),
                m.theme.fg,
                DT_CENTER,
            );
            draw_chevron(
                hdc,
                r(right - 39, 0, right - 5, TITLE),
                m.selector,
                m.theme.header,
                m.theme.fg,
            );
        } else {
            fill(hdc, r(0, 0, W, TITLE), m.theme.surface);
            label(
                hdc,
                "Other playback devices",
                r(13, 0, W - 44, TITLE),
                m.theme.fg,
                DT_LEFT,
            );
            label(
                hdc,
                "\u{00d7}",
                r(W - 42, 0, W, TITLE),
                m.theme.fg,
                DT_CENTER,
            );
        }
        let view = m.view(pane);
        let clip = SaveDC(hdc);
        IntersectClipRect(hdc, 0, TITLE, W, TITLE + view);
        let rows = m.rows(pane);
        let scroll = m.scroll(pane);
        for row in &rows {
            let y = TITLE + row.y - scroll;
            if y + row.h <= TITLE || y >= TITLE + view {
                continue;
            }
            match &row.kind {
                Kind::Header(id) => {
                    let Some(d) = m.devices.iter().find(|d| &d.id == id) else {
                        continue;
                    };
                    fill(hdc, r(0, y, W, y + row.h), m.theme.surface);
                    label(
                        hdc,
                        &d.name,
                        r(13, y, W - 36, y + row.h),
                        m.theme.fg,
                        DT_LEFT,
                    );
                    draw_chevron(
                        hdc,
                        r(W - 36, y, W - 8, y + row.h),
                        m.side_expanded.contains(id),
                        m.theme.surface,
                        m.theme.fg,
                    );
                }
                Kind::Slider(v, master) => {
                    if *master {
                        fill(
                            hdc,
                            r(0, y, W, y + row.h),
                            if pane == Pane::Main {
                                m.theme.header
                            } else {
                                m.theme.surface
                            },
                        );
                    }
                    if m.focused.as_ref() == Some(&v.key) {
                        fill(hdc, r(4, y + 2, 7, y + row.h - 2), m.theme.accent);
                    }
                    let cy = y + row.h / 2;
                    let icon_rect = r(
                        ICON_X,
                        cy - ICON_SIZE / 2,
                        ICON_X + ICON_SIZE,
                        cy + ICON_SIZE / 2,
                    );
                    if *master {
                        draw_speaker(hdc, icon_rect, v.muted, m.theme);
                    } else {
                        let icon = m
                            .icons
                            .get(&mixer_icons::key(v))
                            .copied()
                            .filter(|i| !i.is_null())
                            .unwrap_or_else(|| LoadIconW(null_mut(), IDI_APPLICATION));
                        if !icon.is_null() {
                            DrawIconEx(
                                hdc,
                                icon_rect.left,
                                icon_rect.top,
                                icon,
                                ICON_SIZE,
                                ICON_SIZE,
                                0,
                                null_mut(),
                                DI_NORMAL,
                            );
                        }
                        if v.muted {
                            strike_icon(hdc, icon_rect, m.theme);
                        }
                    }
                    if v.mixed_mute {
                        rounded(
                            hdc,
                            r(
                                ICON_X + ICON_SIZE - 4,
                                cy + 7,
                                ICON_X + ICON_SIZE + 2,
                                cy + 13,
                            ),
                            m.theme.mixed,
                            6,
                        );
                    }
                    let x = SLIDER_START + SLIDER_SPAN * v.level as i32 / 100;
                    fill(
                        hdc,
                        r(SLIDER_START, cy - 1, SLIDER_END, cy + 1),
                        m.theme.track,
                    );
                    fill(
                        hdc,
                        r(SLIDER_START, cy - 1, x, cy + 1),
                        if v.muted {
                            m.theme.muted
                        } else {
                            m.theme.accent
                        },
                    );
                    if v.max_level > v.level {
                        fill(
                            hdc,
                            r(
                                x,
                                cy - 1,
                                SLIDER_START + SLIDER_SPAN * v.max_level as i32 / 100,
                                cy + 1,
                            ),
                            m.theme.mixed,
                        );
                    }
                    let peak = peak_pixels(m.peaks.get(&v.key).copied().unwrap_or(0.0));
                    if peak > 0 {
                        // A separate white meter, not the actual volume setting.
                        fill(
                            hdc,
                            r(SLIDER_START, cy - 2, SLIDER_START + peak, cy + 2),
                            if v.muted { m.theme.muted } else { m.theme.peak },
                        );
                    }
                    rounded(
                        hdc,
                        r(x - 4, cy - 11, x + 4, cy + 11),
                        if v.muted {
                            m.theme.muted
                        } else {
                            m.theme.accent
                        },
                        8,
                    );
                    let number = r(
                        SLIDER_END + 8,
                        cy - 13,
                        if *master { W - 10 } else { ROUTE_X - 5 },
                        cy + 13,
                    );
                    rounded(hdc, number, m.theme.surface, 6);
                    label(hdc, &v.level_text(), number, m.theme.fg, DT_CENTER);
                    if !*master && AppTarget::from_volume(v).is_some() {
                        let button = r(ROUTE_X, cy - 13, W - 8, cy + 13);
                        rounded(hdc, button, m.theme.surface, 7);
                        crate::panel_ui::icon(hdc, 0xe8ab, button, m.theme.fg, 15);
                    }
                }
                Kind::Empty => label(
                    hdc,
                    if pane == Pane::Side && m.devices.iter().all(|d| d.default) {
                        "No other playback devices"
                    } else if pane == Pane::Main && m.active().is_none() {
                        "No default playback device"
                    } else {
                        "No active audio sessions"
                    },
                    r(16, y, W - 16, y + row.h),
                    m.theme.muted,
                    DT_LEFT,
                ),
            }
        }
        RestoreDC(hdc, clip);
        let content = total(&rows);
        if content > view {
            let thumb = (view * view / content).max(20);
            let offset = scroll * (view - thumb) / (content - view).max(1);
            rounded(
                hdc,
                r(W - 5, TITLE + offset, W - 2, TITLE + offset + thumb),
                m.theme.muted,
                4,
            );
        }
        if m.footer(pane) > 0 {
            label(
                hdc,
                &m.status,
                r(12, h - 24, W - 8, h),
                m.theme.muted,
                DT_LEFT,
            );
        }
        if pane == Pane::Main && m.selector {
            paint_dropdown(hdc, m);
        }
        RestoreDC(hdc, save);
    }
}
unsafe fn paint_dropdown(hdc: HDC, m: &Model) {
    unsafe {
        let rect = m.dropdown_rect();
        if m.devices.is_empty() {
            return;
        }
        fill(
            hdc,
            r(rect.left - 1, rect.top - 1, rect.right + 1, rect.bottom + 1),
            m.theme.divider,
        );
        fill(hdc, rect, m.theme.surface);
        let end = (m.dropdown_scroll + m.dropdown_capacity()).min(m.devices.len());
        for (i, d) in m
            .devices
            .iter()
            .enumerate()
            .take(end)
            .skip(m.dropdown_scroll)
        {
            let y = rect.top + 2 + ((i - m.dropdown_scroll) as i32) * DROP_ROW;
            let bg = if m.dropdown_hover == Some(i) {
                m.theme.hover
            } else if d.default {
                m.theme.selected
            } else {
                m.theme.surface
            };
            fill(hdc, r(rect.left + 2, y, rect.right - 2, y + DROP_ROW), bg);
            if d.default {
                label(
                    hdc,
                    "\u{2713}",
                    r(rect.left + 5, y, rect.left + 30, y + DROP_ROW),
                    m.theme.fg,
                    DT_CENTER,
                );
            }
            label(
                hdc,
                &d.name,
                r(rect.left + 32, y, rect.right - 10, y + DROP_ROW),
                m.theme.fg,
                DT_LEFT,
            );
        }
        if m.devices.len() > m.dropdown_capacity() {
            let h = rect.bottom - rect.top - 4;
            let thumb = (h * m.dropdown_capacity() as i32 / m.devices.len() as i32).max(12);
            let offset = (h - thumb) * m.dropdown_scroll as i32
                / (m.devices.len() - m.dropdown_capacity()).max(1) as i32;
            rounded(
                hdc,
                r(
                    rect.right - 5,
                    rect.top + 2 + offset,
                    rect.right - 2,
                    rect.top + 2 + offset + thumb,
                ),
                m.theme.muted,
                4,
            );
        }
    }
}
unsafe fn paint_handle(hdc: HDC, m: &Model) {
    unsafe {
        let h = m.handle_rect();
        let cx = (h.left + h.right) / 2;
        let cy = (h.top + h.bottom) / 2;
        let background = crate::mixer_theme::blend(m.theme.header, m.theme.bg, 45);
        rounded(hdc, r(cx - 6, cy - 15, cx + 6, cy + 15), background, 8);
        rounded(hdc, r(cx - 2, cy - 11, cx + 2, cy + 11), m.theme.accent, 4);
    }
}
unsafe fn paint(hwnd: HWND, m: &Model) {
    unsafe {
        let mut ps: PAINTSTRUCT = std::mem::zeroed();
        let screen = BeginPaint(hwnd, &mut ps);
        let mut rect: RECT = std::mem::zeroed();
        GetClientRect(hwnd, &mut rect);
        let hdc = CreateCompatibleDC(screen);
        let bmp = CreateCompatibleBitmap(screen, rect.right, rect.bottom);
        if hdc.is_null() || bmp.is_null() {
            if !bmp.is_null() {
                DeleteObject(bmp as _);
            }
            if !hdc.is_null() {
                DeleteDC(hdc);
            }
            EndPaint(hwnd, &ps);
            return;
        }
        let old_bmp = SelectObject(hdc, bmp as _);
        let font = CreateFontW(
            -14,
            0,
            0,
            0,
            400,
            0,
            0,
            0,
            1,
            0,
            0,
            5,
            0,
            wide("Segoe UI").as_ptr(),
        );
        let old_font = SelectObject(
            hdc,
            if font.is_null() {
                GetStockObject(DEFAULT_GUI_FONT as i32)
            } else {
                font as _
            },
        );
        SetBkMode(hdc, TRANSPARENT as i32);
        fill(hdc, rect, m.theme.bg);
        paint_panel(hdc, m, Pane::Main);
        if m.side_open {
            paint_panel(hdc, m, Pane::Side);
        }
        paint_handle(hdc, m);
        BitBlt(screen, 0, 0, rect.right, rect.bottom, hdc, 0, 0, SRCCOPY);
        SelectObject(hdc, old_font);
        if !font.is_null() {
            DeleteObject(font as _);
        }
        SelectObject(hdc, old_bmp);
        DeleteObject(bmp as _);
        DeleteDC(hdc);
        EndPaint(hwnd, &ps);
    }
}
unsafe fn stroke(hdc: HDC, points: &[POINT], color: u32, width: i32) {
    unsafe {
        let pen = CreatePen(PS_SOLID, width, color);
        if pen.is_null() {
            return;
        }
        let old = SelectObject(hdc, pen as _);
        Polyline(hdc, points.as_ptr(), points.len() as i32);
        SelectObject(hdc, old);
        DeleteObject(pen as _);
    }
}
unsafe fn strike_icon(hdc: HDC, rect: RECT, theme: Theme) {
    unsafe {
        let a = POINT {
            x: rect.left + 1,
            y: rect.bottom - 2,
        };
        let b = POINT {
            x: rect.right - 1,
            y: rect.top + 1,
        };
        stroke(hdc, &[a, b], theme.bg, 4);
        stroke(hdc, &[a, b], theme.muted, 2);
    }
}
unsafe fn draw_speaker(hdc: HDC, rect: RECT, muted: bool, theme: Theme) {
    unsafe {
        let x = rect.left;
        let y = rect.top;
        let color = if muted { theme.muted } else { theme.fg };
        let points = [
            POINT { x: x + 2, y: y + 9 },
            POINT { x: x + 7, y: y + 9 },
            POINT {
                x: x + 13,
                y: y + 3,
            },
            POINT {
                x: x + 13,
                y: y + 21,
            },
            POINT {
                x: x + 7,
                y: y + 15,
            },
            POINT {
                x: x + 2,
                y: y + 15,
            },
            POINT { x: x + 2, y: y + 9 },
        ];
        stroke(hdc, &points, color, 2);
        if muted {
            stroke(
                hdc,
                &[
                    POINT {
                        x: x + 16,
                        y: y + 9,
                    },
                    POINT {
                        x: x + 22,
                        y: y + 15,
                    },
                ],
                color,
                2,
            );
            stroke(
                hdc,
                &[
                    POINT {
                        x: x + 22,
                        y: y + 9,
                    },
                    POINT {
                        x: x + 16,
                        y: y + 15,
                    },
                ],
                color,
                2,
            );
        } else {
            stroke(
                hdc,
                &[
                    POINT {
                        x: x + 16,
                        y: y + 8,
                    },
                    POINT {
                        x: x + 18,
                        y: y + 12,
                    },
                    POINT {
                        x: x + 16,
                        y: y + 16,
                    },
                ],
                color,
                2,
            );
            stroke(
                hdc,
                &[
                    POINT {
                        x: x + 19,
                        y: y + 4,
                    },
                    POINT {
                        x: x + 22,
                        y: y + 8,
                    },
                    POINT {
                        x: x + 23,
                        y: y + 12,
                    },
                    POINT {
                        x: x + 22,
                        y: y + 16,
                    },
                    POINT {
                        x: x + 19,
                        y: y + 20,
                    },
                ],
                color,
                2,
            );
        }
    }
}
unsafe extern "system" fn tip_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_NCHITTEST => HTTRANSPARENT as isize,
            WM_MOUSEACTIVATE => MA_NOACTIVATE as isize,
            WM_ERASEBKGND => 1,
            WM_PAINT => {
                let mut ps: PAINTSTRUCT = std::mem::zeroed();
                let hdc = BeginPaint(hwnd, &mut ps);
                let mut rect: RECT = std::mem::zeroed();
                GetClientRect(hwnd, &mut rect);
                let theme = Theme::current();
                fill(hdc, rect, theme.track);
                rounded(
                    hdc,
                    r(1, 1, rect.right - 1, rect.bottom - 1),
                    theme.surface,
                    9,
                );
                let font = CreateFontW(
                    -14,
                    0,
                    0,
                    0,
                    400,
                    0,
                    0,
                    0,
                    1,
                    0,
                    0,
                    5,
                    0,
                    wide("Segoe UI").as_ptr(),
                );
                let old = SelectObject(
                    hdc,
                    if font.is_null() {
                        GetStockObject(DEFAULT_GUI_FONT as i32)
                    } else {
                        font as _
                    },
                );
                SetBkMode(hdc, TRANSPARENT as i32);
                let mut text = vec![0u16; GetWindowTextLengthW(hwnd).max(0) as usize + 1];
                let len =
                    GetWindowTextW(hwnd, text.as_mut_ptr(), text.len() as i32).max(0) as usize;
                label(
                    hdc,
                    &String::from_utf16_lossy(&text[..len]),
                    r(10, 0, rect.right - 10, rect.bottom),
                    theme.fg,
                    DT_CENTER,
                );
                SelectObject(hdc, old);
                if !font.is_null() {
                    DeleteObject(font as _);
                }
                EndPaint(hwnd, &ps);
                0
            }
            _ => DefWindowProcW(hwnd, msg, w, l),
        }
    }
}
fn hide_tip() {
    let tip = TIP.with(Cell::get);
    if !tip.is_null() {
        unsafe {
            ShowWindow(tip, SW_HIDE);
        }
    }
    TIP_LAST.with(|v| *v.borrow_mut() = None);
}
fn clear_hover() {
    HOVER_POINT.with(|p| p.set(None));
    hide_tip();
}
fn show_tip(owner: HWND, name: String, mut point: POINT) {
    unsafe {
        ClientToScreen(owner, &mut point);
        let last = (name.clone(), point.x, point.y);
        if TIP_LAST.with(|v| v.borrow().as_ref() == Some(&last)) {
            return;
        }
        let mut tip = TIP.with(Cell::get);
        if tip.is_null() {
            let module = GetModuleHandleW(null());
            let cls = wide(TIP_CLASS);
            let wc = WNDCLASSW {
                lpfnWndProc: Some(tip_proc),
                hInstance: module,
                lpszClassName: cls.as_ptr(),
                ..std::mem::zeroed()
            };
            if RegisterClassW(&wc) == 0 {
                return;
            }
            tip = CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT,
                cls.as_ptr(),
                null(),
                WS_POPUP,
                0,
                0,
                1,
                1,
                owner,
                null_mut(),
                module,
                null(),
            );
            if tip.is_null() {
                return;
            }
            TIP.with(|v| v.set(tip));
        }
        let text = wide(&name);
        let dc = GetDC(owner);
        let font = CreateFontW(
            -14,
            0,
            0,
            0,
            400,
            0,
            0,
            0,
            1,
            0,
            0,
            5,
            0,
            wide("Segoe UI").as_ptr(),
        );
        let old = if !font.is_null() {
            SelectObject(dc, font as _)
        } else {
            null_mut()
        };
        let mut size: SIZE = std::mem::zeroed();
        GetTextExtentPoint32W(dc, text.as_ptr(), (text.len() - 1) as i32, &mut size);
        if !font.is_null() {
            SelectObject(dc, old);
            DeleteObject(font as _);
        }
        ReleaseDC(owner, dc);
        let width = (size.cx + 26).clamp(72, 480);
        let height = 32;
        let mut x = point.x - width / 2;
        let mut y = point.y - height - 6;
        let mon = MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST);
        let mut info: MONITORINFO = std::mem::zeroed();
        info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        if GetMonitorInfoW(mon, &mut info) != 0 {
            x = x.clamp(
                info.rcWork.left + 4,
                (info.rcWork.right - width - 4).max(info.rcWork.left + 4),
            );
            if y < info.rcWork.top {
                y = point.y + ICON_SIZE + 6;
            }
        }
        SetWindowTextW(tip, text.as_ptr());
        let region = CreateRoundRectRgn(0, 0, width + 1, height + 1, 10, 10);
        if SetWindowRgn(tip, region, 0) == 0 {
            DeleteObject(region as _);
        }
        SetWindowPos(
            tip,
            HWND_TOPMOST,
            x,
            y,
            width,
            height,
            SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
        InvalidateRect(tip, null(), 0);
        TIP_LAST.with(|v| *v.borrow_mut() = Some(last));
    }
}
fn update_hover(hwnd: HWND, x: i32, y: i32) {
    HOVER_POINT.with(|p| p.set(Some((x, y))));
    if let Some((name, pt)) = model(|m| m.hover(x, y)).flatten() {
        show_tip(hwnd, name, pt)
    } else {
        hide_tip()
    }
}
fn coords(l: LPARAM) -> (i32, i32) {
    ((l as u16 as i16) as i32, ((l >> 16) as u16 as i16) as i32)
}
unsafe fn resize_to_content(hwnd: HWND, _force: bool) {
    let result = model(|m| {
        if m.drag.is_some() {
            return None;
        }
        m.clamp();
        Some((
            m.bounds(),
            m.panel(Pane::Main),
            m.side_open.then(|| m.panel(Pane::Side)),
        ))
    })
    .flatten();
    if let Some((b, main, side)) = result {
        let arr = |r: RECT| [r.left, r.top, r.right, r.bottom];
        let key = (arr(b), arr(main), side.map(arr));
        let changed = LAST_LAYOUT.with(|v| {
            let mut v = v.borrow_mut();
            if v.as_ref() == Some(&key) {
                false
            } else {
                *v = Some(key);
                true
            }
        });
        if !changed {
            return;
        }
        clear_hover();
        unsafe {
            SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                b.left,
                b.top,
                b.right - b.left,
                b.bottom - b.top,
                SWP_NOACTIVATE,
            );
            let region =
                CreateRoundRectRgn(main.left, main.top, main.right + 1, main.bottom + 1, 14, 14);
            if let Some(p) = side {
                let extra = CreateRoundRectRgn(p.left, p.top, p.right + 1, p.bottom + 1, 14, 14);
                CombineRgn(region, region, extra, RGN_OR);
                DeleteObject(extra as _);
            }
            if SetWindowRgn(hwnd, region, 1) == 0 {
                DeleteObject(region as _);
            }
        }
    }
}
fn hide(hwnd: HWND) {
    crate::number_edit::finish(hwnd, false, false);
    NAV_PRESS.with(|p| p.set(false));
    ROUTE_PRESS.with(|p| p.borrow_mut().take());
    clear_hover();
    LAST_LAYOUT.with(|v| *v.borrow_mut() = None);
    unsafe {
        KillTimer(hwnd, TIMER);
        KillTimer(hwnd, PEAK_TIMER);
        ShowWindow(hwnd, SW_HIDE);
    }
    MODEL.with(|m| {
        if let Ok(mut v) = m.try_borrow_mut() {
            *v = None;
        }
    });
}
pub fn close() {
    let h = WINDOW.with(Cell::get);
    if !h.is_null() {
        hide(h);
    }
}
fn edit_number(hwnd: HWND, v: Volume, rect: RECT) {
    let key = v.key.clone();
    let theme = model(|m| {
        m.focused = Some(key.clone());
        m.theme
    })
    .unwrap_or_else(Theme::current);
    crate::number_edit::open(hwnd, rect, v.level, 100, theme, move |value| {
        model(|m| {
            // Re-read the device/session list at commit, then resolve the
            // original stable row identity rather than a stale row index.
            m.refresh();
            let current = m
                .devices
                .iter()
                .flat_map(|d| d.master.iter().chain(d.sessions.iter()))
                .find(|t| t.key == key)
                .cloned();
            if let Some(mut target) = current {
                match target.set(value).and_then(|_| target.refresh()) {
                    Ok(()) => {
                        m.patch(&target);
                        m.status.clear();
                    }
                    Err(e) => m.status = format!("Volume unavailable: {e}"),
                }
            } else {
                m.status = "Audio device or session no longer available".into();
            }
        });
        unsafe {
            resize_to_content(hwnd, true);
            InvalidateRect(hwnd, null(), 0);
        }
    });
}
fn open_route(hwnd: HWND, target: AppTarget, mut point: POINT) {
    crate::number_edit::finish(hwnd, false, false);
    clear_hover();
    ROUTE_MENU.with(|b| b.set(true));
    let result = (|| -> Result<Option<String>> {
        let menu = app_route::menu(&target)?;
        unsafe {
            ClientToScreen(hwnd, &mut point);
        }
        // Native owner-drawn menu; borrow no model while Windows dispatches
        // the nested message loop. Session identity is revalidated on apply.
        let choice = output_menu::choose_option(hwnd, &menu.labels, menu.selected, point)?;
        let Some(i) = choice else { return Ok(None) };
        let id = menu.choices.get(i).context("Invalid playback choice")?;
        app_route::set(&target, id.as_deref())?;
        Ok(Some(format!("{}: output saved", target.name)))
    })();
    ROUTE_MENU.with(|b| b.set(false));
    match result {
        Ok(Some(msg)) => {
            crate::log(&msg);
            model(|m| {
                m.status = msg;
                m.refresh();
            });
        }
        Ok(None) => {}
        Err(e) => {
            let text = format!("Route unavailable: {e:#}");
            crate::log(&text);
            model(|m| m.status = text);
        }
    }
    unsafe {
        if IsWindowVisible(hwnd) != 0 {
            resize_to_content(hwnd, true);
            InvalidateRect(hwnd, null(), 0);
            if GetForegroundWindow() != hwnd {
                hide(hwnd);
            }
        }
    }
}
unsafe extern "system" fn proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            crate::number_edit::BLUR_MESSAGE => {
                crate::number_edit::blur(hwnd, w as HWND);
                0
            }
            WM_CTLCOLOREDIT => crate::number_edit::color(w as HDC, l as HWND)
                .unwrap_or_else(|| DefWindowProcW(hwnd, msg, w, l)),
            WM_MEASUREITEM if output_menu::measure(l) => 1,
            WM_DRAWITEM if output_menu::draw(l) => 1,
            WM_ERASEBKGND => 1,
            WM_PAINT => {
                if model(|m| paint(hwnd, m)).is_none() {
                    let mut p: PAINTSTRUCT = std::mem::zeroed();
                    BeginPaint(hwnd, &mut p);
                    EndPaint(hwnd, &p);
                }
                0
            }
            WM_ACTIVATE if (w & 0xffff) == WA_INACTIVE as usize => {
                if !ROUTE_MENU.with(Cell::get) {
                    hide(hwnd);
                }
                0
            }
            WM_CLOSE => {
                hide(hwnd);
                0
            }
            WM_TIMER if w == PEAK_TIMER => {
                if model(|m| m.sample_peaks()).unwrap_or(false) {
                    InvalidateRect(hwnd, null(), 0);
                }
                0
            }
            WM_TIMER if w == TIMER => {
                if ROUTE_MENU.with(Cell::get) || crate::number_edit::active(hwnd) {
                    return 0;
                }
                model(|m| m.refresh());
                resize_to_content(hwnd, true);
                if let Some((x, y)) = HOVER_POINT.with(Cell::get) {
                    let changed = model(|m| {
                        let next = m
                            .hit(x, y)
                            .filter(|(pane, _, _)| *pane == Pane::Main)
                            .and_then(|(_, px, py)| m.dropdown_index(px, py));
                        let changed = next != m.dropdown_hover;
                        m.dropdown_hover = next;
                        changed
                    })
                    .unwrap_or(false);
                    if changed {
                        InvalidateRect(hwnd, null(), 0);
                    }
                    update_hover(hwnd, x, y);
                }
                InvalidateRect(hwnd, null(), 0);
                0
            }
            MOUSE_LEAVE => {
                clear_hover();
                0
            }
            WM_MOUSEWHEEL => {
                crate::number_edit::finish(hwnd, false, true);
                clear_hover();
                let delta = ((w >> 16) as u16 as i16) as i32;
                let (x, y) = coords(l);
                let mut p = POINT { x, y };
                ScreenToClient(hwnd, &mut p);
                let shift = (w & 0x0004) != 0;
                model(|m| {
                    if let Some((pane, px, py)) = m.hit(p.x, p.y) {
                        m.wheel_scroll(pane, px, py, delta, shift);
                    }
                });
                InvalidateRect(hwnd, null(), 0);
                0
            }
            WM_LBUTTONDOWN => {
                clear_hover();
                let (x, y) = coords(l);
                NAV_PRESS.with(|p| p.set(false));
                ROUTE_PRESS.with(|p| p.borrow_mut().take());
                crate::number_edit::finish(hwnd, false, true);
                if let Some((v, rect)) = model(|m| m.number_at(x, y)).flatten() {
                    edit_number(hwnd, v, rect);
                    return 0;
                }
                if model(|m| m.navigation(x, y)).unwrap_or(false) {
                    NAV_PRESS.with(|p| p.set(true));
                    return 0;
                }
                if let Some(target) = model(|m| m.route_at(x, y, true)).flatten() {
                    ROUTE_PRESS.with(|p| *p.borrow_mut() = Some(target));
                    return 0;
                }
                let capture = model(|m| {
                    if m.hit_handle(x, y) {
                        m.toggle_side();
                        return false;
                    }
                    let Some((pane, px, py)) = m.hit(x, y) else {
                        return false;
                    };
                    if py < TITLE {
                        if pane == Pane::Main {
                            m.toggle_selector();
                        } else if px >= W - 43 {
                            m.toggle_side();
                        }
                        return false;
                    }
                    if pane == Pane::Main && m.selector {
                        if let Some(i) = m.dropdown_index(px, py) {
                            let id = m.devices[i].id.clone();
                            m.choose(&id);
                        } else {
                            m.toggle_selector();
                        }
                        return false;
                    }
                    if py >= TITLE + m.view(pane) {
                        return false;
                    }
                    let yy = py - TITLE + m.scroll(pane);
                    let Some(row) = m
                        .rows(pane)
                        .into_iter()
                        .find(|r| yy >= r.y && yy < r.y + r.h)
                    else {
                        return false;
                    };
                    match row.kind {
                        Kind::Header(id) => {
                            m.toggle_endpoint(id);
                            false
                        }
                        Kind::Slider(v, _) => {
                            m.focused = Some(v.key.clone());
                            if px >= SLIDER_START - 6 && px <= SLIDER_END + 7 {
                                let origin = m.panel(pane).left;
                                m.drag = Some((v.clone(), origin));
                                m.set_at(v, origin, x);
                                true
                            } else if px < ICON_HIT_END {
                                m.mute(v);
                                false
                            } else {
                                false
                            }
                        }
                        Kind::Empty => false,
                    }
                })
                .unwrap_or(false);
                if capture {
                    SetCapture(hwnd);
                } else {
                    resize_to_content(hwnd, true);
                }
                InvalidateRect(hwnd, null(), 0);
                0
            }
            WM_MOUSEMOVE => {
                let (x, y) = coords(l);
                let dragging = model(|m| {
                    if let Some((v, origin)) = m.drag.clone() {
                        m.set_at(v, origin, x);
                        true
                    } else {
                        false
                    }
                })
                .unwrap_or(false);
                if dragging {
                    clear_hover();
                    InvalidateRect(hwnd, null(), 0);
                } else {
                    let mut tracking = TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    TrackMouseEvent(&mut tracking);
                    let changed = model(|m| {
                        let next = m
                            .hit(x, y)
                            .filter(|(pane, _, _)| *pane == Pane::Main)
                            .and_then(|(_, px, py)| m.dropdown_index(px, py));
                        let changed = next != m.dropdown_hover;
                        m.dropdown_hover = next;
                        changed
                    })
                    .unwrap_or(false);
                    if changed {
                        InvalidateRect(hwnd, null(), 0);
                    }
                    update_hover(hwnd, x, y);
                }
                0
            }
            WM_RBUTTONUP => {
                crate::number_edit::finish(hwnd, false, true);
                let (x, y) = coords(l);
                if let Some(app) = model(|m| m.route_at(x, y, false)).flatten() {
                    open_route(hwnd, app, POINT { x, y: y + 8 });
                }
                0
            }
            WM_LBUTTONUP => {
                let (x, y) = coords(l);
                if NAV_PRESS.with(|p| p.replace(false)) {
                    if model(|m| m.navigation(x, y)).unwrap_or(false) {
                        hide(hwnd);
                        crate::popup::show_existing(true, false, false);
                    }
                    return 0;
                }
                let route = ROUTE_PRESS.with(|p| p.borrow_mut().take());
                if let Some(app) = route {
                    if model(|m| m.route_at(x, y, true)).flatten().as_ref() == Some(&app) {
                        open_route(hwnd, app, POINT { x, y: y + 8 });
                    }
                    return 0;
                }
                let dragging = model(|m| {
                    if let Some((v, origin)) = m.drag.clone() {
                        m.set_at(v, origin, x);
                        m.drag = None;
                        true
                    } else {
                        false
                    }
                })
                .unwrap_or(false);
                if dragging {
                    ReleaseCapture();
                    resize_to_content(hwnd, true);
                    InvalidateRect(hwnd, null(), 0);
                }
                0
            }
            WM_CAPTURECHANGED => {
                model(|m| m.drag = None);
                0
            }
            WM_KEYDOWN => {
                clear_hover();
                if w as u16 == VK_ESCAPE {
                    if model(|m| {
                        if m.selector {
                            m.toggle_selector();
                            true
                        } else {
                            false
                        }
                    })
                    .unwrap_or(false)
                    {
                        InvalidateRect(hwnd, null(), 0);
                    } else {
                        hide(hwnd);
                    }
                    return 0;
                }
                if w as u16 == 0x71 {
                    // F2 edits the focused numeric value.
                    let target = model(|m| {
                        if m.selector {
                            return None;
                        }
                        let key = m.focused.as_ref()?;
                        for pane in [Pane::Main, Pane::Side] {
                            if pane == Pane::Side && !m.side_open {
                                continue;
                            }
                            for row in m.rows(pane) {
                                if let Kind::Slider(v, master) = &row.kind {
                                    if &v.key == key {
                                        let rect = m.number_rect(pane, &row, *master);
                                        let p = m.panel(pane);
                                        if rect.top >= p.top + TITLE
                                            && rect.bottom <= p.top + TITLE + m.view(pane)
                                        {
                                            return Some((v.clone(), rect));
                                        }
                                    }
                                }
                            }
                        }
                        None
                    })
                    .flatten();
                    if let Some((v, rect)) = target {
                        edit_number(hwnd, v, rect);
                        return 0;
                    }
                }
                if w as u16 == VK_RETURN {
                    let target = model(|m| {
                        if m.selector {
                            return None;
                        }
                        let key = m.focused.as_ref()?;
                        for pane in [Pane::Main, Pane::Side] {
                            if pane == Pane::Side && !m.side_open {
                                continue;
                            }
                            for row in m.rows(pane) {
                                if let Kind::Slider(v, false) = row.kind {
                                    if &v.key == key {
                                        let p = m.panel(pane);
                                        return AppTarget::from_volume(&v).map(|a| {
                                            (
                                                a,
                                                POINT {
                                                    x: p.left + ROUTE_X,
                                                    y: p.top + TITLE + row.y - m.scroll(pane)
                                                        + row.h,
                                                },
                                            )
                                        });
                                    }
                                }
                            }
                        }
                        None
                    })
                    .flatten();
                    if let Some((app, point)) = target {
                        open_route(hwnd, app, point);
                        return 0;
                    }
                }
                model(|m| {
                    if m.selector {
                        let len = m.devices.len();
                        if len == 0 {
                            return;
                        }
                        match w as u16 {
                            VK_UP | VK_DOWN => {
                                let old = m.dropdown_hover.unwrap_or_else(|| {
                                    m.devices.iter().position(|d| d.default).unwrap_or(0)
                                });
                                let i = if w as u16 == VK_UP {
                                    old.saturating_sub(1)
                                } else {
                                    (old + 1).min(len - 1)
                                };
                                m.dropdown_hover = Some(i);
                                let capacity = m.dropdown_capacity();
                                if i < m.dropdown_scroll {
                                    m.dropdown_scroll = i;
                                } else if i >= m.dropdown_scroll + capacity {
                                    m.dropdown_scroll = i + 1 - capacity;
                                }
                            }
                            VK_RETURN | VK_SPACE => {
                                let i = m.dropdown_hover.unwrap_or_else(|| {
                                    m.devices.iter().position(|d| d.default).unwrap_or(0)
                                });
                                let id = m.devices[i.min(len - 1)].id.clone();
                                m.choose(&id);
                            }
                            _ => {}
                        }
                        return;
                    }
                    if w as u16 == VK_RETURN && m.focused.is_none() {
                        m.toggle_selector();
                        return;
                    }
                    let mut sliders = Vec::new();
                    for pane in [Pane::Main, Pane::Side] {
                        if pane == Pane::Side && !m.side_open {
                            continue;
                        }
                        for row in m.rows(pane) {
                            if let Kind::Slider(v, _) = row.kind {
                                sliders.push((pane, row.y, row.h, v));
                            }
                        }
                    }
                    if sliders.is_empty() {
                        return;
                    }
                    let index = sliders
                        .iter()
                        .position(|(_, _, _, v)| m.focused.as_ref() == Some(&v.key));
                    match w as u16 {
                        VK_TAB | VK_DOWN | VK_UP => {
                            let n = if w as u16 == VK_UP {
                                index.map(|i| i.saturating_sub(1)).unwrap_or(0)
                            } else {
                                index.map(|i| (i + 1) % sliders.len()).unwrap_or(0)
                            };
                            let (pane, y, h, v) = &sliders[n];
                            m.focused = Some(v.key.clone());
                            let scroll = m.scroll(*pane);
                            let view = m.view(*pane);
                            if *y < scroll {
                                m.set_scroll(*pane, *y)
                            } else if y + h > scroll + view {
                                m.set_scroll(*pane, y + h - view)
                            }
                        }
                        VK_LEFT | VK_RIGHT | VK_SPACE => {
                            if let Some(i) = index {
                                let mut v = sliders[i].3.clone();
                                if w as u16 == VK_SPACE {
                                    m.mute(v)
                                } else {
                                    let next = if w as u16 == VK_LEFT {
                                        v.level.saturating_sub(1)
                                    } else {
                                        (v.level + 1).min(100)
                                    };
                                    if v.set(next).and_then(|_| v.refresh()).is_ok() {
                                        m.patch(&v);
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                });
                resize_to_content(hwnd, true);
                InvalidateRect(hwnd, null(), 0);
                0
            }
            _ => DefWindowProcW(hwnd, msg, w, l),
        }
    }
}
pub fn toggle(rect: Option<tray_icon::Rect>) -> Result<()> {
    unsafe {
        let mut hwnd = WINDOW.with(Cell::get);
        if !hwnd.is_null() && IsWindowVisible(hwnd) != 0 {
            hide(hwnd);
            return Ok(());
        }
        if hwnd.is_null() {
            let module = GetModuleHandleW(null());
            let cls = wide(CLASS);
            let wc = WNDCLASSW {
                lpfnWndProc: Some(proc),
                hInstance: module,
                hCursor: LoadCursorW(null_mut(), IDC_ARROW),
                lpszClassName: cls.as_ptr(),
                ..std::mem::zeroed()
            };
            if RegisterClassW(&wc) == 0 {
                bail!("register mixer: {}", std::io::Error::last_os_error())
            }
            hwnd = CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
                cls.as_ptr(),
                wide("SoundFlow Volume Mixer").as_ptr(),
                WS_POPUP | WS_CLIPCHILDREN,
                0,
                0,
                W,
                360,
                null_mut(),
                null_mut(),
                module,
                null(),
            );
            if hwnd.is_null() {
                bail!("create mixer: {}", std::io::Error::last_os_error())
            }
            WINDOW.with(|h| h.set(hwnd));
        }
        let mut m = Model::new()?;
        let (x, y, flags) = output_menu::anchor(rect);
        let mon = MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST);
        let mut info: MONITORINFO = std::mem::zeroed();
        info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        if GetMonitorInfoW(mon, &mut info) == 0 {
            bail!("Cannot locate tray monitor")
        }
        m.max_height = ((info.rcWork.bottom - info.rcWork.top) - 100).clamp(160, 580);
        m.work_left = info.rcWork.left;
        m.work_right = info.rcWork.right;
        m.main_left =
            (x - W / 2).clamp(m.work_left + 6, (m.work_right - W - 6).max(m.work_left + 6));
        m.choose_side_direction();
        m.anchor_y = y;
        m.bottom_aligned = flags & TPM_BOTTOMALIGN != 0;
        MODEL.with(|v| *v.borrow_mut() = Some(m));
        resize_to_content(hwnd, true);
        ShowWindow(hwnd, SW_SHOW);
        SetForegroundWindow(hwnd);
        SetFocus(hwnd);
        SetTimer(hwnd, TIMER, 800, None);
        SetTimer(hwnd, PEAK_TIMER, 40, None);
        InvalidateRect(hwnd, null(), 0);
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn slider_clamps() {
        assert_eq!(slider_value(0), 0);
        assert_eq!(slider_value((SLIDER_START + SLIDER_END) / 2), 50);
        assert_eq!(slider_value(900), 100);
    }
    #[test]
    fn layout_state_persists_across_replacement() {
        let dir =
            std::env::temp_dir().join(format!("soundflow-mixer-layout-{}", std::process::id()));
        let path = dir.join("mixer-ui.toml");
        let expanded = LayoutState {
            side_open: true,
            expanded_endpoints: vec!["endpoint-a".into(), "endpoint-b".into()],
        };
        expanded.save_to(&path).unwrap();
        assert_eq!(
            toml::from_str::<LayoutState>(&std::fs::read_to_string(&path).unwrap()).unwrap(),
            expanded
        );
        let collapsed = LayoutState {
            side_open: false,
            expanded_endpoints: vec!["endpoint-b".into()],
        };
        collapsed.save_to(&path).unwrap();
        assert_eq!(
            toml::from_str::<LayoutState>(&std::fs::read_to_string(&path).unwrap()).unwrap(),
            collapsed
        );
        assert_eq!(
            toml::from_str::<LayoutState>("").unwrap(),
            LayoutState::default()
        );
        // Old versions persisted selector_open. Ignore it on migration, and
        // never write it again; only real pane folds belong on disk.
        let old: LayoutState =
            toml::from_str("side_open = true\nselector_open = true\nexpanded_endpoints = []")
                .unwrap();
        assert!(old.side_open);
        assert!(!toml::to_string(&old).unwrap().contains("selector_open"));
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn peak_decay_and_normalized_track() {
        assert_eq!(peak_pixels(0.0), 0);
        assert_eq!(peak_pixels(1.0), SLIDER_SPAN);
        assert_eq!(peak_pixels(0.5), SLIDER_SPAN / 2);
        assert!((decay_peak(1.0, 0.0) - 0.8).abs() < 0.001);
        assert_eq!(decay_peak(0.001, 0.0), 0.0);
        assert_eq!(decay_peak(0.0, 0.75), 0.75);
    }
    #[test]
    fn rows_are_contiguous() {
        let mut rows = vec![];
        add(&mut rows, HEADER, Kind::Empty);
        add(&mut rows, MASTER, Kind::Empty);
        assert_eq!(rows[1].y, HEADER);
        assert_eq!(total(&rows), HEADER + MASTER);
    }
}
