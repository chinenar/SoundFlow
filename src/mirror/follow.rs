//! Follow the multimedia playback default without ever changing Windows routing.
//! Only an explicitly selected secondary ID can receive the copy.
use super::{Control, Device, Pair, bridge, open, system_output};
use anyhow::{Context, Result, ensure};
use std::{
    sync::{Arc, Mutex, atomic::Ordering::Relaxed},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

#[derive(PartialEq, Debug)]
enum Route {
    Waiting,
    Bypass,
    Copy(Device),
}

fn route(secondary: &Device, primary: Option<Device>, secondary_online: bool) -> Route {
    match primary {
        Some(d) if d.id.eq_ignore_ascii_case(&secondary.id) => Route::Bypass,
        Some(d) if secondary_online && !d.id.is_empty() => Route::Copy(d),
        _ => Route::Waiting,
    }
}

fn current(secondary: &Device) -> Route {
    let primary = system_output::default_render_id(true).ok().and_then(|id| {
        let name = system_output::active_name(&id, true).ok()?;
        Some(Device { id, name })
    });
    route(
        secondary,
        primary,
        system_output::active_name(&secondary.id, true).is_ok(),
    )
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Phase {
    Waiting,
    Bypass,
    Starting,
    Live,
    Retrying,
    Stopped,
}

struct State {
    phase: Phase,
    last: Option<Device>,
    volume: u32,
    control: Option<Arc<Control>>,
}

impl State {
    fn new(volume: u32) -> Self {
        Self {
            phase: Phase::Waiting,
            last: None,
            volume: volume.min(100),
            control: None,
        }
    }
    fn stop_stream(&mut self, next: Phase) {
        if let Some(c) = self.control.take() {
            c.state.store(super::OFF, Relaxed);
        }
        if self.phase != Phase::Stopped {
            self.phase = next;
        }
    }
    fn set_volume(&mut self, value: u32) {
        self.volume = value.min(100);
        if let Some(c) = &self.control {
            c.volume.store(self.volume, Relaxed);
        }
    }
}

type Shared = Arc<Mutex<State>>;
pub(super) struct Auto {
    state: Shared,
    thread: Option<JoinHandle<()>>,
}
impl Auto {
    pub fn start(pair: &Pair) -> Result<Self> {
        let secondary = pair
            .secondary
            .clone()
            .context("Choose a secondary output first.")?;
        ensure!(!secondary.id.is_empty(), "Choose a secondary output first.");
        let state = Arc::new(Mutex::new(State::new(pair.volume)));
        let shared = state.clone();
        let handle = thread::Builder::new()
            .name("SoundFlow Auto Link".into())
            .spawn(move || {
                let _com = match system_output::Com::new() {
                    Ok(com) => com,
                    Err(e) => {
                        shared.lock().unwrap().stop_stream(Phase::Stopped);
                        crate::log(&format!("Auto Link initialization: {e:#}"));
                        return;
                    }
                };
                let mut follower = Follower::new(secondary.clone());
                while shared.lock().unwrap().phase != Phase::Stopped {
                    follower.tick(
                        &shared,
                        || current(&secondary),
                        |pair, c| open(pair, c, bridge::Inlet::push),
                    );
                    thread::park_timeout(Duration::from_millis(250));
                }
            })?;
        Ok(Self {
            state,
            thread: Some(handle),
        })
    }
    pub fn wake(&self) {
        if let Some(handle) = &self.thread {
            handle.thread().unpark();
        }
    }
    pub fn last(&self) -> Option<Device> {
        self.state.lock().unwrap().last.clone()
    }
    pub fn volume(&self, value: u32) {
        self.state.lock().unwrap().set_volume(value);
    }
    pub fn status(&self) -> &'static str {
        match self.state.lock().unwrap().phase {
            Phase::Waiting => "Auto · Waiting",
            Phase::Bypass => "Auto · Secondary is primary",
            Phase::Starting => "Auto · Linking",
            Phase::Live => "Auto · Linked",
            Phase::Retrying => "Auto · Retrying",
            Phase::Stopped => "Auto · Unavailable",
        }
    }
}
impl Drop for Auto {
    fn drop(&mut self) {
        self.state.lock().unwrap().stop_stream(Phase::Stopped);
        if let Some(worker) = self.thread.take() {
            worker.thread().unpark();
            let _ = worker.join();
        }
    }
}

struct Running<T> {
    primary: Device,
    control: Arc<Control>,
    _streams: T,
    rendered: u32,
    last_progress: Instant,
}

struct Follower<T> {
    secondary: Device,
    running: Option<Running<T>>,
    retry: Option<(String, Instant)>,
}
impl<T> Follower<T> {
    fn new(secondary: Device) -> Self {
        Self {
            secondary,
            running: None,
            retry: None,
        }
    }
    fn close(&mut self, shared: &Shared, phase: Phase) {
        shared.lock().unwrap().stop_stream(phase);
        // Drop the old callbacks and their queue before opening any replacement.
        self.running = None;
    }
    fn tick(
        &mut self,
        shared: &Shared,
        mut resolve: impl FnMut() -> Route,
        start: impl FnOnce(&Pair, &Arc<Control>) -> Result<T>,
    ) {
        let target = resolve();
        let Route::Copy(primary) = target else {
            self.close(
                shared,
                if target == Route::Bypass {
                    Phase::Bypass
                } else {
                    Phase::Waiting
                },
            );
            self.retry = None;
            return;
        };
        if let Some(live) = self.running.as_mut() {
            let rendered = live.control.callbacks.load(Relaxed);
            if rendered != live.rendered {
                live.rendered = rendered;
                live.last_progress = Instant::now();
            }
            if live.primary.id == primary.id
                && live.control.active()
                && live.last_progress.elapsed() < Duration::from_secs(2)
            {
                return;
            }
            self.close(shared, Phase::Starting);
        }
        if self
            .retry
            .as_ref()
            .is_some_and(|(id, at)| *id == primary.id && Instant::now() < *at)
        {
            return;
        }
        let control = {
            let mut state = shared.lock().unwrap();
            if state.phase == Phase::Stopped {
                return;
            }
            state.phase = Phase::Starting;
            let c = Arc::new(Control::new(state.volume));
            state.control = Some(c.clone());
            c
        };
        let pair = Pair {
            primary: Some(primary.clone()),
            secondary: Some(self.secondary.clone()),
            volume: control.volume.load(Relaxed),
            auto_link: true,
        };
        let streams = match start(&pair, &control) {
            Ok(streams) => streams,
            Err(e) => {
                self.close(shared, Phase::Retrying);
                self.retry = Some((primary.id, Instant::now() + Duration::from_secs(3)));
                crate::log(&format!("Auto Link: {e:#}"));
                return;
            }
        };
        // USB and Bluetooth initialization can outlast another default change.
        // Keep output silent until the same route is confirmed a second time.
        if resolve() != Route::Copy(primary.clone()) || !control.active() {
            self.close(shared, Phase::Waiting);
            return;
        }
        let mut state = shared.lock().unwrap();
        if state.phase == Phase::Stopped {
            return;
        }
        control.started();
        state.phase = Phase::Live;
        state.last = Some(primary.clone());
        self.retry = None;
        self.running = Some(Running {
            primary,
            control,
            _streams: streams,
            rendered: 0,
            last_progress: Instant::now(),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn dev(id: &str) -> Device {
        Device {
            id: id.into(),
            name: "Identical display name".into(),
        }
    }
    fn state() -> Shared {
        Arc::new(Mutex::new(State::new(65)))
    }
    fn tick(f: &mut Follower<()>, s: &Shared, selected: Option<&str>, online: bool) {
        f.tick(
            s,
            || route(&dev("hdmi"), selected.map(dev), online),
            |pair, control| {
                let (a, b) = pair.endpoints()?;
                assert_eq!(a.id, selected.unwrap());
                assert_eq!(b.id, "hdmi");
                assert_eq!(control.state.load(Relaxed), super::super::STARTING);
                Ok(())
            },
        );
    }
    #[test]
    fn changes_primary_without_reopening_the_same_stream_or_losing_gain() {
        let s = state();
        let mut f = Follower::new(dev("hdmi"));
        tick(&mut f, &s, Some("headset"), true);
        let a = f.running.as_ref().unwrap().control.clone();
        assert_eq!(a.volume.load(Relaxed), 65);
        s.lock().unwrap().set_volume(32);
        tick(&mut f, &s, Some("headset"), true);
        assert!(Arc::ptr_eq(&a, &f.running.as_ref().unwrap().control));
        tick(&mut f, &s, Some("speaker"), true);
        assert!(!a.active());
        let b = f.running.as_ref().unwrap();
        assert_eq!(b.primary.id, "speaker");
        assert_eq!(b.control.volume.load(Relaxed), 32);
        a.disconnect();
        assert_eq!(b.control.state.load(Relaxed), super::super::LIVE);
    }
    #[test]
    fn secondary_as_default_is_a_bypass_and_recovers_on_another_output() {
        let s = state();
        let mut f = Follower::new(dev("hdmi"));
        tick(&mut f, &s, Some("a"), true);
        tick(&mut f, &s, Some("HDMI"), true);
        assert!(f.running.is_none());
        assert_eq!(s.lock().unwrap().phase, Phase::Bypass);
        assert_eq!(s.lock().unwrap().last, Some(dev("a")));
        tick(&mut f, &s, Some("b"), true);
        assert_eq!(s.lock().unwrap().last, Some(dev("b")));
        assert_eq!(s.lock().unwrap().phase, Phase::Live);
    }
    #[test]
    fn missing_endpoints_wait_without_rerouting_to_a_similar_device() {
        let s = state();
        let mut f = Follower::new(dev("hdmi"));
        for (primary, online) in [(Some("A"), false), (None, true), (None, false)] {
            tick(&mut f, &s, Some("A"), true);
            let old = f.running.as_ref().unwrap().control.clone();
            tick(&mut f, &s, primary, online);
            assert!(!old.active());
            assert!(f.running.is_none());
            assert_eq!(s.lock().unwrap().phase, Phase::Waiting);
        }
        tick(&mut f, &s, Some("A"), true);
        assert_eq!(s.lock().unwrap().phase, Phase::Live);
    }
    #[test]
    fn stopped_or_superseded_initialization_never_plays() {
        let s = state();
        let mut f = Follower::new(dev("hdmi"));
        let mut changes = [Route::Copy(dev("A")), Route::Bypass].into_iter();
        f.tick(&s, || changes.next().unwrap(), |_, _| Ok(()));
        assert!(f.running.is_none());
        assert!(s.lock().unwrap().last.is_none());
        f.tick(
            &s,
            || Route::Copy(dev("B")),
            |_, c| {
                s.lock().unwrap().stop_stream(Phase::Stopped);
                assert!(!c.active());
                Ok(())
            },
        );
        assert!(f.running.is_none());
        assert_eq!(s.lock().unwrap().phase, Phase::Stopped);
    }
    #[test]
    fn failed_device_backs_off_but_new_primary_is_immediate() {
        let s = state();
        let mut f = Follower::new(dev("hdmi"));
        f.tick(
            &s,
            || Route::Copy(dev("A")),
            |_, _| anyhow::bail!("not ready"),
        );
        assert_eq!(s.lock().unwrap().phase, Phase::Retrying);
        f.tick(&s, || Route::Copy(dev("A")), |_, _| panic!("too soon"));
        tick(&mut f, &s, Some("B"), true);
        assert_eq!(s.lock().unwrap().last, Some(dev("B")));
        f.running.as_ref().unwrap().control.disconnect();
        tick(&mut f, &s, Some("B"), true);
        assert!(f.running.as_ref().unwrap().control.active());
    }
    #[test]
    fn previous_configs_are_manual_and_auto_is_persistent_only_when_selected() {
        let mut p: Pair =
            toml::from_str("volume=40\n[secondary]\nid='hdmi'\nname='Display'").unwrap();
        assert!(!p.auto_link);
        p.auto_link = true;
        let saved = toml::to_string(&p).unwrap();
        assert_eq!(p, toml::from_str::<Pair>(&saved).unwrap());
    }

    #[test]
    #[ignore = "uses two real playback devices and a secondary, always muted"]
    fn muted_follow_hardware() -> Result<()> {
        let _com = system_output::Com::new()?;
        let endpoint = |var| -> Result<Device> {
            let id = std::env::var(var)?;
            Ok(Device {
                name: system_output::active_name(&id, true)?,
                id,
            })
        };
        let a = endpoint("SOUNDFLOW_TEST_PRIMARY")?;
        let b = endpoint("SOUNDFLOW_TEST_ALT")?;
        let out = endpoint("SOUNDFLOW_TEST_SECONDARY")?;
        let before = system_output::default_render_id(true)?;
        let s = state();
        s.lock().unwrap().set_volume(0);
        let mut f = Follower::new(out.clone());
        // Only the reported default is simulated. The WASAPI endpoints are real.
        for source in [&a, &b, &out, &a] {
            f.tick(
                &s,
                || route(&out, Some(source.clone()), true),
                |pair, c| open(pair, c, |_, _| {}),
            );
            if source == &out {
                assert!(f.running.is_none());
                println!("{} is primary: bypassed", out.name);
            } else {
                thread::sleep(Duration::from_millis(480));
                let live = f.running.as_ref().unwrap();
                assert_eq!(live.primary.id, source.id);
                let callbacks = live.control.callbacks.load(Relaxed);
                assert!(callbacks > 5 && live.control.active());
                println!(
                    "{} -> {}: {} muted callbacks",
                    source.name, out.name, callbacks
                );
            }
        }
        drop(f);
        let pair = Pair {
            primary: None,
            secondary: Some(out),
            volume: 0,
            auto_link: true,
        };
        let mut link = super::super::Link::default();
        link.start(&pair)?;
        for _ in 0..25 {
            if link.last_auto_primary().is_some() {
                break;
            }
            thread::sleep(Duration::from_millis(100));
        }
        assert_eq!(link.last_auto_primary().unwrap().id, before);
        link.stop();
        assert_eq!(system_output::default_render_id(true)?, before);
        Ok(())
    }
}
