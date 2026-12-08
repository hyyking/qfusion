//! Persistent client audio settings.

use std::path::Path;

use serde::{Deserialize, Serialize};

/// Default reverb amount, preserving the raycast-derived reverb at full strength.
pub const DEFAULT_REVERB_AMOUNT: f32 = 1.0;

fn valid_setting(value: f32) -> bool {
    value.is_finite() && (0.0..=1.0).contains(&value)
}

/// User-selected master volume, expressed as a gain from `0.0` to `1.0`.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioSettings {
    /// Master gain applied to all client sounds.
    pub master_volume: f32,
    /// Scale applied to the raycast-derived reverb send.
    pub reverb_amount: f32,
}

impl Default for AudioSettings {
    fn default() -> Self {
        Self {
            master_volume: qf_audio::system::DEFAULT_MASTER_VOLUME,
            reverb_amount: DEFAULT_REVERB_AMOUNT,
        }
    }
}

impl AudioSettings {
    /// Load settings from a TOML file, reporting invalid data or read errors.
    ///
    /// A missing file uses the default without a warning.
    pub fn load(path: &Path) -> (Self, Option<String>) {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return (Self::default(), None);
            }
            Err(error) => {
                return (
                    Self::default(),
                    Some(format!("{}: {error}", path.display())),
                );
            }
        };
        match toml::from_str::<Self>(&text) {
            Ok(settings) if valid_setting(settings.master_volume) => {
                if valid_setting(settings.reverb_amount) {
                    (settings, None)
                } else {
                    (
                        Self::default(),
                        Some(format!(
                            "{}: reverb_amount must be between 0.0 and 1.0",
                            path.display()
                        )),
                    )
                }
            }
            Ok(_) => (
                Self::default(),
                Some(format!(
                    "{}: master_volume must be between 0.0 and 1.0",
                    path.display()
                )),
            ),
            Err(error) => (
                Self::default(),
                Some(format!("{}: {error}", path.display())),
            ),
        }
    }

    /// Write settings as TOML, creating the parent directory if necessary.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if !valid_setting(self.master_volume) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "master_volume must be between 0.0 and 1.0",
            ));
        }
        if !valid_setting(self.reverb_amount) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "reverb_amount must be between 0.0 and 1.0",
            ));
        }
        let text =
            toml::to_string(self).map_err(|error| std::io::Error::other(error.to_string()))?;
        if let Some(dir) = path.parent().filter(|dir| !dir.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(path, text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_round_trip_and_invalid_values_are_reported() {
        let path = std::env::temp_dir().join(format!(
            "qf-audio-settings-{}-{}.toml",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        assert_eq!(AudioSettings::load(&path), (AudioSettings::default(), None));

        for (master_volume, reverb_amount) in [(0.0, 0.0), (0.35, 0.65), (1.0, 1.0)] {
            let settings = AudioSettings {
                master_volume,
                reverb_amount,
            };
            settings.save(&path).unwrap();
            assert_eq!(AudioSettings::load(&path), (settings, None));
        }

        std::fs::write(&path, "master_volume = 0.35\n").unwrap();
        assert_eq!(
            AudioSettings::load(&path),
            (
                AudioSettings {
                    master_volume: 0.35,
                    ..AudioSettings::default()
                },
                None
            )
        );

        for value in ["-0.1", "1.1", "nan", "inf", "\"loud\""] {
            std::fs::write(&path, format!("master_volume = {value}\n")).unwrap();
            let (loaded, warning) = AudioSettings::load(&path);
            assert_eq!(loaded, AudioSettings::default());
            assert!(
                warning.is_some(),
                "invalid master volume {value} was not reported"
            );

            std::fs::write(&path, format!("reverb_amount = {value}\n")).unwrap();
            let (loaded, warning) = AudioSettings::load(&path);
            assert_eq!(loaded, AudioSettings::default());
            assert!(
                warning.is_some(),
                "invalid reverb amount {value} was not reported"
            );
        }
        assert!(
            (AudioSettings {
                reverb_amount: 1.1,
                ..AudioSettings::default()
            })
            .save(&path)
            .is_err()
        );
        std::fs::remove_file(path).unwrap();
    }
}
