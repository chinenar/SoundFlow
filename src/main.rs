#![windows_subsystem = "windows"]

mod app_route;
mod audio;
mod cli;
mod config;
mod dsp;
mod latency;
mod mic_levels;
mod mirror;
mod mixer_audio;
mod mixer_icons;
mod mixer_theme;
mod mixer_ui;
mod mouse_wheel;
#[cfg(feature = "noise-cancellation")]
mod noise_cancellation;
mod number_edit;
mod output_menu;
mod panel_ui;
mod popup;
mod preferences;
mod startup;
mod system_output;
mod tray_status;

use anyhow::{Context, Result, bail};
use clap::Parser;
use cli::{Cli, Command};
use std::{
    io::{Seek, SeekFrom, Write},
    ptr::null_mut,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU32, Ordering},
    },
    time::Duration,
};
use tray_icon::{
    Icon, MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent,
    menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu},
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE},
    System::Threading::{CreateMutexW, GetCurrentThreadId},
    UI::WindowsAndMessaging::*,
};

const MENU_MESSAGE: u32 = WM_APP + 1;
const AUDIO_ERROR_MESSAGE: u32 = WM_APP + 2;
const TRAY_CLICK_MESSAGE: u32 = WM_APP + 3;
const TRAY_RIGHT_MESSAGE: u32 = WM_APP + 4;
static LOG_ENABLED: AtomicBool = AtomicBool::new(false);

fn log(message: &str) {
    if !LOG_ENABLED.load(Ordering::Relaxed) {
        return;
    }
    const MAX_BYTES: usize = 1024 * 1024;
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    static STARTED: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    let Ok(_guard) = LOCK.lock() else { return };
    let path = std::env::var_os("LOCALAPPDATA")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("SoundFlow");
    let _ = std::fs::create_dir_all(&path);
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(path.join("monitor.log"))
    {
        let elapsed = STARTED
            .get_or_init(std::time::Instant::now)
            .elapsed()
            .as_secs_f32();
        let mut line = format!("[{} +{elapsed:.3}s] {message}", std::process::id());
        let mut end = line.len().min(MAX_BYTES - 1);
        while !line.is_char_boundary(end) {
            end -= 1;
        }
        line.truncate(end);
        line.push('\n');
        let Ok(metadata) = file.metadata() else {
            return;
        };
        if metadata.len().saturating_add(line.len() as u64) > MAX_BYTES as u64
            && file.set_len(0).is_err()
        {
            return;
        }
        if file.seek(SeekFrom::End(0)).is_ok() {
            let _ = file.write_all(line.as_bytes());
        }
    }
}

struct Instance(HANDLE);
impl Drop for Instance {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0);
        }
    }
}

fn main() {
    // Borrow the launching terminal for CLI help and output.
    // At login there is no parent console, so SoundFlow stays windowless.
    unsafe {
        windows_sys::Win32::System::Console::AttachConsole(
            windows_sys::Win32::System::Console::ATTACH_PARENT_PROCESS,
        );
    }
    if let Err(error) = run(Cli::parse()) {
        eprintln!("soundflow: {error:#}");
        log(&format!("SoundFlow failed: {error:#}"));
        std::process::exit(1);
    }
}

fn run(cli: Cli) -> Result<()> {
    if let Some(Command::Startup { remove }) = cli.command {
        if remove {
            println!("removed startup entry ({})", startup::uninstall()?);
        } else {
            let exe = std::env::current_exe().context("finding the SoundFlow executable")?;
            println!(
                "registered SoundFlow at login ({})",
                startup::install(&exe)?
            );
            println!("takes effect at your next login");
        }
        return Ok(());
    }
    if cli.latency_probe {
        return audio::probe_latency();
    }
    if cli.monitor_output_report {
        return audio::report_output();
    }
    if cli.tray_status {
        println!(
            "{}",
            tray_status::format_status(
                false,
                None,
                &system_output::default_name().unwrap_or_else(|_| "No playback device".into())
            )
        );
        return Ok(());
    }
    if cli.mixer_report || cli.verify_mixer {
        return mixer_audio::report(cli.verify_mixer);
    }
    if cli.verify_system_output {
        system_output::verify_unchanged()?;
        println!("Playback policy verified; current endpoints unchanged");
        return Ok(());
    }
    if cli.system_output_list {
        for device in system_output::list()? {
            println!(
                "{} {} | {}",
                if device.selected { "*" } else { " " },
                device.name,
                device.id
            );
        }
        return Ok(());
    }
    if cli.list_devices {
        let (inputs, outputs) = audio::device_names();
        for name in inputs {
            println!("Input: {name}");
        }
        for name in outputs {
            println!("Output: {name}");
        }
        return Ok(());
    }
    if cli.quit {
        popup::request_quit();
        return Ok(());
    }
    let recovery_test = cli.reconnect_test;
    let smoke_test = recovery_test || cli.smoke_test;
    let name: Vec<u16> = "Local\\SoundFlow.AudioMonitor\0".encode_utf16().collect();
    let handle = unsafe { CreateMutexW(null_mut(), 0, name.as_ptr()) };
    if handle.is_null() {
        return Err(std::io::Error::last_os_error().into());
    }
    let existing = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
    let _instance = Instance(handle);
    if existing {
        if !cli.tray && !smoke_test {
            popup::show_existing(cli.output_menu, cli.monitor_menu, cli.settings);
            return Ok(());
        }
        bail!("SoundFlow is already running");
    }
    LOG_ENABLED.store(cli.log, Ordering::Relaxed);
    // Keep the UI apartment initialized throughout the life of all its COM objects.
    let _ui_com = system_output::Com::new()?;

    // Create this thread's message queue before any callbacks can post to it.
    let thread_id = unsafe { GetCurrentThreadId() };
    let mut message: MSG = unsafe { std::mem::zeroed() };
    unsafe {
        PeekMessageW(&mut message, null_mut(), 0, 0, PM_NOREMOVE);
    }
    let (menu_tx, menu_rx) = std::sync::mpsc::channel();
    let test_menu_tx = menu_tx.clone();
    MenuEvent::set_event_handler(Some(move |event| {
        let _ = menu_tx.send(event);
        unsafe {
            PostThreadMessageW(thread_id, MENU_MESSAGE, 0, 0);
        }
    }));
    TrayIconEvent::set_event_handler(Some(move |event| {
        mouse_wheel::observe(&event);
        if let TrayIconEvent::Click {
            button,
            button_state: MouseButtonState::Up,
            ..
        } = event
        {
            let message = match button {
                MouseButton::Left => TRAY_CLICK_MESSAGE,
                MouseButton::Right => TRAY_RIGHT_MESSAGE,
                _ => return,
            };
            unsafe {
                PostThreadMessageW(thread_id, message, 0, 0);
            }
        }
    }));
    let (error_tx, error_rx) = std::sync::mpsc::channel();
    let on_event: Arc<dyn Fn(audio::Event) + Send + Sync> = Arc::new(move |error| {
        let _ = error_tx.send(error);
        unsafe {
            PostThreadMessageW(thread_id, AUDIO_ERROR_MESSAGE, 0, 0);
        }
    });

    let mut loaded = !smoke_test;
    let mut config = if smoke_test {
        config::Config {
            delay_ms: 375,
            volume_percent: 137,
            ..config::Config::default()
        }
    } else {
        config::Config::load().unwrap_or_else(|error| {
            loaded = false;
            log(&format!(
                "Could not load settings; using defaults: {error:#}"
            ));
            config::Config::default()
        })
    };
    if !smoke_test {
        config.volume_percent = config.volume_percent.min(200);
        config.delay_ms = config.delay_ms.min(200);
    }
    let mut levels = mic_levels::Levels::default();
    if !smoke_test
        && levels.sync(
            &mut config,
            &system_output::list_inputs().unwrap_or_default(),
        )
        && loaded
        && let Err(e) = config.save()
    {
        log(&format!("Could not migrate monitor volume: {e:#}"));
    }
    let initial_preferences = preferences::Preferences::load();
    let selection = Arc::new(Mutex::new(audio::Selection {
        input: config.fixed_mic(),
        output: config.output_choice(),
        mode: initial_preferences.latency,
    }));
    let monitoring = Arc::new(AtomicBool::new(smoke_test));
    let mut state = dsp::MonitorState::new();
    state.enabled = false;
    state.volume_percent = config.volume_percent;
    log(&format!(
        "Settings: delay={} ms, volume={}%",
        config.delay_ms, config.volume_percent
    ));
    if smoke_test {
        state.enabled = false;
    }
    let delay_ms = Arc::new(AtomicU32::new(config.delay_ms));
    let _audio = audio::Controller::start(
        delay_ms.clone(),
        on_event,
        recovery_test,
        monitoring.clone(),
        selection.clone(),
    )?;
    let mut hotkeys = preferences::Hotkeys::new(initial_preferences);
    mixer_theme::set_mode(hotkeys.prefs.theme);
    let mut popup = popup::Popup::new()?;
    let mut counters: Option<Arc<audio::Counters>> = None;
    let mut monitor_output: Option<String> = None;
    let mut connections = 0;
    let menu = Menu::new();
    let enabled = CheckMenuItem::new("Monitoring", true, state.enabled, None);
    let open = MenuItem::new("Mic monitor controls", true, None);
    let delay_menu = Submenu::new("Delay", true);
    let delay_items: Vec<_> = dsp::DELAY_PRESETS
        .iter()
        .map(|&ms| {
            (
                ms,
                CheckMenuItem::new(
                    format!("{ms} ms"),
                    true,
                    ms == delay_ms.load(Ordering::Relaxed),
                    None,
                ),
            )
        })
        .collect();
    for (_, item) in &delay_items {
        delay_menu.append(item)?;
    }
    let volume_menu = Submenu::new("Volume", true);
    let volume_items: Vec<_> = dsp::VOLUME_PRESETS
        .iter()
        .map(|&percent| {
            (
                percent,
                CheckMenuItem::new(
                    format!("{percent}%"),
                    true,
                    percent == state.volume_percent,
                    None,
                ),
            )
        })
        .collect();
    for (_, item) in &volume_items {
        volume_menu.append(item)?;
    }
    if smoke_test
        && delay_items
            .iter()
            .chain(&volume_items)
            .any(|(_, item)| item.is_checked())
    {
        bail!("Smoke test: custom settings incorrectly checked a preset");
    }
    let quit = MenuItem::new("Quit", true, None);
    menu.append_items(&[
        &open,
        &enabled,
        &delay_menu,
        &volume_menu,
        &PredefinedMenuItem::separator(),
        &quit,
    ])?;
    let icon_image =
        image::load_from_memory(include_bytes!("../assets/sidetone.png"))?.into_rgba8();
    let (width, height) = icon_image.dimensions();
    let icon = Icon::from_rgba(icon_image.into_raw(), width, height)?;
    let tray = TrayIconBuilder::new()
        .with_icon(icon)
        .with_guid(mouse_wheel::TRAY_GUID)
        .with_menu(Box::new(menu))
        .with_menu_on_left_click(false)
        .with_menu_on_right_click(false)
        .with_tooltip("SoundFlow")
        .build()?;
    let mut wheel = mouse_wheel::TrayWheel::new(popup.hwnd(), &tray);
    mouse_wheel::set_mixer(hotkeys.prefs.wheel_mixer);
    if !smoke_test {
        if let Err(e) = wheel.configure(hotkeys.prefs.wheel_tray) {
            log(&format!("Tray wheel unavailable: {e}"));
        }
    }
    let mut tray_status = tray_status::Status::new();
    let mut link = mirror::Link::default();
    if !smoke_test
        && config.link.auto_link
        && let Err(e) = link.start(&config.link)
    {
        log(&format!("Could not start Auto Link: {e:#}"));
    }
    // A low-frequency timer reads only the default endpoint; no mixer/session
    // enumeration or audio capture runs for this tooltip.
    let tooltip_timer = if smoke_test {
        0
    } else {
        unsafe { SetTimer(null_mut(), 0, 2000, None) }
    };
    enabled.set_checked(state.enabled);
    tray_status.refresh(
        &tray,
        state.enabled,
        monitor_output.as_deref(),
        link.status(),
        true,
    );
    if !smoke_test && !cli.tray {
        if cli.settings {
            popup.show_settings(&hotkeys.prefs, &hotkeys.status());
        } else if cli.output_menu {
            popup.system_output_menu(tray.rect(), &mut config, &mut link);
        } else if cli.monitor_menu {
            // Use the same queued action as an existing instance.
            unsafe {
                PostThreadMessageW(thread_id, TRAY_RIGHT_MESSAGE, 0, 0);
            }
        } else {
            popup.show(&selection.lock().unwrap());
            popup.update(&state, None);
        }
    }
    log(if smoke_test {
        "Muted tray/audio smoke test started"
    } else {
        "SoundFlow tray started"
    });
    if smoke_test {
        let test_presets: Vec<_> = [(0, 0), (200, 100), (100, 200)]
            .iter()
            .map(|(ms, percent)| {
                (
                    delay_items
                        .iter()
                        .find(|(preset, _)| preset == ms)
                        .unwrap()
                        .1
                        .id()
                        .clone(),
                    volume_items
                        .iter()
                        .find(|(preset, _)| preset == percent)
                        .unwrap()
                        .1
                        .id()
                        .clone(),
                )
            })
            .collect();
        std::thread::spawn(move || {
            if recovery_test {
                std::thread::sleep(Duration::from_secs(25));
            } else {
                // Exercise the same menu handler as real clicks, including both extremes.
                for (delay, volume) in test_presets {
                    std::thread::sleep(Duration::from_secs(3));
                    let _ = test_menu_tx.send(MenuEvent { id: delay });
                    let _ = test_menu_tx.send(MenuEvent { id: volume });
                    unsafe {
                        PostThreadMessageW(thread_id, MENU_MESSAGE, 0, 0);
                    }
                }
                std::thread::sleep(Duration::from_secs(3));
            }
            unsafe {
                PostThreadMessageW(thread_id, WM_QUIT, 0, 0);
            }
        });
    }
    let mut loop_error = None;
    loop {
        let result = unsafe { GetMessageW(&mut message, null_mut(), 0, 0) };
        if result == 0 {
            break;
        }
        if result == -1 {
            loop_error = Some(std::io::Error::last_os_error());
            break;
        }
        unsafe {
            TranslateMessage(&message);
            DispatchMessageW(&message);
        }
        // Dispatch can enter the tray menu's modal message loop, which can eat
        // thread wakeups. Drain both channels after dispatch regardless of the
        // message type so events received while the menu was open survive.
        let mut toggle = false;
        let mut mixer_hotkey = false;
        if message.message == WM_HOTKEY && !smoke_test {
            let id = message.wParam as i32;
            let shortcut = if id == preferences::MONITOR_ID {
                Some(hotkeys.prefs.monitor)
            } else if id == preferences::MIXER_ID {
                Some(hotkeys.prefs.mixer)
            } else {
                None
            };
            if let Some(shortcut) = shortcut {
                if !popup::capture_hotkey(shortcut) {
                    toggle = id == preferences::MONITOR_ID;
                    mixer_hotkey = id == preferences::MIXER_ID;
                }
            }
        }
        let mut exit = false;
        let timer_tick =
            message.message == WM_TIMER && tooltip_timer != 0 && message.wParam == tooltip_timer;
        let mut sync_input = timer_tick && unsafe { IsWindowVisible(popup.hwnd()) != 0 };
        let mut save_input = false;
        let mut change_volume = None;
        if !smoke_test {
            if message.message == TRAY_CLICK_MESSAGE {
                popup.system_output_menu(tray.rect(), &mut config, &mut link);
            } else if message.message == TRAY_RIGHT_MESSAGE || mixer_hotkey {
                popup.monitor_menu(tray.rect());
            }
        }
        for action in popup::actions() {
            if smoke_test {
                continue;
            }
            match action {
                popup::Action::Show => {
                    sync_input = true;
                    popup.show(&selection.lock().unwrap());
                }
                popup::Action::Settings => {
                    hotkeys.register_missing();
                    popup.show_settings(&hotkeys.prefs, &hotkeys.status());
                }
                popup::Action::ApplyPreferences(next) => {
                    let result = hotkeys.apply(next);
                    selection.lock().unwrap().mode = hotkeys.prefs.latency;
                    mixer_theme::set_mode(hotkeys.prefs.theme);
                    mouse_wheel::set_mixer(hotkeys.prefs.wheel_mixer);
                    let mut status = hotkeys.status();
                    if let Err(e) = wheel.configure(hotkeys.prefs.wheel_tray) {
                        log(&format!("Tray wheel unavailable: {e}"));
                        if !status.is_empty() {
                            status.push_str("; ");
                        }
                        status.push_str("Tray wheel unavailable");
                    }
                    popup.preference_result(result, &hotkeys.prefs, &status);
                }
                popup::Action::TrayWheel(steps) if hotkeys.prefs.wheel_tray => {
                    match system_output::adjust_default_volume(steps) {
                        Ok(level) => log(&format!("Tray wheel: Windows master volume {level}%")),
                        Err(e) => log(&format!("Tray wheel volume: {e}")),
                    }
                }
                popup::Action::SystemOutput => {
                    popup.system_output_menu(tray.rect(), &mut config, &mut link)
                }
                popup::Action::MonitorMenu => {
                    popup.monitor_menu(tray.rect());
                }
                popup::Action::Refresh => {
                    sync_input = true;
                    popup.refresh_devices(&selection.lock().unwrap());
                }
                popup::Action::Toggle => toggle = !toggle,
                popup::Action::Delay(ms) if ms != config.delay_ms => {
                    delay_ms.store(ms, Ordering::Relaxed);
                    config.delay_ms = ms;
                    for (preset, item) in &delay_items {
                        item.set_checked(*preset == ms);
                    }
                    if let Err(e) = config.save() {
                        log(&format!("Settings save failed: {e:#}"));
                    }
                }
                popup::Action::Volume(percent) => change_volume = Some(percent),
                popup::Action::Input(index) => {
                    if let Some(choice) = popup.selected_input(index) {
                        config.select_mic(choice.as_ref());
                        sync_input = true;
                        save_input = true;
                    }
                }
                popup::Action::Output(index) => {
                    if let Some(choice) = popup.selected_output(index) {
                        selection.lock().unwrap().output = choice.clone();
                        config.set_output(&choice);
                        if let Err(e) = config.save() {
                            log(&format!("Settings save failed: {e:#}"));
                        }
                    }
                }
                _ => {}
            }
        }
        for event in menu_rx.try_iter() {
            if event.id == *open.id() && !smoke_test {
                sync_input = true;
                popup.show(&selection.lock().unwrap());
            }
            if event.id == *quit.id() {
                exit = true;
            }
            if event.id == *enabled.id() {
                toggle = !toggle;
            }
            if let Some((ms, _)) = delay_items.iter().find(|(_, item)| event.id == *item.id()) {
                delay_ms.store(*ms, Ordering::Relaxed);
                config.delay_ms = *ms;
                for (preset, item) in &delay_items {
                    item.set_checked(preset == ms);
                }
                if !smoke_test && let Err(error) = config.save() {
                    log(&format!("Could not save settings: {error:#}"));
                }
                log(&format!("Delay selected: {ms} ms"));
            }
            if let Some((percent, _)) = volume_items.iter().find(|(_, item)| event.id == *item.id())
            {
                change_volume = Some(*percent);
                log(&format!("Volume selected: {percent}%"));
            }
        }
        if exit {
            break;
        }
        for event in error_rx.try_iter() {
            match event {
                audio::Event::Ready(current, output, id, gain) => {
                    levels.connect(id, gain);
                    sync_input = true;
                    monitor_output = Some(output);
                    counters = Some(current);
                    connections += 1;
                    if !smoke_test {
                        popup.refresh_devices(&selection.lock().unwrap());
                    }
                }
                audio::Event::Waiting => {
                    levels.disconnect();
                    monitor_output = None;
                    counters = None;
                }
            }
            enabled.set_checked(state.enabled);
        }
        if !smoke_test && (sync_input || toggle) {
            let inputs = system_output::list_inputs().unwrap_or_default();
            save_input |= levels.sync(&mut config, &inputs);
            selection.lock().unwrap().input = config.fixed_mic();
        }
        if let Some(percent) = change_volume
            && percent != config.volume_percent
        {
            levels.set(&mut config, percent);
            save_input = true;
        }
        if config.volume_percent != state.volume_percent {
            state.volume_percent = config.volume_percent;
            for (preset, item) in &volume_items {
                item.set_checked(*preset == state.volume_percent);
            }
        }
        if toggle && !smoke_test {
            state.toggle();
            monitoring.store(state.enabled, Ordering::Relaxed);
            if !state.enabled {
                counters = None;
                monitor_output = None;
            }
            enabled.set_checked(state.enabled);
            log(if state.enabled {
                "Monitoring requested on"
            } else {
                "Monitoring requested off"
            });
        }
        levels.apply(state.gain());
        if save_input
            && loaded
            && let Err(e) = config.save()
        {
            log(&format!("Could not save monitor settings: {e:#}"));
        }
        if !smoke_test {
            tray_status.refresh(
                &tray,
                state.enabled,
                monitor_output.as_deref(),
                link.status(),
                message.message == TRAY_CLICK_MESSAGE
                    || message.message == mouse_wheel::TRAY_WHEEL_MESSAGE
                    || timer_tick,
            );
        }
        popup.update(&state, counters.as_deref());
        popup.update_delay(config.delay_ms);
    }
    if tooltip_timer != 0 {
        unsafe {
            KillTimer(null_mut(), tooltip_timer);
        }
    }
    drop(wheel);
    drop(hotkeys);
    MenuEvent::set_event_handler(None::<fn(MenuEvent)>);
    TrayIconEvent::set_event_handler(None::<fn(TrayIconEvent)>);
    if let Some(error) = loop_error {
        return Err(error.into());
    }
    if smoke_test {
        if !levels.muted() {
            bail!("Smoke test: changing volume unexpectedly unmuted playback");
        }
        let counters = counters
            .as_ref()
            .context("Smoke test: audio did not remain running")?;
        if recovery_test && connections < 3 {
            bail!("Reconnect test: expected three connected generations, got {connections}");
        }
        log(&format!("Audio connections during test: {connections}"));
        let captured = counters.captured.load(Ordering::Relaxed);
        let rendered = counters.rendered.load(Ordering::Relaxed);
        log(&format!(
            "Smoke test: captured={captured}, rendered={rendered}, underrun frames={}, overrun frames={}",
            counters.underruns.load(Ordering::Relaxed),
            counters.overruns.load(Ordering::Relaxed)
        ));
        let processed = counters.processed.load(Ordering::Relaxed);
        log(&format!(
            "Processing smoke test: processed={processed}, max processing={} us, late samples={}",
            counters.processing_max_us.load(Ordering::Relaxed),
            counters.late.load(Ordering::Relaxed)
        ));
        let scheduled = counters.scheduled.load(Ordering::Relaxed);
        log(&format!(
            "Scheduled processed playback: {scheduled}/{rendered} frames"
        ));
        if scheduled < rendered * 9 / 10 {
            bail!("Smoke test: too little processed audio reached scheduled playback");
        }
        if captured == 0 || rendered == 0 || processed == 0 {
            bail!("Smoke test: audio callbacks did not run");
        }
        log("Smoke test passed (output muted)");
    }
    Ok(())
}
