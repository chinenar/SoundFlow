use crate::config::OutputChoice;
use crate::dsp::{RATE, Resampler, SAMPLES, SampleClock, TimedFrame, playback_delay, take_due};
use crate::latency::{Adaptive, Mode};
#[cfg(feature = "noise-cancellation")]
use crate::noise_cancellation::Helper;
use anyhow::{Result, bail};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, Sample, SampleFormat, SizedSample, Stream, StreamConfig};
use crossbeam_queue::ArrayQueue;
use std::sync::{
    Arc, Mutex, OnceLock,
    atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
};

#[derive(Default)]
pub struct Counters {
    pub captured: AtomicU64,
    pub peak: AtomicU32,
    pub rendered: AtomicU64,
    pub underruns: AtomicU64,
    pub overruns: AtomicU64,
    pub processed: AtomicU64,
    pub processing_max_us: AtomicU64,
    pub late: AtomicU64,
    pub scheduled: AtomicU64,
    // Latest estimated software scheduling lead, not acoustic latency.
    pub engine_delay_us: AtomicU64,
    latest_capture_ns: AtomicU64,
}

use std::{
    thread::JoinHandle,
    time::{Duration, Instant},
};

#[derive(Clone, Copy)]
struct Block {
    at: Duration,
    samples: [f32; SAMPLES],
}

struct Worker {
    stop: Arc<AtomicBool>,
    test_dropouts: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}
impl Drop for Worker {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            thread.thread().unpark();
            let _ = thread.join();
        }
    }
}

#[derive(Clone)]
struct Devices {
    input: cpal::Device,
    output: cpal::Device,
    input_id: String,
    output_id: String,
    input_name: String,
    output_name: String,
    mode: Mode,
}
#[derive(Clone, Debug, Default)]
pub struct Selection {
    pub input: Option<crate::mic_levels::Mic>,
    pub output: OutputChoice,
    pub mode: Mode,
}
fn unique_name(endpoints: Vec<crate::system_output::Endpoint>, name: &str) -> Option<String> {
    let mut matches = endpoints.into_iter().filter(|e| e.name == name);
    let id = matches.next()?.id;
    matches.next().is_none().then_some(id)
}
// Windows adds a numeric instance prefix inside the endpoint name when
// a USB microphone is moved to another port. Strip only that prefix,
// preserving the endpoint kind and the entire model name.
pub(crate) fn microphone_model(name: &str) -> String {
    if let Some((kind, rest)) = name.split_once(" (")
        && let Some((number, model)) = rest.split_once("- ")
        && !number.is_empty()
        && number.bytes().all(|b| b.is_ascii_digit())
        && rest.ends_with(')')
    {
        return format!("{kind} ({model}").to_lowercase();
    }
    name.to_lowercase()
}
pub(crate) fn resolve_input(
    endpoints: &[crate::system_output::Endpoint],
    selected: &str,
) -> Option<crate::system_output::Endpoint> {
    let mut exact = endpoints
        .iter()
        .filter(|e| e.name.eq_ignore_ascii_case(selected));
    if let Some(first) = exact.next() {
        return exact.next().is_none().then(|| first.clone());
    }
    let model = microphone_model(selected);
    let mut matches = endpoints
        .iter()
        .filter(|e| microphone_model(&e.name) == model);
    let first = matches.next()?;
    // Never guess between two attached microphones with the same model.
    matches.next().is_none().then(|| first.clone())
}
pub fn device_names() -> (Vec<String>, Vec<String>) {
    fn names(list: Result<Vec<crate::system_output::Endpoint>>) -> Vec<String> {
        let mut names: Vec<_> = list
            .unwrap_or_default()
            .into_iter()
            .map(|e| e.name)
            .collect();
        names.sort();
        names.dedup();
        names
    }
    (
        names(crate::system_output::list_inputs()),
        names(crate::system_output::list()),
    )
}
pub fn output_id(choice: &OutputChoice) -> Option<String> {
    match choice {
        OutputChoice::FollowSoundFlow => crate::system_output::default_render_id(true).ok(),
        OutputChoice::WindowsDefault => crate::system_output::default_render_id(false).ok(),
        OutputChoice::Fixed { id, .. } => Some(id.clone()),
        OutputChoice::LegacyName(name) => unique_name(crate::system_output::list().ok()?, name),
    }
}
#[derive(Default)]
struct Resolver {
    input: Option<(String, cpal::Device)>,
    output: Option<(String, cpal::Device)>,
}
impl Resolver {
    fn get(
        cache: &mut Option<(String, cpal::Device)>,
        id: &str,
        host: &cpal::Host,
    ) -> Option<cpal::Device> {
        if let Some((old, device)) = cache.as_ref() {
            if old == id {
                return Some(device.clone());
            }
        }
        // CPAL 0.17 exposes stable endpoint IDs. Resolve only when the
        // endpoint changes, not on every supervisor poll.
        *cache = None;
        let device = host.device_by_id(&cpal::DeviceId(cpal::HostId::Wasapi, id.to_owned()))?;
        *cache = Some((id.to_owned(), device.clone()));
        Some(device)
    }
    fn current(&mut self, selection: &Selection) -> Option<Devices> {
        let input_id = match &selection.input {
            Some(mic) => mic
                .resolve(&crate::system_output::list_inputs().ok()?)
                .map(|m| m.id),
            None => crate::system_output::default_capture_id().ok(),
        };
        let output_id = output_id(&selection.output);
        let Some(input_id) = input_id else {
            self.input = None;
            return None;
        };
        let Some(output_id) = output_id else {
            self.output = None;
            return None;
        };
        let input_name = match crate::system_output::active_name(&input_id, false) {
            Ok(name) => name,
            Err(_) => {
                self.input = None;
                return None;
            }
        };
        let output_name = match crate::system_output::active_name(&output_id, true) {
            Ok(name) => name,
            Err(_) => {
                self.output = None;
                return None;
            }
        };
        let host = cpal::default_host();
        Some(Devices {
            input: Self::get(&mut self.input, &input_id, &host)?,
            output: Self::get(&mut self.output, &output_id, &host)?,
            input_id,
            output_id,
            input_name,
            output_name,
            mode: selection.mode,
        })
    }
}
impl PartialEq for Devices {
    fn eq(&self, other: &Self) -> bool {
        self.input_id == other.input_id
            && self.output_id == other.output_id
            && self.mode == other.mode
    }
}
pub fn report_output() -> Result<()> {
    use crate::system_output;
    let _com = system_output::Com::new()?;
    let config = crate::config::Config::load()?;
    let host = cpal::default_host();
    let inputs = system_output::list_inputs()?;
    let fixed = config.fixed_mic();
    let name = fixed
        .as_ref()
        .map(|m| m.name.as_str())
        .unwrap_or("Windows default");
    let resolved = match &fixed {
        Some(mic) => mic.resolve(&inputs).map(|m| m.name),
        None => inputs.iter().find(|e| e.selected).map(|e| e.name.clone()),
    };
    let actual = resolved.unwrap_or_else(|| "Unavailable or ambiguous".into());
    println!("Configured input: {name} | Resolved: {actual}");
    let mut preview = config;
    crate::mic_levels::Levels::default().sync(&mut preview, &inputs);
    println!("Monitor volume: {}%", preview.volume_percent);
    let config = preview;
    for (label, choice) in [
        ("Follow SoundFlow Output", OutputChoice::FollowSoundFlow),
        ("Windows default", OutputChoice::WindowsDefault),
        ("Configured", config.output_choice()),
    ] {
        let id = output_id(&choice).ok_or_else(|| anyhow::anyhow!("{label}: no endpoint"))?;
        let name = system_output::active_name(&id, true)?;
        let device = host
            .device_by_id(&cpal::DeviceId(cpal::HostId::Wasapi, id.clone()))
            .ok_or_else(|| anyhow::anyhow!("{label}: cannot resolve WASAPI endpoint"))?;
        if !device.supports_output() {
            bail!("{label}: not a playback endpoint")
        }
        println!("{label}: {name} | {id}");
    }
    for ep in system_output::list()? {
        let device = host
            .device_by_id(&cpal::DeviceId(cpal::HostId::Wasapi, ep.id.clone()))
            .ok_or_else(|| anyhow::anyhow!("Fixed endpoint unavailable: {}", ep.name))?;
        if !device.supports_output() {
            bail!("Fixed endpoint not playback")
        }
        println!("Fixed: {} | {}", ep.name, ep.id);
    }
    Ok(())
}

pub enum Event {
    Ready(Arc<Counters>, String, String, Arc<AtomicU32>),
    Waiting,
}

/// Own all device/COM objects on one supervisor thread. The tray remains
/// responsive while Windows enumerates endpoints or the helper is starting.
pub struct Controller {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}
impl Drop for Controller {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            thread.thread().unpark();
            let _ = thread.join();
        }
    }
}
impl Controller {
    pub fn start(
        delay_ms: Arc<AtomicU32>,
        on_event: Arc<dyn Fn(Event) + Send + Sync>,
        recovery_test: bool,
        monitoring: Arc<AtomicBool>,
        selection: Arc<Mutex<Selection>>,
    ) -> Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let shutdown = stop.clone();
        let thread = std::thread::Builder::new()
            .name("audio-devices".into())
            .spawn(move || {
                let mut active: Option<(Devices, Audio, std::sync::mpsc::Receiver<String>)> = None;
                let mut next_attempt = Instant::now();
                let mut retry_delay = Duration::from_millis(500);
                let mut progress_at = Instant::now();
                let mut connected_at = Instant::now();
                let mut progress = [0; 5];
                let mut degraded_windows = 0;
                let mut previous_devices = None;
                let mut resolver = Resolver::default();
                let mut test_started = None;
                let mut injected_failure = false;
                while !shutdown.load(Ordering::Relaxed) {
                    if !monitoring.load(Ordering::Relaxed) {
                        if active.take().is_some() {
                            on_event(Event::Waiting);
                            crate::log("Monitoring disabled; audio streams closed");
                        }
                        previous_devices = None;
                        resolver = Resolver::default();
                        next_attempt = Instant::now();
                        retry_delay = Duration::from_millis(500);
                        std::thread::park_timeout(Duration::from_millis(100));
                        continue;
                    }
                    let chosen = selection.lock().unwrap().clone();
                    let now = Instant::now();
                    // Exercise the real lifecycle without altering Windows settings.
                    let test_elapsed = test_started.map(|start: Instant| start.elapsed());
                    let simulated_missing = recovery_test
                        && test_elapsed.is_some_and(|t| (3..5).contains(&t.as_secs()));
                    let devices = if simulated_missing {
                        None
                    } else {
                        resolver.current(&chosen)
                    };
                    let devices_changed = devices != previous_devices;
                    if devices_changed {
                        next_attempt = now + Duration::from_millis(250);
                        retry_delay = Duration::from_millis(500);
                        previous_devices = devices.clone();
                    }
                    let mut failure = None;
                    if active.is_some()
                        && now.duration_since(connected_at) >= Duration::from_secs(5)
                    {
                        retry_delay = Duration::from_millis(500);
                    }
                    if let Some((selected, audio, errors)) = &active {
                        if devices.as_ref() != Some(selected) {
                            failure =
                                Some("Selected audio endpoints changed or disconnected".to_owned());
                        } else if let Ok(error) = errors.try_recv() {
                            failure = Some(error);
                        } else if recovery_test
                            && !injected_failure
                            && test_elapsed.is_some_and(|t| t.as_secs() >= 8)
                        {
                            injected_failure = true;
                            audio._worker.test_dropouts.store(true, Ordering::Relaxed);
                            // Drop alternate blocks while every callback keeps progressing.
                        }
                        if now.duration_since(progress_at) >= Duration::from_secs(2) {
                            let current = audio.counters.progress();
                            if let Some(reason) =
                                audio_fault(progress, current, &mut degraded_windows)
                            {
                                failure = Some(reason.to_owned());
                            }
                            progress = current;
                            progress_at = now;
                        }
                    }
                    if let Some(reason) = failure {
                        crate::log(&format!("Audio reconnecting: {reason}"));
                        on_event(Event::Waiting);
                        // Drop old streams, helper and all buffered audio before opening new ones.
                        active = None;
                        resolver = Resolver::default();
                        crate::log("Previous audio pipeline closed");
                        next_attempt = Instant::now()
                            + if devices_changed {
                                Duration::from_millis(250)
                            } else {
                                retry_delay
                            };
                        retry_delay = (retry_delay * 2).min(Duration::from_secs(5));
                    }
                    if active.is_none()
                        && now >= next_attempt
                        && let Some(selected) = devices
                    {
                        let (tx, rx) = std::sync::mpsc::channel();
                        // Each generation gets its own error channel. A late callback
                        // from a retired stream cannot stop its replacement.
                        let on_error = Arc::new(move |message| {
                            let _ = tx.send(message);
                        });
                        let gain = Arc::new(AtomicU32::new(0));
                        match Audio::start(
                            &selected,
                            gain.clone(),
                            delay_ms.clone(),
                            on_error,
                            shutdown.clone(),
                            false,
                        ) {
                            Ok(audio) => {
                                if shutdown.load(Ordering::Relaxed) {
                                    break;
                                }
                                // Defaults can change during slow initialization. Never
                                // activate the obsolete selection, even briefly.
                                if !monitoring.load(Ordering::Relaxed)
                                    || resolver
                                        .current(&selection.lock().unwrap().clone())
                                        .as_ref()
                                        != Some(&selected)
                                {
                                    continue;
                                }
                                audio.ready.store(true, Ordering::Relaxed);
                                progress = audio.counters.progress();
                                degraded_windows = 0;
                                progress_at = Instant::now();
                                connected_at = progress_at;
                                test_started.get_or_insert(progress_at);
                                on_event(Event::Ready(
                                    audio.counters.clone(),
                                    selected.output_name.clone(),
                                    selected.input_id.clone(),
                                    gain,
                                ));
                                crate::log(&format!(
                                    "Audio connected: {} -> {}",
                                    selected.input_name, selected.output_name
                                ));
                                active = Some((selected, audio, rx));
                            }
                            Err(error) => {
                                if shutdown.load(Ordering::Relaxed) {
                                    break;
                                }
                                crate::log(&format!("Audio reconnect attempt failed: {error:#}"));
                                on_event(Event::Waiting);
                                next_attempt = Instant::now() + retry_delay;
                                retry_delay = (retry_delay * 2).min(Duration::from_secs(5));
                            }
                        }
                    }
                    std::thread::park_timeout(Duration::from_millis(250));
                }
                drop(active);
            })?;
        Ok(Self {
            stop,
            thread: Some(thread),
        })
    }
}

impl Counters {
    fn progress(&self) -> [u64; 5] {
        [
            self.captured.load(Ordering::Relaxed),
            self.rendered.load(Ordering::Relaxed),
            self.processed.load(Ordering::Relaxed),
            self.underruns.load(Ordering::Relaxed),
            self.late.load(Ordering::Relaxed),
        ]
    }
}
fn audio_fault(
    previous: [u64; 5],
    current: [u64; 5],
    degraded_windows: &mut u8,
) -> Option<&'static str> {
    if previous[..3]
        .iter()
        .zip(&current[..3])
        .any(|(previous, current)| previous == current)
    {
        return Some("Audio callbacks or processing stalled");
    }
    let rendered = current[1].saturating_sub(previous[1]);
    let missing = current[3].saturating_sub(previous[3]);
    let late = current[4].saturating_sub(previous[4]);
    // Recover after more than 1% of samples miss their deadline in two consecutive
    // two-second windows. One-off glitches and tray delay changes can settle first.
    *degraded_windows = if missing > rendered / 100 || late > rendered / 100 {
        degraded_windows.saturating_add(1)
    } else {
        0
    };
    (*degraded_windows >= 2).then_some("Audio playback repeatedly missed its timing deadline")
}

struct Audio {
    _input: Stream,
    _output: Stream,
    _worker: Worker,
    ready: Arc<AtomicBool>,
    counters: Arc<Counters>,
}

impl Audio {
    fn start(
        devices: &Devices,
        gain: Arc<AtomicU32>,
        delay_ms: Arc<AtomicU32>,
        on_error: Arc<dyn Fn(String) + Send + Sync>,
        _shutdown: Arc<AtomicBool>,
        legacy_probe: bool,
    ) -> Result<Self> {
        let input = &devices.input;
        let output = &devices.output;
        let output_config = output.default_output_config()?;
        let output_rate = output_config.sample_rate();
        // Use the device's current shared-mode format. Enumerating every
        // supported rate can block some USB drivers for seconds on each reopen;
        // the streaming resampler already handles conversion to the internal 48 kHz format.
        let input_config = input.default_input_config()?;
        crate::log(&format!(
            "Input: {} / {} Hz / {} channels / {:?}; output: {} / {} Hz / {} channels / {:?}; noise cancellation: {}; target delay: {} ms including filter/transport",
            &devices.input_name,
            input_config.sample_rate(),
            input_config.channels(),
            input_config.sample_format(),
            &devices.output_name,
            output_rate,
            output_config.channels(),
            output_config.sample_format(),
            cfg!(feature = "noise-cancellation"),
            delay_ms.load(Ordering::Relaxed)
        ));
        #[cfg(feature = "noise-cancellation")]
        let mut helper = Helper::start(Some(&_shutdown))?;
        // Bypass fixed processing blocks, worker wakeups and double
        // resampling when the standard build has no audio effect.
        let direct = !cfg!(feature = "noise-cancellation") && !legacy_probe;
        let input_queue = (!direct).then(|| Arc::new(ArrayQueue::<Block>::new(8)));
        crate::log(&format!(
            "Audio path: {}; latency profile: {}",
            if direct {
                "direct capture-to-render"
            } else {
                "block processing"
            },
            devices.mode.label()
        ));
        // Cover the configured delay and every tray preset, plus 50 ms of headroom.
        let buffered_ms =
            u64::from(delay_ms.load(Ordering::Relaxed).max(200)) + if direct { 180 } else { 50 };
        let queue_rate = if direct {
            input_config.sample_rate()
        } else {
            output_rate
        };
        let buffered_frames = (u64::from(queue_rate) * buffered_ms).div_ceil(1000) as usize;
        let queue = Arc::new(ArrayQueue::new(buffered_frames.max(1)));
        let origin = Arc::new(OnceLock::<cpal::StreamInstant>::new());
        let counters = Arc::new(Counters::default());
        let stop = Arc::new(AtomicBool::new(false));
        let ready = Arc::new(AtomicBool::new(false));
        let on_error: Arc<dyn Fn(String) + Send + Sync> = {
            let stop = stop.clone();
            Arc::new(move |error| {
                // Device callbacks must silence the pipeline immediately, even
                // while the supervisor or the tray is busy.
                if !stop.swap(true, Ordering::Relaxed) {
                    on_error(error);
                }
            })
        };
        let test_dropouts = Arc::new(AtomicBool::new(false));
        let worker = if let Some(input_queue) = input_queue.as_ref() {
            let dropouts = test_dropouts.clone();
            let input = input_queue.clone();
            let output = queue.clone();
            let stop_flag = stop.clone();
            let counters = counters.clone();
            let on_error = on_error.clone();
            let thread = std::thread::Builder::new()
                .name("audio-processing".into())
                .spawn(move || {
                    let mut resampler = Resampler::new(RATE, output_rate);
                    while !stop_flag.load(Ordering::Relaxed) {
                        let Some(block) = input.pop() else {
                            if legacy_probe {
                                std::thread::sleep(Duration::from_millis(1));
                            } else {
                                std::thread::park_timeout(Duration::from_millis(10));
                            }
                            continue;
                        };
                        let started = Instant::now();
                        #[cfg(feature = "noise-cancellation")]
                        let samples = match helper.process(&block.samples) {
                            Ok(samples) => samples,
                            Err(error) => {
                                on_error(format!("Noise cancellation: {error:#}"));
                                break;
                            }
                        };
                        #[cfg(not(feature = "noise-cancellation"))]
                        let samples = block.samples;
                        counters
                            .processing_max_us
                            .fetch_max(started.elapsed().as_micros() as u64, Ordering::Relaxed);
                        let block_index = counters.processed.fetch_add(1, Ordering::Relaxed);
                        if block_index == 0 {
                            crate::log("Live audio processing started");
                        }
                        if dropouts.load(Ordering::Relaxed) && block_index.is_multiple_of(2) {
                            continue;
                        }
                        let mut emitted = 0;
                        let mut overflow = false;
                        for sample in samples {
                            resampler.push([sample; 2], |value| {
                                let at = block.at
                                    + Duration::from_secs_f64(emitted as f64 / output_rate as f64);
                                emitted += 1;
                                if output.push(TimedFrame { at, value }).is_err() {
                                    overflow = true;
                                }
                            });
                        }
                        if overflow {
                            on_error("Audio playback queue overflow".into());
                            break;
                        }
                    }
                })?;
            Worker {
                stop: stop.clone(),
                test_dropouts: test_dropouts.clone(),
                thread: Some(thread),
            }
        } else {
            Worker {
                stop: stop.clone(),
                test_dropouts: test_dropouts.clone(),
                thread: None,
            }
        };
        macro_rules! input_stream {
            ($t:ty) => {
                if direct {
                    build_direct::<$t>(
                        input,
                        &input_config.config(),
                        queue.clone(),
                        origin.clone(),
                        stop.clone(),
                        counters.clone(),
                        test_dropouts.clone(),
                        on_error.clone(),
                    )?
                } else {
                    build_input::<$t>(
                        input,
                        &input_config.config(),
                        input_queue.as_ref().unwrap().clone(),
                        origin.clone(),
                        stop.clone(),
                        counters.clone(),
                        on_error.clone(),
                        worker.thread.as_ref().map(|t| t.thread().clone()),
                    )?
                }
            };
        }
        let input_stream = match input_config.sample_format() {
            SampleFormat::F32 => input_stream!(f32),
            SampleFormat::F64 => input_stream!(f64),
            SampleFormat::I8 => input_stream!(i8),
            SampleFormat::I16 => input_stream!(i16),
            SampleFormat::I32 => input_stream!(i32),
            SampleFormat::I64 => input_stream!(i64),
            SampleFormat::U8 => input_stream!(u8),
            SampleFormat::U16 => input_stream!(u16),
            SampleFormat::U32 => input_stream!(u32),
            SampleFormat::U64 => input_stream!(u64),
            format => bail!("Unsupported microphone sample format: {format:?}"),
        };
        macro_rules! output_stream {
            ($t:ty) => {
                build_output::<$t>(
                    output,
                    &output_config.config(),
                    queue.clone(),
                    origin.clone(),
                    stop.clone(),
                    gain.clone(),
                    delay_ms.clone(),
                    ready.clone(),
                    counters.clone(),
                    on_error.clone(),
                    direct.then_some(devices.mode),
                )?
            };
        }
        let output_stream = match output_config.sample_format() {
            SampleFormat::F32 => output_stream!(f32),
            SampleFormat::F64 => output_stream!(f64),
            SampleFormat::I8 => output_stream!(i8),
            SampleFormat::I16 => output_stream!(i16),
            SampleFormat::I32 => output_stream!(i32),
            SampleFormat::I64 => output_stream!(i64),
            SampleFormat::U8 => output_stream!(u8),
            SampleFormat::U16 => output_stream!(u16),
            SampleFormat::U32 => output_stream!(u32),
            SampleFormat::U64 => output_stream!(u64),
            format => bail!("Unsupported output sample format: {format:?}"),
        };
        input_stream.play()?;
        output_stream.play()?;
        Ok(Self {
            _input: input_stream,
            _output: output_stream,
            _worker: worker,
            ready,
            counters,
        })
    }
}

/// Direct path stores native-rate, timestamped mono samples. The renderer
/// interpolates on the capture clock, so no intermediate 48 kHz blocks
/// or processing worker are needed. No allocation or file IO in callbacks.
#[allow(clippy::too_many_arguments)]
fn build_direct<T>(
    device: &cpal::Device,
    config: &StreamConfig,
    queue: Arc<ArrayQueue<TimedFrame>>,
    origin: Arc<OnceLock<cpal::StreamInstant>>,
    stop: Arc<AtomicBool>,
    counters: Arc<Counters>,
    test_dropouts: Arc<AtomicBool>,
    on_error: Arc<dyn Fn(String) + Send + Sync>,
) -> Result<Stream>
where
    T: SizedSample,
    f32: FromSample<T>,
{
    let channels = config.channels as usize;
    let rate = config.sample_rate;
    let mut clock = SampleClock::default();
    Ok(device.build_input_stream(
        config,
        move |data: &[T], info| {
            if stop.load(Ordering::Relaxed) {
                return;
            }
            let started = Instant::now();
            let capture = info.timestamp().capture;
            let base = capture
                .duration_since(origin.get_or_init(|| capture))
                .unwrap_or_default();
            let frames = data.len() / channels;
            if frames == 0 {
                return;
            }
            let base = clock.block(base, frames, rate);
            let sequence = counters.processed.fetch_add(1, Ordering::Relaxed);
            counters
                .captured
                .fetch_add(frames as u64, Ordering::Relaxed);
            if test_dropouts.load(Ordering::Relaxed) && sequence.is_multiple_of(2) {
                return;
            }
            let mut peak = 0.0f32;
            let mut dropped = 0u64;
            for (i, frame) in data.chunks_exact(channels).enumerate() {
                let mono =
                    frame.iter().map(|s| f32::from_sample(*s)).sum::<f32>() / channels as f32;
                let mono = if mono.is_finite() { mono } else { 0.0 };
                peak = peak.max(mono.abs().min(1.0));
                let at = base + Duration::from_nanos(i as u64 * 1_000_000_000 / rate as u64);
                // A stalled render callback must not cause a restart loop or
                // accumulate arbitrarily old audio. Keep the newest bounded data;
                // the watchdog still detects sustained gaps/late samples.
                if queue
                    .force_push(TimedFrame {
                        at,
                        value: [mono; 2],
                    })
                    .is_some()
                {
                    dropped += 1;
                }
            }
            let latest =
                base + Duration::from_nanos((frames - 1) as u64 * 1_000_000_000 / rate as u64);
            counters.latest_capture_ns.store(
                latest.as_nanos().min(u64::MAX as u128) as u64,
                Ordering::Release,
            );
            counters.peak.fetch_max(peak.to_bits(), Ordering::Relaxed);
            counters.overruns.fetch_add(dropped, Ordering::Relaxed);
            counters
                .processing_max_us
                .fetch_max(started.elapsed().as_micros() as u64, Ordering::Relaxed);
        },
        move |error| on_error(format!("Microphone: {error}")),
        None,
    )?)
}

fn build_input<T>(
    device: &cpal::Device,
    config: &StreamConfig,
    queue: Arc<ArrayQueue<Block>>,
    origin: Arc<OnceLock<cpal::StreamInstant>>,
    stop: Arc<AtomicBool>,
    counters: Arc<Counters>,
    on_error: Arc<dyn Fn(String) + Send + Sync>,
    worker: Option<std::thread::Thread>,
) -> Result<Stream>
where
    T: SizedSample,
    f32: FromSample<T>,
{
    let channels = config.channels as usize;
    let config_rate = config.sample_rate;
    let mut resampler = Resampler::new(config_rate, RATE);
    let mut block = Block {
        at: Duration::ZERO,
        samples: [0.0; SAMPLES],
    };
    let mut filled = 0;
    let mut clock = SampleClock::default();
    let callback_error = on_error.clone();
    Ok(device.build_input_stream(
        config,
        move |data: &[T], info| {
            if stop.load(Ordering::Relaxed) {
                return;
            }
            let capture = info.timestamp().capture;
            let base = capture
                .duration_since(origin.get_or_init(|| capture))
                .unwrap_or_default();
            let base = clock.block(base, data.len() / channels, config_rate);
            let mut emitted = 0;
            let mut overflow = false;
            let mut peak = 0.0f32;
            for frame in data.chunks_exact(channels) {
                let mono =
                    frame.iter().map(|s| f32::from_sample(*s)).sum::<f32>() / channels as f32;
                peak = peak.max(mono.abs().min(1.0));
                resampler.push([mono; 2], |sample| {
                    if filled == 0 {
                        block.at = base + Duration::from_secs_f64(emitted as f64 / RATE as f64);
                    }
                    emitted += 1;
                    block.samples[filled] = sample[0];
                    filled += 1;
                    if filled == SAMPLES {
                        if queue.push(block).is_err() {
                            overflow = true;
                        } else if let Some(thread) = &worker {
                            thread.unpark();
                        }
                        filled = 0;
                    }
                });
            }
            counters.peak.fetch_max(peak.to_bits(), Ordering::Relaxed);
            counters
                .captured
                .fetch_add((data.len() / channels) as u64, Ordering::Relaxed);
            if overflow {
                counters.overruns.fetch_add(1, Ordering::Relaxed);
                callback_error("Audio capture queue overflow".into());
            }
        },
        move |error| on_error(format!("Microphone: {error}")),
        None,
    )?)
}

#[allow(clippy::too_many_arguments)]
fn build_output<T>(
    device: &cpal::Device,
    config: &StreamConfig,
    queue: Arc<ArrayQueue<TimedFrame>>,
    origin: Arc<OnceLock<cpal::StreamInstant>>,
    stop: Arc<AtomicBool>,
    gain: Arc<AtomicU32>,
    delay_ms: Arc<AtomicU32>,
    ready: Arc<AtomicBool>,
    counters: Arc<Counters>,
    on_error: Arc<dyn Fn(String) + Send + Sync>,
    mode: Option<Mode>,
) -> Result<Stream>
where
    T: SizedSample + FromSample<f32>,
{
    let channels = config.channels as usize;
    let rate = config.sample_rate;
    let period = Duration::from_secs_f64(1.0 / rate as f64);
    let mut pending = None;
    let mut previous = None;
    let mut minimum_delay = None;
    let mut adaptive = mode.map(Adaptive::new);
    let mut previous_missing = false;
    let mut effective = Duration::ZERO;
    let mut has_played = false;
    let mut selected_delay = delay_ms.load(Ordering::Relaxed);
    let mut clock = SampleClock::default();
    let mut envelope = 0.0f32;
    let ramp_step = 1.0 / (rate as f32 * 0.020);
    Ok(device.build_output_stream(
        config,
        move |data: &mut [T], info| {
            let requested = delay_ms.load(Ordering::Relaxed);
            if requested != selected_delay {
                selected_delay = requested;
                // Do not repeat a previously played sample while filling a longer delay.
                previous = None;
                has_played = false;
                envelope = 0.0;
                previous_missing = false;
            }
            let stopped = stop.load(Ordering::Relaxed);
            let volume = f32::from_bits(gain.load(Ordering::Relaxed));
            let audible = ready.load(Ordering::Relaxed) && volume != 0.0 && !stopped;
            let base = origin
                .get()
                .and_then(|origin| info.timestamp().playback.duration_since(origin))
                .map(|time| clock.block(time, data.len() / channels, rate));
            let mut late_total = 0u64;
            let mut scheduled_total = 0u64;
            let mut missing_total = 0u64;
            if let Some(base) = base {
                if pending.is_none() {
                    pending = queue.pop();
                }
                if let Some(a) = adaptive.as_mut() {
                    let latest =
                        Duration::from_nanos(counters.latest_capture_ns.load(Ordering::Acquire));
                    if let Some(first) = pending.or(previous) {
                        let end = base
                            + Duration::from_nanos(
                                (data.len() / channels) as u64 * 1_000_000_000 / rate as u64,
                            );
                        let minimum = a.update(base, end, first.at, latest, previous_missing);
                        minimum_delay = Some(minimum);
                    }
                } else if minimum_delay.is_none() {
                    if let Some(first) = pending {
                        minimum_delay =
                            Some(base.saturating_sub(first.at) + Duration::from_millis(10));
                    }
                }
                if let Some(minimum) = minimum_delay {
                    let next = playback_delay(selected_delay, minimum);
                    // Do not replay consumed data when the adaptive lead grows.
                    if next > effective + Duration::from_micros(500) {
                        previous = None;
                        has_played = false;
                        envelope = 0.0;
                    }
                    effective = next;
                    counters.engine_delay_us.store(
                        effective.as_micros().min(u64::MAX as u128) as u64,
                        Ordering::Relaxed,
                    );
                }
            }
            for (i, frame) in data.chunks_exact_mut(channels).enumerate() {
                let mut sample_available = false;
                let value = if let Some(base) = base {
                    let now = base + Duration::from_secs_f64(i as f64 / rate as f64);
                    if pending.is_none() {
                        pending = queue.pop();
                    }
                    let (value, late) = if minimum_delay.is_some() {
                        match now.checked_sub(effective) {
                            Some(due) => {
                                take_due(&mut previous, &mut pending, due, period, || queue.pop())
                            }
                            None => (None, 0),
                        }
                    } else {
                        (None, 0)
                    };
                    late_total += late;
                    if value.is_some() {
                        sample_available = true;
                        scheduled_total += 1;
                    }
                    value.unwrap_or([0.0; 2])
                } else {
                    [0.0; 2]
                };
                if sample_available {
                    has_played = true;
                } else if has_played && !stopped {
                    // Count actual gaps, including gaps between queued blocks.
                    // Initial buffering and filling a longer delay are not underruns.
                    missing_total += 1;
                }
                if stopped || !sample_available {
                    envelope = 0.0;
                }
                envelope = if audible && sample_available {
                    (envelope + ramp_step).min(1.0)
                } else {
                    (envelope - ramp_step).max(0.0)
                };
                for (channel, sample) in frame.iter_mut().enumerate() {
                    let value = if channel < 2 { value[0] } else { 0.0 };
                    *sample = T::from_sample((value * volume * envelope).clamp(-1.0, 1.0));
                }
            }
            previous_missing = missing_total > 0;
            counters
                .underruns
                .fetch_add(missing_total, Ordering::Relaxed);
            counters.late.fetch_add(late_total, Ordering::Relaxed);
            counters
                .scheduled
                .fetch_add(scheduled_total, Ordering::Relaxed);
            counters
                .rendered
                .fetch_add((data.len() / channels) as u64, Ordering::Relaxed);
        },
        move |error| on_error(format!("Output: {error}")),
        None,
    )?)
}

pub fn probe_latency() -> Result<()> {
    let _com = crate::system_output::Com::new()?;
    let config = crate::config::Config::load()?;
    let selection = Selection {
        input: config.fixed_mic(),
        output: config.output_choice(),
        mode: Mode::Balanced,
    };
    let mut resolver = Resolver::default();
    let mut devices = resolver
        .current(&selection)
        .ok_or_else(|| anyhow::anyhow!("Selected audio devices unavailable"))?;
    println!(
        "Muted timing probe: {} -> {}",
        devices.input_name, devices.output_name
    );
    println!("Clock-based software scheduling estimate; not physical mic-to-ear latency.");
    for (label, mode, legacy) in [
        ("Legacy block path", Mode::Balanced, true),
        ("Ultra Low", Mode::UltraLow, false),
        ("Balanced", Mode::Balanced, false),
        ("Stable", Mode::Stable, false),
    ] {
        devices.mode = mode;
        let (tx, rx) = std::sync::mpsc::channel();
        let audio = Audio::start(
            &devices,
            Arc::new(AtomicU32::new(0.0f32.to_bits())),
            Arc::new(AtomicU32::new(0)),
            Arc::new(move |e| {
                let _ = tx.send(e);
            }),
            Arc::new(AtomicBool::new(false)),
            legacy,
        )?;
        audio.ready.store(true, Ordering::Relaxed);
        std::thread::sleep(Duration::from_secs(2));
        let before = audio.counters.progress();
        let scheduled_before = audio.counters.scheduled.load(Ordering::Relaxed);
        let dropped_before = audio.counters.overruns.load(Ordering::Relaxed);
        let mut values = Vec::new();
        for _ in 0..16 {
            std::thread::sleep(Duration::from_millis(500));
            if let Ok(e) = rx.try_recv() {
                bail!("{label}: {e}")
            }
            let v = audio.counters.engine_delay_us.load(Ordering::Relaxed);
            if v > 0 {
                values.push(v);
            }
        }
        let after = audio.counters.progress();
        let rendered = after[1].saturating_sub(before[1]);
        let scheduled = audio
            .counters
            .scheduled
            .load(Ordering::Relaxed)
            .saturating_sub(scheduled_before);
        let dropped = audio
            .counters
            .overruns
            .load(Ordering::Relaxed)
            .saturating_sub(dropped_before);
        if rendered == 0 || values.is_empty() {
            bail!("{label}: no audio timing data")
        }
        let avg = values.iter().sum::<u64>() as f64 / values.len() as f64 / 1000.0;
        println!(
            "{label}: average estimated lead {:.2} ms; min {:.2}; max {:.2}; scheduled {}/{} ({:.2}%); gaps {}; late {}; dropped {}",
            avg,
            *values.iter().min().unwrap() as f64 / 1000.0,
            *values.iter().max().unwrap() as f64 / 1000.0,
            scheduled,
            rendered,
            100.0 * scheduled as f64 / rendered as f64,
            after[3].saturating_sub(before[3]),
            after[4].saturating_sub(before[4]),
            dropped
        );
        drop(audio);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{audio_fault, resolve_input};
    use crate::system_output::Endpoint;
    fn ep(id: &str, name: &str) -> Endpoint {
        Endpoint {
            id: id.into(),
            name: name.into(),
            selected: false,
        }
    }
    #[test]
    fn microphone_replug_new_instance() {
        let list = vec![
            ep("new", "Microphone (5- Fantech Leviosa)"),
            ep("other", "Microphone (Voicemod)"),
        ];
        assert_eq!(
            resolve_input(&list, "Microphone (4- Fantech Leviosa)")
                .unwrap()
                .id,
            "new"
        );
        assert_eq!(
            resolve_input(&list, "Microphone (Fantech Leviosa)")
                .unwrap()
                .id,
            "new"
        );
        assert!(resolve_input(&list, "Microphone (HyperX QuadCast S)").is_none());
    }
    #[test]
    fn microphone_exact_match_and_ambiguity() {
        let list = vec![
            ep("a", "Microphone (5- Fantech Leviosa)"),
            ep("b", "Microphone (6- Fantech Leviosa)"),
        ];
        assert_eq!(
            resolve_input(&list, "Microphone (5- Fantech Leviosa)")
                .unwrap()
                .id,
            "a"
        );
        assert!(resolve_input(&list, "Microphone (4- Fantech Leviosa)").is_none());
        assert!(
            resolve_input(
                &[
                    ep("a", "Microphone (Fantech Leviosa)"),
                    ep("b", "Microphone (Fantech Leviosa)")
                ],
                "Microphone (Fantech Leviosa)"
            )
            .is_none()
        );
    }
    #[test]
    fn microphone_does_not_match_different_models_or_endpoint_kind() {
        let list = vec![
            ep("a", "Microphone (5- Fantech Leviosa Pro)"),
            ep("b", "Headset (5- Fantech Leviosa)"),
        ];
        assert!(resolve_input(&list, "Microphone (4- Fantech Leviosa)").is_none());
        assert!(resolve_input(&[], "Microphone (4- Fantech Leviosa)").is_none());
    }
    #[test]
    fn watchdog_requires_capture_playback_and_filter_progress() {
        let previous = [10, 20, 30, 0, 0];
        assert!(audio_fault(previous, [11, 21, 31, 0, 0], &mut 0).is_none());
        for stalled in [[10, 21, 31, 0, 0], [11, 20, 31, 0, 0], [11, 21, 30, 0, 0]] {
            assert!(audio_fault(previous, stalled, &mut 0).is_some());
        }
    }

    #[test]
    fn watchdog_recovers_sustained_gaps_even_when_callbacks_keep_running() {
        for bad_counter in [3, 4] {
            let mut windows = 0;
            let mut previous = [0; 5];
            for window in 1..=2 {
                let mut current = previous;
                current[0] += 96_000;
                current[1] += 96_000;
                current[2] += 200;
                current[bad_counter] += 2_400;
                assert_eq!(
                    audio_fault(previous, current, &mut windows).is_some(),
                    window == 2
                );
                previous = current;
            }
        }
    }

    #[test]
    fn watchdog_allows_buffering_and_transient_delay_changes() {
        let mut windows = 0;
        let initial = [96_000, 96_000, 200, 0, 0];
        assert!(audio_fault([0; 5], initial, &mut windows).is_none());
        let gap = [192_000, 192_000, 400, 9_600, 0];
        assert!(audio_fault(initial, gap, &mut windows).is_none());
        let recovered = [288_000, 288_000, 600, 9_600, 0];
        assert!(audio_fault(gap, recovered, &mut windows).is_none());
        assert_eq!(windows, 0);
        let occasional = [384_000, 384_000, 800, 9_610, 10];
        assert!(audio_fault(recovered, occasional, &mut windows).is_none());
    }
}
