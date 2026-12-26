use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum OutputMode {
    #[default]
    FollowSoundFlow,
    WindowsDefault,
    Fixed,
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum OutputChoice {
    #[default]
    FollowSoundFlow,
    WindowsDefault,
    Fixed {
        id: String,
        name: String,
    },
    LegacyName(String),
}
#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct Config {
    pub link: crate::mirror::Pair,
    pub delay_ms: u32,
    pub volume_percent: u32,
    pub input_device: Option<String>,
    pub input_endpoint_id: Option<String>,
    pub monitor_levels: Vec<crate::mic_levels::Level>,
    pub output_device: Option<String>,
    // None also supports migrating old configs with an explicit friendly name.
    pub output_mode: Option<OutputMode>,
    pub output_endpoint_id: Option<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            delay_ms: 0,
            link: crate::mirror::Pair::default(),
            volume_percent: 100,
            input_device: None,
            input_endpoint_id: None,
            monitor_levels: Vec::new(),
            output_device: None,
            output_mode: None,
            output_endpoint_id: None,
        }
    }
}

impl Config {
    pub fn output_choice(&self) -> OutputChoice {
        match self.output_mode {
            Some(OutputMode::FollowSoundFlow) => OutputChoice::FollowSoundFlow,
            Some(OutputMode::WindowsDefault) => OutputChoice::WindowsDefault,
            Some(OutputMode::Fixed) | None => match (&self.output_endpoint_id, &self.output_device)
            {
                (Some(id), name) => OutputChoice::Fixed {
                    id: id.clone(),
                    name: name.clone().unwrap_or_else(|| id.clone()),
                },
                (None, Some(name)) => OutputChoice::LegacyName(name.clone()),
                (None, None) if self.output_mode == Some(OutputMode::Fixed) => {
                    OutputChoice::LegacyName("Unavailable output".into())
                }
                (None, None) => OutputChoice::FollowSoundFlow,
            },
        }
    }
    pub fn set_output(&mut self, choice: &OutputChoice) {
        self.output_device = None;
        self.output_endpoint_id = None;
        self.output_mode = Some(match choice {
            OutputChoice::FollowSoundFlow => OutputMode::FollowSoundFlow,
            OutputChoice::WindowsDefault => OutputMode::WindowsDefault,
            OutputChoice::Fixed { id, name } => {
                self.output_endpoint_id = Some(id.clone());
                self.output_device = Some(name.clone());
                OutputMode::Fixed
            }
            OutputChoice::LegacyName(name) => {
                self.output_device = Some(name.clone());
                OutputMode::Fixed
            }
        });
    }
    pub fn path() -> Result<PathBuf> {
        Ok(dirs::config_dir()
            .context("finding the user's config directory")?
            .join("SoundFlow")
            .join("config.toml"))
    }

    pub fn load() -> Result<Self> {
        let path = Self::path()?;
        match std::fs::read_to_string(&path) {
            Ok(text) => {
                let config: Self =
                    toml::from_str(&text).context("parsing SoundFlow config.toml")?;
                Ok(config)
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let config = Self::default();
                config.save()?;
                Ok(config)
            }
            Err(error) => Err(error).context("reading SoundFlow config.toml"),
        }
    }

    pub fn save(&self) -> Result<()> {
        self.save_to(&Self::path()?)
    }

    fn save_to(&self, path: &Path) -> Result<()> {
        std::fs::create_dir_all(path.parent().unwrap())?;
        let temporary = path.with_extension("toml.tmp");
        std::fs::write(&temporary, toml::to_string_pretty(self)?)?;
        std::fs::rename(&temporary, path).context("saving SoundFlow config.toml")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn playback_mode_defaults_and_legacy_migration() {
        assert_eq!(
            toml::from_str::<Config>("").unwrap().output_choice(),
            OutputChoice::FollowSoundFlow
        );
        let mut c: Config = toml::from_str("output_device = \"Speakers\"").unwrap();
        assert_eq!(
            c.output_choice(),
            OutputChoice::LegacyName("Speakers".into())
        );
        for choice in [
            OutputChoice::FollowSoundFlow,
            OutputChoice::WindowsDefault,
            OutputChoice::Fixed {
                id: "endpoint-2".into(),
                name: "Speakers".into(),
            },
        ] {
            c.set_output(&choice);
            let reloaded: Config = toml::from_str(&toml::to_string(&c).unwrap()).unwrap();
            assert_eq!(reloaded.output_choice(), choice);
        }
    }
    #[test]
    fn saves_replace_existing_config_without_leaving_a_temporary_file() {
        let directory = std::env::temp_dir().join(format!(
            "soundflow-config-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let path = directory.join("config.toml");
        Config::default().save_to(&path).unwrap();
        let changed = Config {
            delay_ms: 375,
            volume_percent: 137,
            ..Config::default()
        };
        changed.save_to(&path).unwrap();
        assert_eq!(
            toml::from_str::<Config>(&std::fs::read_to_string(&path).unwrap()).unwrap(),
            changed
        );
        assert!(!path.with_extension("toml.tmp").exists());
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(directory).unwrap();
    }

    #[test]
    fn config_accepts_custom_nonnegative_integers() {
        let defaults: Config = toml::from_str("").unwrap();
        assert_eq!(defaults.delay_ms, 0);
        assert_eq!(defaults.volume_percent, 100);
        let partial: Config = toml::from_str("delay_ms = 75").unwrap();
        assert_eq!(partial.delay_ms, 75);
        assert_eq!(partial.volume_percent, 100);
        for delay_ms in [0, 1, 137, 200, 375, 1_000] {
            for volume_percent in [0, 1, 137, 200, 250] {
                let config = Config {
                    delay_ms,
                    volume_percent,
                    ..Config::default()
                };
                assert_eq!(
                    toml::from_str::<Config>(&toml::to_string(&config).unwrap()).unwrap(),
                    config
                );
            }
        }
        assert!(toml::from_str::<Config>("volume_percent = -25").is_err());
        assert!(toml::from_str::<Config>("delay_ms = -1").is_err());
    }
}
