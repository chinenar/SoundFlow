//! Manual device pairs and optional following of the SoundFlow playback output.
mod bridge;
mod follow;

use crate::system_output::{self, Endpoint};
use anyhow::{Context, Result, ensure};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use serde::{Deserialize, Serialize};
use std::{
    sync::{
        Arc,
        atomic::{AtomicU8, AtomicU32, Ordering::Relaxed},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Device {
    pub id: String,
    pub name: String,
}
impl From<&Endpoint> for Device {
    fn from(e: &Endpoint) -> Self {
        Self {
            id: e.id.clone(),
            name: e.name.clone(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct Pair {
    pub auto_link: bool,
    pub primary: Option<Device>,
    pub secondary: Option<Device>,
    pub volume: u32,
}
impl Default for Pair {
    fn default() -> Self {
        Self {
            auto_link: false,
            primary: None,
            secondary: None,
            volume: 100,
        }
    }
}
impl Pair {
    fn endpoints(&self) -> Result<(&Device, &Device)> {
        let a = self
            .primary
            .as_ref()
            .context("Choose the primary playback device first.")?;
        let b = self
            .secondary
            .as_ref()
            .context("Choose a secondary output.")?;
        ensure!(
            !a.id.is_empty() && !b.id.is_empty() && !a.id.eq_ignore_ascii_case(&b.id),
            "Choose two different playback devices."
        );
        Ok((a, b))
    }
    pub fn ready(&self, endpoints: &[Endpoint]) -> bool {
        self.endpoints().is_ok_and(|(a, b)| {
            [a, b]
                .iter()
                .all(|d| endpoints.iter().any(|e| e.id == d.id))
        })
    }
    fn available(&self) -> bool {
        self.endpoints().is_ok_and(|(a, b)| {
            system_output::active_name(&a.id, true).is_ok()
                && system_output::active_name(&b.id, true).is_ok()
        })
    }
}

const OFF: u8 = 0;
const STARTING: u8 = 1;
const LIVE: u8 = 2;
const LOST: u8 = 3;
const FAILED: u8 = 4;

struct Control {
    state: AtomicU8,
    volume: AtomicU32,
    callbacks: AtomicU32,
}
impl Control {
    fn new(volume: u32) -> Self {
        Self {
            state: AtomicU8::new(STARTING),
            volume: AtomicU32::new(volume),
            callbacks: AtomicU32::new(0),
        }
    }
    fn active(&self) -> bool {
        matches!(self.state.load(Relaxed), STARTING | LIVE)
    }
    fn disconnect(&self) {
        for state in [STARTING, LIVE] {
            if self
                .state
                .compare_exchange(state, LOST, Relaxed, Relaxed)
                .is_ok()
            {
                break;
            }
        }
    }
    fn started(&self) {
        // An error or Unlink during device initialization always wins.
        let _ = self
            .state
            .compare_exchange(STARTING, LIVE, Relaxed, Relaxed);
    }
}

#[derive(Default)]
pub struct Link {
    auto: Option<follow::Auto>,
    worker: Option<(Arc<Control>, JoinHandle<()>)>,
}
impl Link {
    pub fn active(&self) -> bool {
        self.worker.as_ref().is_some_and(|(c, _)| c.active())
    }
    pub fn output_changed(&self) {
        if let Some(auto) = &self.auto {
            auto.wake();
        }
    }
    pub fn last_auto_primary(&self) -> Option<Device> {
        self.auto.as_ref().and_then(follow::Auto::last)
    }
    pub fn status(&self) -> &'static str {
        if let Some(auto) = &self.auto {
            return auto.status();
        }
        match self.worker.as_ref().map(|(c, _)| c.state.load(Relaxed)) {
            Some(STARTING) => "Linking",
            Some(LIVE) => "Linked",
            Some(LOST) => "Link disconnected",
            Some(FAILED) => "Link failed",
            _ => "",
        }
    }
    pub fn volume(&self, value: u32) {
        if let Some(auto) = &self.auto {
            auto.volume(value);
        }
        if let Some((c, _)) = &self.worker {
            c.volume.store(value.min(100), Relaxed);
        }
    }
    pub fn stop(&mut self) {
        self.auto = None;
        if let Some((c, worker)) = self.worker.take() {
            c.state.store(OFF, Relaxed);
            worker.thread().unpark();
            let _ = worker.join();
        }
    }
    pub fn start(&mut self, pair: &Pair) -> Result<()> {
        if pair.auto_link {
            self.stop();
            self.auto = Some(follow::Auto::start(pair)?);
            return Ok(());
        }
        pair.endpoints()?;
        ensure!(
            pair.available(),
            "A device is unavailable. Reconnect both devices and click Link."
        );
        self.stop();
        let control = Arc::new(Control::new(pair.volume.min(100)));
        let c = control.clone();
        let pair = pair.clone();
        let handle = thread::Builder::new()
            .name("SoundFlow Link".into())
            .spawn(move || {
                if let Err(e) = run(&pair, &c) {
                    let _ = c.state.compare_exchange(STARTING, FAILED, Relaxed, Relaxed);
                    c.disconnect();
                    crate::log(&format!("Audio link: {e:#}"));
                }
            })?;
        self.worker = Some((control, handle));
        Ok(())
    }
}
impl Drop for Link {
    fn drop(&mut self) {
        self.stop();
    }
}

fn device(id: &str) -> Result<cpal::Device> {
    system_output::active_name(id, true)?;
    cpal::default_host()
        .device_by_id(&cpal::DeviceId(cpal::HostId::Wasapi, id.to_owned()))
        .context("Playback endpoint disappeared")
}

fn open(
    pair: &Pair,
    control: &Arc<Control>,
    mut receive: impl FnMut(&bridge::Inlet, &[f32]) + Send + 'static,
) -> Result<(cpal::Stream, cpal::Stream)> {
    let (primary, secondary) = pair.endpoints()?;
    let source = device(&primary.id)?;
    let target = device(&secondary.id)?;
    let a = source.default_output_config()?;
    let b = target.default_output_config()?;
    ensure!(
        a.sample_format() == cpal::SampleFormat::F32
            && b.sample_format() == cpal::SampleFormat::F32,
        "Link requires Windows shared-mode float mixes"
    );
    ensure!(
        (1..=2).contains(&a.channels())
            && b.channels() > 0
            && (8000..=384000).contains(&a.sample_rate())
            && (8000..=384000).contains(&b.sample_rate()),
        "Choose a mono or stereo primary playback device"
    );
    let (input, mut output) =
        bridge::bridge(a.sample_rate(), a.channels(), b.sample_rate(), b.channels());
    let on_error = || {
        let c = control.clone();
        move |_: cpal::StreamError| c.disconnect()
    };
    // CPAL's WASAPI backend opens a render endpoint as a loopback input.
    // Both sides use explicit IDs, even if Windows changes its default.
    let capture = source.build_input_stream(
        &a.config(),
        move |data: &[f32], _| receive(&input, data),
        on_error(),
        None,
    )?;
    let c = control.clone();
    let render = target.build_output_stream(
        &b.config(),
        move |data: &mut [f32], _| {
            c.callbacks.fetch_add(1, Relaxed);
            if c.state.load(Relaxed) == LIVE {
                output.render(data, c.volume.load(Relaxed));
            } else {
                data.fill(0.0);
            }
        },
        on_error(),
        None,
    )?;
    if control.active() {
        render.play()?;
        capture.play()?;
        if !pair.auto_link {
            control.started();
        }
    }
    Ok((capture, render))
}

fn run(pair: &Pair, c: &Arc<Control>) -> Result<()> {
    let _com = system_output::Com::new()?;
    let _streams = open(pair, c, bridge::Inlet::push)?;
    let mut stalled = 0;
    let mut last = 0;
    while c.active() {
        thread::park_timeout(Duration::from_millis(300));
        if !c.active() {
            break;
        }
        // Silence is normal for loopback. Only the render side must keep ticking.
        let count = c.callbacks.load(Relaxed);
        stalled = if count == last { stalled + 1 } else { 0 };
        last = count;
        if stalled >= 6 || !pair.available() {
            c.disconnect();
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn ep(id: &str) -> Endpoint {
        Endpoint {
            id: id.to_owned(),
            name: "Same display".into(),
            selected: false,
        }
    }

    #[test]
    fn different_ids_with_same_name_are_distinct_and_never_substituted() {
        let mut pair = Pair {
            primary: Some((&ep("A")).into()),
            secondary: Some((&ep("B")).into()),
            volume: 75,
            auto_link: false,
        };
        assert!(pair.ready(&[ep("A"), ep("B")]));
        assert!(!pair.ready(&[ep("A"), ep("C")]));
        assert!(!pair.ready(&[ep("B")]));
        pair.secondary = Some((&ep("a")).into());
        assert!(pair.endpoints().is_err());
        pair.secondary = None;
        assert!(pair.endpoints().is_err());
    }
    #[test]
    fn unplug_and_stop_cannot_be_reversed_by_a_late_callback() {
        for live in [true, false] {
            let c = Control::new(100);
            if live {
                c.started();
            }
            c.disconnect();
            c.started();
            assert!(!c.active());
            assert_eq!(c.state.load(Relaxed), LOST);
            c.state.store(OFF, Relaxed);
            c.disconnect();
            c.started();
            assert_eq!(c.state.load(Relaxed), OFF);
        }
    }
    #[test]
    fn old_config_loads_and_remembers_pair_but_never_active_state() {
        let mut config: crate::config::Config = toml::from_str("delay_ms = 17").unwrap();
        assert_eq!(config.link, Pair::default());
        config.link = Pair {
            primary: Some((&ep("a")).into()),
            secondary: Some((&ep("b")).into()),
            volume: 60,
            auto_link: false,
        };
        let saved = toml::to_string(&config).unwrap();
        let reloaded: crate::config::Config = toml::from_str(&saved).unwrap();
        assert_eq!(reloaded, config);
        assert!(!Link::default().active());
    }
    /// Opt in with explicit endpoint IDs and --ignored --exact. A silent stream
    /// clocks the primary's loopback. Never forward any real desktop samples.
    #[test]
    #[ignore = "requires two WASAPI render endpoints, optionally sends a quiet stereo test signal"]
    fn link_hardware() -> Result<()> {
        let _com = system_output::Com::new()?;
        let endpoint = |var| -> Result<Device> {
            let id = std::env::var(var)?;
            Ok(Device {
                name: system_output::active_name(&id, true)?,
                id,
            })
        };
        let pair = Pair {
            primary: Some(endpoint("SOUNDFLOW_TEST_PRIMARY")?),
            secondary: Some(endpoint("SOUNDFLOW_TEST_SECONDARY")?),
            volume: 0,
            auto_link: false,
        };
        let (a, b) = pair.endpoints()?;
        let before = system_output::default_render_id(true)?;
        let src = device(&a.id)?;
        let fmt = src.default_output_config()?;
        let dest = device(&b.id)?.default_output_config()?;
        println!("Testing {} {:?} -> {} {:?}", a.name, fmt, b.name, dest);
        let clock = src.build_output_stream(
            &fmt.config(),
            |data: &mut [f32], _| data.fill(0.0),
            |_| {},
            None,
        )?;
        clock.play()?;
        let c = Arc::new(Control::new(0));
        let received = Arc::new(AtomicU32::new(0));
        let frames = received.clone();
        let signal = std::env::var("SOUNDFLOW_TEST_SIGNAL").as_deref() == Ok("stereo");
        let rate = fmt.sample_rate();
        let channels = fmt.channels() as usize;
        let mut pos = 0;
        let streams = open(&pair, &c, move |inlet, samples| {
            frames.fetch_add((samples.len() / channels) as u32, Relaxed);
            let mut block = [0.0; 1024];
            for chunk in samples.chunks(block.len()) {
                let data = &mut block[..chunk.len()];
                if signal {
                    for frame in data.chunks_exact_mut(channels) {
                        let t = std::f32::consts::TAU * pos as f32 / rate as f32;
                        frame[0] = 0.003 * (750.0 * t).sin();
                        if channels == 2 {
                            frame[1] = 0.003 * (1250.0 * t).sin();
                        }
                        pos = (pos + 1) % rate;
                    }
                }
                inlet.push(data);
            }
        })?;
        for level in [0, 100, 50, 0] {
            c.volume.store(level, Relaxed);
            thread::sleep(Duration::from_millis(if signal { 950 } else { 300 }));
            assert_eq!(c.state.load(Relaxed), LIVE);
            println!(
                "gain {level}%, loopback frames {}, output callbacks {}",
                received.load(Relaxed),
                c.callbacks.load(Relaxed)
            );
        }
        assert!(received.load(Relaxed) > rate / 2 && c.callbacks.load(Relaxed) > 10);
        c.disconnect();
        drop(streams);
        let mut link = Link::default();
        link.start(&pair)?;
        thread::sleep(Duration::from_millis(600));
        assert_eq!(link.status(), "Linked");
        link.worker.as_ref().unwrap().0.disconnect();
        thread::sleep(Duration::from_millis(650));
        assert!(!link.active());
        assert!(link.worker.as_ref().unwrap().1.is_finished());
        assert_eq!(link.status(), "Link disconnected");
        link.start(&pair)?;
        thread::sleep(Duration::from_millis(600));
        assert_eq!(link.status(), "Linked");
        link.stop();
        assert_eq!(link.status(), "");
        assert_eq!(before, system_output::default_render_id(true)?);
        Ok(())
    }
}
