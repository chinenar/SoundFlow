//! Monitor gain belongs to the capture endpoint, regardless of how it was
//! selected. No capture volume or Windows device setting is changed here.
use crate::{audio, config::Config, system_output::Endpoint};
use serde::{Deserialize, Serialize};
use std::sync::{
    Arc,
    atomic::{AtomicU32, Ordering},
};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mic {
    pub id: String,
    pub name: String,
}
impl From<&Endpoint> for Mic {
    fn from(e: &Endpoint) -> Self {
        Self {
            id: e.id.clone(),
            name: e.name.clone(),
        }
    }
}

impl Mic {
    pub fn resolve(&self, inputs: &[Endpoint]) -> Option<Self> {
        inputs
            .iter()
            .find(|e| e.id == self.id)
            .map(Self::from)
            .or_else(|| {
                audio::resolve_input(inputs, &self.name)
                    .as_ref()
                    .map(Self::from)
            })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Level {
    pub mic: Mic,
    pub percent: u32,
}

impl Config {
    pub fn fixed_mic(&self) -> Option<Mic> {
        self.input_device.as_ref().map(|name| Mic {
            id: self.input_endpoint_id.clone().unwrap_or_default(),
            name: name.clone(),
        })
    }

    pub fn select_mic(&mut self, mic: Option<&Mic>) {
        self.input_device = mic.map(|m| m.name.clone());
        self.input_endpoint_id = mic.filter(|m| !m.id.is_empty()).map(|m| m.id.clone());
    }

    // A changed USB port can assign a new endpoint ID and instance number.
    // Migrate only if there is one candidate in BOTH history and live devices.
    fn previous_level(&self, mic: &Mic, inputs: &[Endpoint]) -> Option<usize> {
        if let Some(i) = self
            .monitor_levels
            .iter()
            .position(|v| v.mic.id == mic.id && (!mic.id.is_empty() || v.mic.name == mic.name))
        {
            return Some(i);
        }
        let model = audio::microphone_model(&mic.name);
        let mut saved = self
            .monitor_levels
            .iter()
            .enumerate()
            .filter(|(_, v)| audio::microphone_model(&v.mic.name) == model);
        let (i, old) = saved.next()?;
        if saved.next().is_some() || inputs.iter().any(|e| e.id == old.mic.id) {
            return None;
        }
        let mut connected = inputs
            .iter()
            .filter(|e| audio::microphone_model(&e.name) == model);
        if connected.next()?.id == mic.id && connected.next().is_none() {
            Some(i)
        } else {
            None
        }
    }
}

#[derive(Default)]
pub struct Levels {
    current: Option<Mic>,
    // A newly opened stream starts silent until the UI assigns the right mic's
    // volume. A late event from an older stream cannot inherit a new mic's gain.
    stream: Option<(String, Arc<AtomicU32>)>,
}

impl Levels {
    pub fn sync(&mut self, config: &mut Config, inputs: &[Endpoint]) -> bool {
        let fixed = config.fixed_mic();
        let current = match fixed.as_ref() {
            Some(mic) => mic.resolve(inputs).or_else(|| fixed.clone()),
            None => inputs.iter().find(|e| e.selected).map(Mic::from),
        };
        self.current = current;
        let Some(mic) = self.current.as_ref() else {
            return false;
        };
        let mut dirty = false;
        if fixed.is_some() && fixed.as_ref() != Some(mic) {
            config.select_mic(Some(mic));
            dirty = true;
        }
        let index = match config.previous_level(mic, inputs) {
            Some(i) => i,
            None => {
                // Pre-0.2.1 had a single volume. Only its selected mic inherits it.
                let legacy = config.monitor_levels.is_empty();
                let percent = if legacy {
                    config.volume_percent.min(200)
                } else {
                    100
                };
                config.monitor_levels.push(Level {
                    mic: mic.clone(),
                    percent,
                });
                dirty = true;
                config.monitor_levels.len() - 1
            }
        };
        let level = &mut config.monitor_levels[index];
        if level.mic != *mic || level.percent > 200 {
            level.mic = mic.clone();
            level.percent = level.percent.min(200);
            dirty = true;
        }
        dirty |= config.volume_percent != level.percent;
        config.volume_percent = level.percent;
        dirty
    }

    pub fn set(&self, config: &mut Config, percent: u32) {
        config.volume_percent = percent.min(200);
        if let Some(mic) = &self.current
            && let Some(level) = config.monitor_levels.iter_mut().find(|v| &v.mic == mic)
        {
            level.percent = config.volume_percent;
        }
    }

    pub fn connect(&mut self, id: String, gain: Arc<AtomicU32>) {
        self.disconnect();
        self.stream = Some((id, gain));
    }
    pub fn disconnect(&mut self) {
        if let Some((_, gain)) = self.stream.take() {
            gain.store(0, Ordering::Relaxed);
        }
    }
    pub fn apply(&self, gain: f32) {
        if let Some((id, output)) = &self.stream {
            let matches = self.current.as_ref().is_some_and(|m| &m.id == id);
            output.store(if matches { gain.to_bits() } else { 0 }, Ordering::Relaxed);
        }
    }
    pub fn muted(&self) -> bool {
        self.stream
            .as_ref()
            .is_none_or(|(_, v)| v.load(Ordering::Relaxed) == 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ep(id: &str, name: &str, selected: bool) -> Endpoint {
        Endpoint {
            id: id.into(),
            name: name.into(),
            selected,
        }
    }

    fn select(levels: &mut Levels, c: &mut Config, inputs: &[Endpoint], index: usize) {
        c.select_mic(Some(&Mic::from(&inputs[index])));
        levels.sync(c, inputs);
    }

    #[test]
    fn legacy_volume_only_migrates_to_the_previously_selected_mic() {
        let mut c: Config = toml::from_str("volume_percent = 137\ninput_device = \"USB microphone\"\ndelay_ms = 19\n[link]\nvolume = 60").unwrap();
        let devices = [ep("a", "USB microphone", false), ep("b", "Webcam", true)];
        let mut levels = Levels::default();
        assert!(levels.sync(&mut c, &devices));
        assert_eq!(c.volume_percent, 137);
        assert_eq!(c.input_endpoint_id.as_deref(), Some("a"));
        select(&mut levels, &mut c, &devices, 1);
        assert_eq!(c.volume_percent, 100);
        levels.set(&mut c, 41);
        let saved = toml::to_string_pretty(&c).unwrap();
        let mut c: Config = toml::from_str(&saved).unwrap();
        let mut levels = Levels::default();
        assert!(!levels.sync(&mut c, &devices));
        assert_eq!(c.volume_percent, 41);
        select(&mut levels, &mut c, &devices, 0);
        assert_eq!(c.volume_percent, 137);
        assert_eq!((c.delay_ms, c.link.volume), (19, 60));
        assert_eq!(c.monitor_levels.len(), 2);
    }

    #[test]
    fn windows_default_and_explicit_selection_share_the_same_endpoint_level() {
        let mut c = Config::default();
        let mut levels = Levels::default();
        let mut devices = [ep("a", "USB", true), ep("b", "Webcam", false)];
        levels.sync(&mut c, &devices);
        levels.set(&mut c, 0);
        devices[0].selected = false;
        devices[1].selected = true;
        levels.sync(&mut c, &devices);
        assert!(c.fixed_mic().is_none());
        assert_eq!(c.volume_percent, 100);
        levels.set(&mut c, 240);
        assert_eq!(c.volume_percent, 200);
        select(&mut levels, &mut c, &devices, 0);
        assert_eq!(c.volume_percent, 0);
        c.select_mic(None);
        levels.sync(&mut c, &devices);
        assert_eq!(c.volume_percent, 200);
        assert_eq!(c.monitor_levels.len(), 2);
    }

    #[test]
    fn duplicate_names_do_not_share_settings_even_after_reordering() {
        let mut c = Config::default();
        let mut levels = Levels::default();
        let mut devices = [ep("A", "Same mic", true), ep("B", "Same mic", false)];
        select(&mut levels, &mut c, &devices, 0);
        levels.set(&mut c, 153);
        select(&mut levels, &mut c, &devices, 1);
        assert_eq!(c.volume_percent, 100);
        levels.set(&mut c, 24);
        devices.reverse();
        levels.sync(&mut c, &devices);
        assert_eq!(c.volume_percent, 24);
        select(&mut levels, &mut c, &devices, 1);
        assert_eq!(c.volume_percent, 153);
        let third = [ep("C", "Same mic", true)];
        select(&mut levels, &mut c, &third, 0);
        assert_eq!(c.volume_percent, 100);
        assert_eq!(c.monitor_levels.len(), 3);
    }

    #[test]
    fn same_id_after_rename_and_unique_usb_replug_retain_volume() {
        let mut c = Config::default();
        let mut levels = Levels::default();
        select(&mut levels, &mut c, &[ep("orig", "Old name", true)], 0);
        levels.set(&mut c, 62);
        levels.sync(
            &mut c,
            &[ep("orig", "Microphone (4- Fantech Leviosa)", true)],
        );
        assert_eq!(c.volume_percent, 62);
        levels.sync(&mut c, &[]);
        levels.sync(
            &mut c,
            &[ep("new", "Microphone (5- Fantech Leviosa)", true)],
        );
        assert_eq!(c.volume_percent, 62);
        assert_eq!(c.monitor_levels.len(), 1);
        assert_eq!(c.input_endpoint_id.as_deref(), Some("new"));
        assert_eq!(c.monitor_levels[0].mic.id, "new");
    }

    #[test]
    fn ambiguous_usb_models_never_inherit_a_boost() {
        let mut c = Config::default();
        let mut levels = Levels::default();
        select(&mut levels, &mut c, &[ep("A", "Mic (2- Test)", false)], 0);
        levels.set(&mut c, 199);
        let devices = [
            ep("B", "Mic (3- Test)", false),
            ep("C", "Mic (4- Test)", true),
        ];
        assert!(c.fixed_mic().unwrap().resolve(&devices).is_none());
        select(&mut levels, &mut c, &devices, 0);
        assert_eq!(c.volume_percent, 100);
    }

    #[test]
    fn no_default_while_unplugged_does_not_overwrite_previous_mic() {
        let mut c = Config::default();
        let mut levels = Levels::default();
        let devices = [ep("a", "USB", true)];
        levels.sync(&mut c, &devices);
        levels.set(&mut c, 88);
        levels.sync(&mut c, &[]);
        levels.set(&mut c, 39);
        levels.sync(&mut c, &devices);
        assert_eq!(c.volume_percent, 88);
    }

    #[test]
    fn wrong_or_retired_stream_never_receives_next_microphones_gain() {
        let mut c = Config::default();
        let mut levels = Levels::default();
        let devices = [ep("a", "Headset", false), ep("b", "Desk", true)];
        select(&mut levels, &mut c, &devices, 0);
        let a = Arc::new(AtomicU32::new(0));
        let b = Arc::new(AtomicU32::new(0));
        levels.connect("a".into(), a.clone());
        levels.apply(0.4);
        assert_eq!(a.load(Ordering::Relaxed), 0.4f32.to_bits());
        select(&mut levels, &mut c, &devices, 1);
        levels.apply(1.8);
        assert!(levels.muted());
        levels.connect("b".into(), b.clone());
        assert!(levels.muted());
        levels.apply(1.8);
        assert_eq!(a.load(Ordering::Relaxed), 0);
        assert_eq!(b.load(Ordering::Relaxed), 1.8f32.to_bits());
        levels.disconnect();
        assert_eq!(b.load(Ordering::Relaxed), 0);
    }
}
