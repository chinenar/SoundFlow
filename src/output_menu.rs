//! Native dark tray menus, anchored to the desktop work area rather than the mouse.
use crate::{mixer_theme::Theme, panel_ui, system_output};
use anyhow::{Context, Result, bail};
use std::{cell::RefCell, ptr::null};
use windows_sys::Win32::{
    Foundation::{HWND, POINT, RECT},
    Graphics::Gdi::*,
    UI::{
        Controls::*,
        Shell::{
            ABE_BOTTOM, ABE_LEFT, ABE_RIGHT, ABE_TOP, ABM_GETTASKBARPOS, APPBARDATA,
            SHAppBarMessage,
        },
        WindowsAndMessaging::*,
    },
};

const BASE_ID: u32 = 2000;
const GAP: i32 = 10;
const MENU_WIDTH: u32 = 372;
const ROW_HEIGHT: u32 = 38;

#[derive(Clone, Debug)]
enum Action {
    Endpoint(String, String),
    LinkOptions,
    AutoLink,
    AutoTarget(crate::mirror::Device),
    LinkCurrent(crate::mirror::Device),
    Link,
    Unlink,
    SetRole(bool, crate::mirror::Device),
    Swap,
    Level(u32),
    Playback,
    Recording,
    Monitor,
    Mixer,
    Settings,
    Quit,
    Option(usize),
    None,
}
#[derive(Clone)]
struct Row {
    label: String,
    checked: bool,
    action: Action,
    children: Vec<Row>,
    separator: bool,
}
impl Row {
    fn new(label: impl Into<String>, checked: bool, action: Action) -> Self {
        Self {
            label: label.into(),
            checked,
            action,
            children: Vec::new(),
            separator: false,
        }
    }
    fn separator() -> Self {
        Self {
            separator: true,
            ..Self::new("", false, Action::None)
        }
    }
}
thread_local! {
    static ROWS: RefCell<Vec<Row>> = const { RefCell::new(Vec::new()) };
    static MENU_THEME: std::cell::Cell<Theme> = std::cell::Cell::new(Theme::palette(0xd77800,false));
}
fn with_row<T>(data: usize, f: impl FnOnce(&Row) -> T) -> Option<T> {
    if data == 0 {
        return None;
    }
    ROWS.with(|rows| rows.borrow().get(data - 1).map(f))
}
pub unsafe fn measure(l: isize) -> bool {
    if l == 0 {
        return false;
    }
    let item = unsafe { &mut *(l as *mut MEASUREITEMSTRUCT) };
    if item.CtlType != ODT_MENU {
        return false;
    }
    with_row(item.itemData, |row| {
        item.itemWidth = MENU_WIDTH;
        item.itemHeight = if row.separator { 12 } else { ROW_HEIGHT };
    })
    .is_some()
}
unsafe fn fill(hdc: HDC, rect: &RECT, color: u32) {
    unsafe {
        let brush = CreateSolidBrush(color);
        if !brush.is_null() {
            FillRect(hdc, rect, brush);
            DeleteObject(brush as _);
        }
    }
}
pub unsafe fn draw(l: isize) -> bool {
    if l == 0 {
        return false;
    }
    let item = unsafe { &*(l as *const DRAWITEMSTRUCT) };
    if item.CtlType != ODT_MENU {
        return false;
    }
    with_row(item.itemData, |row| unsafe {
        let hdc = item.hDC;
        let t = MENU_THEME.with(std::cell::Cell::get);
        let r = item.rcItem;
        let selected = !row.separator && item.itemState & ODS_SELECTED != 0;
        fill(hdc, &r, t.bg);
        if row.separator {
            let y = (r.top + r.bottom) / 2;
            fill(
                hdc,
                &RECT {
                    left: r.left + 12,
                    right: r.right - 12,
                    top: y,
                    bottom: y + 1,
                },
                t.track,
            );
            return;
        }
        if selected {
            panel_ui::round(
                hdc,
                panel_ui::r(r.left + 4, r.top + 2, r.right - 4, r.bottom - 2),
                t.hover,
                8,
            );
        }
        let danger = matches!(row.action, Action::Quit);
        let color = if danger {
            t.red
        } else if item.itemState & (ODS_DISABLED | ODS_GRAYED) != 0 {
            t.muted
        } else {
            t.fg
        };
        let glyph = match &row.action {
            Action::Endpoint(_, name) => {
                if name.to_lowercase().contains("headphone")
                    || name.to_lowercase().contains("headset")
                {
                    0xe7f6
                } else if name.to_lowercase().contains("nvidia")
                    || name.to_lowercase().contains("display")
                {
                    0xe7f4
                } else {
                    0xe767
                }
            }
            Action::LinkOptions => 0xe9e9,
            Action::Link | Action::LinkCurrent(_) => 0xe71b,
            Action::AutoLink => 0xe895,
            Action::Unlink => 0xe8cd,
            Action::Playback => 0xe767,
            Action::Recording => 0xe720,
            Action::Monitor => 0xe7f6,
            Action::Mixer => 0xe9e9,
            Action::Settings => 0xe713,
            Action::Quit => 0xe7e8,
            Action::Option(_) => 0,
            _ => 0,
        };
        if glyph != 0 {
            panel_ui::icon(
                hdc,
                glyph,
                panel_ui::r(r.left + 9, r.top, r.left + 39, r.bottom),
                color,
                17,
            );
        }
        panel_ui::text(
            hdc,
            &row.label,
            panel_ui::r(r.left + 44, r.top, r.right - 33, r.bottom),
            color,
            14,
            if row.checked { 600 } else { 400 },
            DT_LEFT,
        );
        if row.checked {
            panel_ui::icon(
                hdc,
                0xe73e,
                panel_ui::r(r.right - 32, r.top, r.right - 8, r.bottom),
                t.accent,
                15,
            );
        }
    })
    .is_some()
}

// Work areas omit an auto-hidden taskbar. Reserve its full appbar rectangle
// anyway, so a menu never covers it when the user has just opened the tray.
fn reserve_bar(mut work: RECT, monitor: RECT, bar: RECT, edge: u32) -> RECT {
    let w = bar.right - bar.left;
    let h = bar.bottom - bar.top;
    if w <= 0 || h <= 0 {
        return work;
    }
    match edge {
        ABE_BOTTOM
            if bar.right > monitor.left
                && bar.left < monitor.right
                && bar.top < monitor.bottom + h
                && bar.bottom >= monitor.bottom - h =>
        {
            work.bottom = work.bottom.min(monitor.bottom - h);
        }
        ABE_TOP
            if bar.right > monitor.left
                && bar.left < monitor.right
                && bar.top <= monitor.top + h
                && bar.bottom > monitor.top - h =>
        {
            work.top = work.top.max(monitor.top + h);
        }
        ABE_LEFT
            if bar.bottom > monitor.top
                && bar.top < monitor.bottom
                && bar.left <= monitor.left + w
                && bar.right > monitor.left - w =>
        {
            work.left = work.left.max(monitor.left + w);
        }
        ABE_RIGHT
            if bar.bottom > monitor.top
                && bar.top < monitor.bottom
                && bar.left < monitor.right + w
                && bar.right >= monitor.right - w =>
        {
            work.right = work.right.min(monitor.right - w);
        }
        _ => {}
    }
    work
}
unsafe fn taskbar_work_area(
    info: &MONITORINFO,
    mon: windows_sys::Win32::Graphics::Gdi::HMONITOR,
) -> RECT {
    unsafe {
        let mut work = info.rcWork;
        let mut bar: APPBARDATA = std::mem::zeroed();
        bar.cbSize = std::mem::size_of::<APPBARDATA>() as u32;
        let main_class: Vec<u16> = "Shell_TrayWnd".encode_utf16().chain(Some(0)).collect();
        bar.hWnd = FindWindowW(main_class.as_ptr(), null());
        if !bar.hWnd.is_null()
            && MonitorFromWindow(bar.hWnd, MONITOR_DEFAULTTONEAREST) == mon
            && SHAppBarMessage(ABM_GETTASKBARPOS, &mut bar) != 0
        {
            work = reserve_bar(work, info.rcMonitor, bar.rc, bar.uEdge);
        }
        let secondary: Vec<u16> = "Shell_SecondaryTrayWnd"
            .encode_utf16()
            .chain(Some(0))
            .collect();
        let mut hwnd = std::ptr::null_mut();
        loop {
            hwnd = FindWindowExW(std::ptr::null_mut(), hwnd, secondary.as_ptr(), null());
            if hwnd.is_null() {
                break;
            }
            if MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) != mon {
                continue;
            }
            let mut r: RECT = std::mem::zeroed();
            if GetWindowRect(hwnd, &mut r) == 0 {
                continue;
            }
            let edge = if r.right - r.left >= r.bottom - r.top {
                if (r.top + r.bottom) / 2 >= (info.rcMonitor.top + info.rcMonitor.bottom) / 2 {
                    ABE_BOTTOM
                } else {
                    ABE_TOP
                }
            } else if (r.left + r.right) / 2 >= (info.rcMonitor.left + info.rcMonitor.right) / 2 {
                ABE_RIGHT
            } else {
                ABE_LEFT
            };
            work = reserve_bar(work, info.rcMonitor, r, edge);
        }
        work
    }
}
// Anchor to the tray's monitor and keep the menu inside the work area.
// In auto-hide mode the icon's top edge provides the extra exclusion.
fn placement(work: RECT, monitor: RECT, icon: RECT) -> (i32, i32, u32) {
    let center_x = icon.left + (icon.right - icon.left) / 2;
    let center_y = icon.top + (icon.bottom - icon.top) / 2;
    let x = center_x.clamp(work.left + GAP, (work.right - GAP).max(work.left + GAP));
    let flags = TPM_RETURNCMD | TPM_CENTERALIGN | TPM_RIGHTBUTTON | TPM_WORKAREA | TPM_NOANIMATION;
    if work.top > monitor.top && center_y <= work.top {
        (x, work.top + GAP, flags | TPM_TOPALIGN)
    } else {
        let boundary = if center_y > work.bottom || work.bottom < monitor.bottom {
            work.bottom
        } else if icon.top >= work.bottom - 64 {
            work.bottom.min(icon.top)
        } else {
            work.bottom
        };
        (
            x,
            (boundary - GAP).max(work.top + GAP),
            flags | TPM_BOTTOMALIGN,
        )
    }
}
pub(crate) unsafe fn anchor(rect: Option<tray_icon::Rect>) -> (i32, i32, u32) {
    unsafe {
        let mut point = POINT { x: 0, y: 0 };
        GetCursorPos(&mut point);
        let icon = rect
            .filter(|r| r.size.width > 0 && r.size.height > 0)
            .map(|r| RECT {
                left: r.position.x.round() as i32,
                top: r.position.y.round() as i32,
                right: r.position.x.round() as i32 + r.size.width as i32,
                bottom: r.position.y.round() as i32 + r.size.height as i32,
            })
            .unwrap_or(RECT {
                left: point.x,
                right: point.x + 1,
                top: point.y,
                bottom: point.y + 1,
            });
        let center = POINT {
            x: icon.left + (icon.right - icon.left) / 2,
            y: icon.top + (icon.bottom - icon.top) / 2,
        };
        let mon = MonitorFromPoint(center, MONITOR_DEFAULTTONEAREST);
        let mut info: MONITORINFO = std::mem::zeroed();
        info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        if GetMonitorInfoW(mon, &mut info) != 0 {
            placement(taskbar_work_area(&info, mon), info.rcMonitor, icon)
        } else {
            (
                point.x,
                point.y - GAP,
                TPM_RETURNCMD | TPM_BOTTOMALIGN | TPM_CENTERALIGN | TPM_RIGHTBUTTON,
            )
        }
    }
}
struct Menu(HMENU);
impl Drop for Menu {
    fn drop(&mut self) {
        unsafe {
            DestroyMenu(self.0);
        }
    }
}
unsafe fn build(rows: &[Row], brush: HBRUSH) -> Result<Menu> {
    unsafe {
        let handle = CreatePopupMenu();
        if handle.is_null() {
            bail!("CreatePopupMenu failed");
        }
        let menu = Menu(handle);
        let info = MENUINFO {
            cbSize: std::mem::size_of::<MENUINFO>() as u32,
            fMask: MIM_BACKGROUND,
            hbrBack: brush,
            ..std::mem::zeroed()
        };
        SetMenuInfo(menu.0, &info);
        for (index, row) in rows.iter().enumerate() {
            let data = ROWS.with(|all| {
                let mut all = all.borrow_mut();
                all.push(row.clone());
                all.len()
            });
            let child = if row.children.is_empty() {
                None
            } else {
                Some(build(&row.children, brush)?)
            };
            let mut text: Vec<u16> = row.label.encode_utf16().chain(Some(0)).collect();
            let item = MENUITEMINFOW {
                cbSize: std::mem::size_of::<MENUITEMINFOW>() as u32,
                fMask: MIIM_FTYPE
                    | MIIM_ID
                    | MIIM_DATA
                    | MIIM_STRING
                    | MIIM_STATE
                    | if child.is_some() { MIIM_SUBMENU } else { 0 },
                fType: MFT_OWNERDRAW,
                fState: if row.separator || (matches!(row.action, Action::None) && child.is_none())
                {
                    MFS_DISABLED
                } else {
                    MFS_ENABLED
                },
                wID: BASE_ID + (data as u32) - 1,
                dwItemData: data,
                dwTypeData: text.as_mut_ptr(),
                cch: (text.len() - 1) as u32,
                hSubMenu: child
                    .as_ref()
                    .map(|menu| menu.0)
                    .unwrap_or(std::ptr::null_mut()),
                ..std::mem::zeroed()
            };
            if InsertMenuItemW(menu.0, index as u32, 1, &item) == 0 {
                bail!("Could not add native menu row");
            }
            if let Some(child) = child {
                std::mem::forget(child);
            } // parent now owns submenu
        }
        Ok(menu)
    }
}
fn show_rows(owner: HWND, rect: Option<tray_icon::Rect>, rows: &[Row]) -> Result<Action> {
    let (x, y, flags) = unsafe { anchor(rect) };
    show_rows_at(owner, x, y, flags, rows)
}
fn show_rows_at(owner: HWND, x: i32, y: i32, flags: u32, rows: &[Row]) -> Result<Action> {
    ROWS.with(|all| all.borrow_mut().clear());
    unsafe {
        let theme = Theme::current();
        MENU_THEME.with(|t| t.set(theme));
        let brush = CreateSolidBrush(theme.bg);
        let result = (|| {
            let menu = build(rows, brush)?;
            SetForegroundWindow(owner);
            let chosen = TrackPopupMenu(menu.0, flags, x, y, 0, owner, null());
            PostMessageW(owner, WM_NULL, 0, 0);
            drop(menu);
            Ok(if chosen >= BASE_ID as i32 {
                with_row(chosen as usize - BASE_ID as usize + 1, |row| {
                    row.action.clone()
                })
                .unwrap_or(Action::None)
            } else {
                Action::None
            })
        })();
        DeleteObject(brush as _);
        ROWS.with(|all| all.borrow_mut().clear());
        result
    }
}
fn sound_tab(recording: bool) -> Result<()> {
    // Classic Sound control panel: explicit Playback (0) / Recording (1) page.
    let exe = std::env::var_os("SystemRoot")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from(r"C:\Windows"))
        .join(r"System32\rundll32.exe");
    std::process::Command::new(exe)
        .args([
            "shell32.dll,Control_RunDLL",
            if recording {
                "mmsys.cpl,,1"
            } else {
                "mmsys.cpl,,0"
            },
        ])
        .spawn()
        .context("opening Windows Sound control panel")?;
    Ok(())
}
pub fn choose_option(
    owner: HWND,
    labels: &[String],
    selected: usize,
    point: POINT,
) -> Result<Option<usize>> {
    let rows: Vec<_> = labels
        .iter()
        .enumerate()
        .map(|(i, v)| Row::new(v.clone(), i == selected, Action::Option(i)))
        .collect();
    match show_rows_at(
        owner,
        point.x,
        point.y,
        TPM_RETURNCMD | TPM_LEFTALIGN | TPM_TOPALIGN | TPM_WORKAREA,
        &rows,
    )? {
        Action::Option(i) => Ok(Some(i)),
        _ => Ok(None),
    }
}
fn device_label(e: &system_output::Endpoint, devices: &[system_output::Endpoint]) -> String {
    if devices.iter().filter(|item| item.name == e.name).count() > 1 {
        let id = e.id.trim_end_matches('}');
        let tail = id.get(id.len().saturating_sub(6)..).unwrap_or(id);
        format!("[{tail}] {}", e.name)
    } else {
        e.name.clone()
    }
}

fn role_menu(
    primary: bool,
    pair: &crate::mirror::Pair,
    devices: &[system_output::Endpoint],
    locked: bool,
) -> Row {
    let (label, chosen, other) = if primary {
        ("Primary", &pair.primary, &pair.secondary)
    } else {
        ("Secondary", &pair.secondary, &pair.primary)
    };
    let name = match chosen {
        None => "Choose device".to_owned(),
        Some(d) => devices
            .iter()
            .find(|e| e.id == d.id)
            .map(|e| device_label(e, devices))
            .unwrap_or_else(|| format!("Offline · {}", d.name)),
    };
    let mut row = Row::new(format!("{label} · {name}"), false, Action::None);
    if !locked {
        row.children = devices
            .iter()
            .map(|e| {
                let checked = chosen.as_ref().is_some_and(|d| d.id == e.id);
                let action = if !pair.auto_link && other.as_ref().is_some_and(|d| d.id == e.id) {
                    Action::None
                } else {
                    Action::SetRole(primary, e.into())
                };
                let mut name = device_label(e, devices);
                if e.selected {
                    name = format!("Default · {name}");
                }
                Row::new(name, checked, action)
            })
            .collect();
    }
    row
}

fn link_rows(
    pair: &crate::mirror::Pair,
    devices: &[system_output::Endpoint],
    link: &crate::mirror::Link,
) -> Vec<Row> {
    let active = link.active();
    let ready = pair.ready(devices);
    let mut options = Row::new("Audio Mirroring", false, Action::LinkOptions);
    let mut level = Row::new(
        format!("Secondary volume · {}%", pair.volume),
        false,
        Action::None,
    );
    level.children = [100, 90, 80, 75, 70, 60, 50, 40, 30, 25, 20, 10, 0]
        .into_iter()
        .map(|n| Row::new(format!("{n}%"), pair.volume == n, Action::Level(n)))
        .collect();
    let current = devices.iter().find(|d| d.selected);
    let mut auto = Row::new("Auto Link Device", pair.auto_link, Action::AutoLink);
    if pair.secondary.is_none() && !pair.auto_link {
        // The first selection pins a secondary even when it is today's default.
        auto.children = devices
            .iter()
            .map(|d| {
                Row::new(
                    format!("To · {}", device_label(d, devices)),
                    false,
                    Action::AutoTarget(d.into()),
                )
            })
            .collect();
        if auto.children.is_empty() {
            auto.action = Action::None;
        }
    }
    let primary = if pair.auto_link {
        let name = current
            .map(|e| device_label(e, devices))
            .unwrap_or_else(|| "No output".into());
        Row::new(
            format!("Follow SoundFlow Output · {name}"),
            false,
            Action::None,
        )
    } else {
        role_menu(true, pair, devices, active)
    };
    options.children = vec![
        primary,
        role_menu(false, pair, devices, active),
        level,
        Row::separator(),
        auto,
    ];
    if pair.auto_link {
        let label = if link.status().is_empty() {
            "Auto · Unavailable"
        } else {
            link.status()
        };
        let stop = Row::new(format!("Unlink · {label}"), false, Action::Unlink);
        options.children.push(stop.clone());
        return vec![stop, options];
    }
    if let Some(primary) = current
        && let Some(secondary) = &pair.secondary
        && primary.id != secondary.id
        && devices.iter().any(|d| d.id == secondary.id)
        && pair.primary.as_ref().is_none_or(|d| d.id != primary.id)
    {
        options.children.push(Row::new(
            "Link current output",
            false,
            Action::LinkCurrent(primary.into()),
        ));
    }
    if !active && pair.primary.is_some() && pair.secondary.is_some() {
        options
            .children
            .push(Row::new("Swap primary and secondary", false, Action::Swap));
    }
    let mut result = vec![];
    if active || ready {
        let toggle = if active {
            Row::new(format!("Unlink · {}", link.status()), false, Action::Unlink)
        } else {
            Row::new("Link devices", false, Action::Link)
        };
        options.children.push(Row::separator());
        options.children.push(toggle.clone());
        result.push(toggle);
    } else {
        options.children.push(Row::new(
            if pair.primary.is_some() && pair.secondary.is_some() {
                "Reconnect both devices to link"
            } else {
                "Choose both devices to link"
            },
            false,
            Action::None,
        ));
    }
    if !active && !link.status().is_empty() {
        options.label = format!("Audio Mirroring · {}", link.status());
    }
    result.push(options);
    result
}

fn save_pair(config: &mut crate::config::Config, next: crate::mirror::Pair) -> Result<()> {
    let old = std::mem::replace(&mut config.link, next);
    if let Err(e) = config.save() {
        config.link = old;
        return Err(e);
    }
    Ok(())
}

fn manual_pair(
    mut pair: crate::mirror::Pair,
    last: Option<crate::mirror::Device>,
) -> crate::mirror::Pair {
    pair.auto_link = false;
    pair.primary = last.or(pair.primary).filter(|d| {
        pair.secondary
            .as_ref()
            .is_none_or(|s| !s.id.eq_ignore_ascii_case(&d.id))
    });
    pair
}
fn enable_auto(
    config: &mut crate::config::Config,
    link: &mut crate::mirror::Link,
    mut pair: crate::mirror::Pair,
) -> Result<()> {
    pair.auto_link = true;
    save_pair(config, pair)?;
    if let Err(e) = link.start(&config.link) {
        config.link.auto_link = false;
        config.save()?;
        return Err(e);
    }
    Ok(())
}
pub fn show(
    owner: HWND,
    rect: Option<tray_icon::Rect>,
    config: &mut crate::config::Config,
    link: &mut crate::mirror::Link,
) -> Result<()> {
    let endpoints = system_output::list()?;
    let mut pair = config.link.clone();
    pair.volume = pair.volume.min(100);
    if !pair.auto_link && pair.primary.is_none() {
        pair.primary = endpoints
            .iter()
            .find(|e| e.selected && pair.secondary.as_ref().is_none_or(|s| s.id != e.id))
            .map(Into::into);
    }
    let mut rows: Vec<Row> = endpoints
        .iter()
        .map(|e| {
            Row::new(
                device_label(e, &endpoints),
                e.selected,
                Action::Endpoint(e.id.clone(), e.name.clone()),
            )
        })
        .collect();
    if rows.is_empty() {
        rows.push(Row::new("No playback devices", false, Action::None));
    }
    rows.push(Row::separator());
    rows.extend(link_rows(&pair, &endpoints, link));
    rows.extend([
        Row::separator(),
        Row::new("Playback devices", false, Action::Playback),
        Row::new("Recording devices", false, Action::Recording),
        Row::separator(),
        Row::new("Volume Mixer", false, Action::Mixer),
        Row::new("Monitor", false, Action::Monitor),
        Row::new("Settings", false, Action::Settings),
        Row::separator(),
        Row::new("Quit", false, Action::Quit),
    ]);
    match show_rows(owner, rect, &rows)? {
        Action::Endpoint(id, name) => {
            system_output::set_default(&id)?;
            link.output_changed();
            crate::log(&format!("System playback changed to {name}"));
        }
        Action::Link => {
            save_pair(config, pair)?;
            link.start(&config.link)?;
        }
        Action::LinkCurrent(current) => {
            pair.primary = Some(current);
            save_pair(config, pair)?;
            link.start(&config.link)?;
        }
        Action::AutoTarget(secondary) => {
            pair.secondary = Some(secondary);
            enable_auto(config, link, pair)?;
        }
        Action::AutoLink if !pair.auto_link => enable_auto(config, link, pair)?,
        Action::AutoLink | Action::Unlink => {
            let last = link.last_auto_primary();
            link.stop();
            if pair.auto_link {
                // Unlink immediately, even when the preferences file cannot be written.
                config.link = manual_pair(pair, last);
                config.save()?;
            }
        }
        Action::Level(level) => {
            pair.volume = level;
            save_pair(config, pair)?;
            link.volume(level);
        }
        Action::SetRole(primary, device) => {
            if primary {
                pair.primary = Some(device);
            } else {
                pair.secondary = Some(device);
            }
            if pair.auto_link {
                enable_auto(config, link, pair)?;
            } else {
                save_pair(config, pair)?;
                link.stop();
            }
        }
        Action::Swap => {
            std::mem::swap(&mut pair.primary, &mut pair.secondary);
            save_pair(config, pair)?;
            link.stop();
        }
        Action::Playback => sound_tab(false)?,
        Action::Recording => sound_tab(true)?,
        Action::Mixer => unsafe {
            PostMessageW(owner, crate::popup::MONITOR_MENU_MESSAGE, 0, 0);
        },
        Action::Monitor => unsafe {
            PostMessageW(owner, crate::popup::SHOW_MESSAGE, 0, 0);
        },
        Action::Settings => unsafe {
            PostMessageW(owner, crate::popup::SETTINGS_MESSAGE, 0, 0);
        },
        Action::Quit => unsafe {
            PostQuitMessage(0);
        },
        _ => {}
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn link_choices_use_ids_and_never_offer_a_feedback_loop() {
        let devices = ["one", "two"].map(|id| system_output::Endpoint {
            id: id.into(),
            name: "Display".into(),
            selected: id == "one",
        });
        let mut pair = crate::mirror::Pair {
            primary: Some((&devices[0]).into()),
            ..Default::default()
        };
        let link = crate::mirror::Link::default();
        let rows = link_rows(&pair, &devices, &link);
        assert_eq!(rows.len(), 1);
        let targets = &rows[0].children[1].children;
        assert!(matches!(targets[0].action, Action::None));
        assert!(matches!(targets[1].action, Action::SetRole(false, _)));
        assert_ne!(
            device_label(&devices[0], &devices),
            device_label(&devices[1], &devices)
        );
        pair.secondary = Some((&devices[1]).into());
        assert!(matches!(
            link_rows(&pair, &devices, &link)[0].action,
            Action::Link
        ));
        assert_eq!(link_rows(&pair, &devices[1..], &link).len(), 1);
    }
    #[test]
    fn auto_off_remembers_last_real_primary_and_only_offers_manual_changes() {
        let devices = ["usb", "bt", "hdmi"].map(|id| system_output::Endpoint {
            id: id.into(),
            name: id.into(),
            selected: id == "bt",
        });
        let pair = crate::mirror::Pair {
            primary: Some((&devices[0]).into()),
            secondary: Some((&devices[2]).into()),
            volume: 60,
            auto_link: true,
        };
        let link = crate::mirror::Link::default();
        let rows = link_rows(&pair, &devices, &link);
        let auto = &rows.last().unwrap().children;
        assert!(
            auto.iter()
                .any(|r| r.checked && matches!(r.action, Action::AutoLink))
        );
        assert!(auto[0].children.is_empty());
        assert!(auto[0].label.contains("bt"));
        assert!(
            !auto
                .iter()
                .any(|r| matches!(r.action, Action::Swap | Action::LinkCurrent(_)))
        );
        let manual = manual_pair(pair, Some((&devices[0]).into()));
        assert!(!manual.auto_link);
        assert_eq!(manual.primary.as_ref().unwrap().id, "usb");
        let rows = link_rows(&manual, &devices, &link);
        assert!(
            rows.last()
                .unwrap()
                .children
                .iter()
                .any(|r| matches!(&r.action,Action::LinkCurrent(d) if d.id=="bt"))
        );
        assert_eq!(manual.secondary.as_ref().unwrap().id, "hdmi");
    }
    fn r(left: i32, top: i32, right: i32, bottom: i32) -> RECT {
        RECT {
            left,
            top,
            right,
            bottom,
        }
    }
    #[test]
    fn above_bottom_taskbar_even_when_icon_is_inside_it() {
        let (x, y, f) = placement(
            r(0, 0, 1920, 1032),
            r(0, 0, 1920, 1080),
            r(1740, 1040, 1770, 1070),
        );
        assert_eq!((x, y), (1755, 1022));
        assert_ne!(f & TPM_BOTTOMALIGN, 0);
    }
    #[test]
    fn secondary_monitor_and_autohide_are_supported() {
        let (_, y, _) = placement(
            r(-1920, 0, 0, 1080),
            r(-1920, 0, 0, 1080),
            r(-120, 1040, -90, 1070),
        );
        assert_eq!(y, 1030);
    }
    #[test]
    fn auto_hidden_taskbar_reserves_full_height() {
        let monitor = r(0, 0, 1920, 1080);
        let work = reserve_bar(monitor, monitor, r(0, 1010, 1920, 1080), ABE_BOTTOM);
        let (_, y, _) = placement(work, monitor, r(1700, 1050, 1730, 1080));
        assert_eq!(y, 1000);
        let hidden = reserve_bar(monitor, monitor, r(0, 1078, 1920, 1148), ABE_BOTTOM);
        assert_eq!(hidden.bottom, 1010);
    }
    #[test]
    fn top_taskbar_uses_top_work_area() {
        let (_, y, f) = placement(
            r(0, 48, 1920, 1080),
            r(0, 0, 1920, 1080),
            r(1700, 4, 1730, 35),
        );
        assert_eq!(y, 58);
        assert_eq!(f & TPM_BOTTOMALIGN, 0);
    }
}
