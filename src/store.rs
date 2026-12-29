//! Presets and app settings, kept as readable JSON in the user's config folder.

use crate::radio::{ModeSet, Param};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Preset {
    pub name: String,
    pub frequency: u64,
    pub mode: ModeSet,
    /// Filter width step. Absent in FM, where it is fixed.
    pub width: Option<u8>,
    pub settings: BTreeMap<Param, u16>,
}

impl Preset {
    /// What a preset remembers. Volume stays wherever the operator has it.
    pub const SETTINGS: [Param; 11] = [
        Param::Attenuator,
        Param::Preamp,
        Param::Agc,
        Param::Nb,
        Param::NbLevel,
        Param::Nr,
        Param::NrLevel,
        Param::AutoNotch,
        Param::RfGain,
        Param::Squelch,
        Param::Power,
    ];
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// A port the user picked. `None` finds the radio automatically.
    pub port: Option<String>,
    /// The speed that last worked, tried first next time.
    pub baud: Option<u32>,
    /// A sound input the user picked for Morse. `None` uses the radio's own.
    pub audio: Option<String>,
}

pub struct Store {
    dir: PathBuf,
}

impl Store {
    pub fn open() -> Store {
        let dir = std::env::var_os("IC7300_DATA_DIR").map(PathBuf::from).unwrap_or_else(|| {
            directories::ProjectDirs::from("", "", "IC-7300 Controller")
                .map_or_else(|| PathBuf::from("."), |d| d.config_dir().to_path_buf())
        });
        Store { dir }
    }

    pub fn at(dir: impl Into<PathBuf>) -> Store {
        Store { dir: dir.into() }
    }

    /// Returns the presets sorted by frequency. An unreadable file is set aside, not overwritten.
    pub fn presets(&self) -> (Vec<Preset>, Option<String>) {
        let path = self.dir.join("presets.json");
        match load::<Vec<Preset>>(&path) {
            Ok(mut presets) => {
                sort(&mut presets);
                (presets, None)
            }
            Err(e) => {
                let kept = path.with_extension("unreadable.json");
                let _ = std::fs::rename(&path, &kept);
                (
                    Vec::new(),
                    Some(format!(
                        "Could not read your presets ({e}). The file was kept as {}.",
                        kept.display()
                    )),
                )
            }
        }
    }

    pub fn save_presets(&self, presets: &[Preset]) -> io::Result<()> {
        self.save("presets.json", &presets)
    }

    pub fn config(&self) -> Config {
        load(&self.dir.join("config.json")).unwrap_or_default()
    }

    pub fn save_config(&self, config: &Config) -> io::Result<()> {
        self.save("config.json", config)
    }

    fn save(&self, name: &str, value: &impl Serialize) -> io::Result<()> {
        std::fs::create_dir_all(&self.dir)?;
        // Write beside the file and swap it in, so a crash cannot leave half a file.
        let temp = self.dir.join(format!("{name}.tmp"));
        std::fs::write(&temp, serde_json::to_vec_pretty(value)?)?;
        std::fs::rename(temp, self.dir.join(name))
    }
}

pub fn sort(presets: &mut [Preset]) {
    presets.sort_by(|a, b| a.frequency.cmp(&b.frequency).then_with(|| a.name.cmp(&b.name)));
}

fn load<T: DeserializeOwned + Default>(path: &Path) -> io::Result<T> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(T::default()),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::radio::Mode;

    #[test]
    fn presets_survive_a_round_trip_and_bad_files_are_kept() {
        let dir = std::env::temp_dir().join(format!("ic7300-store-{}", std::process::id()));
        let store = Store::at(&dir);
        assert!(store.presets().0.is_empty());

        let preset = |name: &str, frequency| Preset {
            name: name.into(),
            frequency,
            mode: ModeSet { mode: Mode::Usb, data: true, filter: 1 },
            width: Some(34),
            settings: BTreeMap::from([(Param::Power, 64), (Param::Preamp, 1)]),
        };
        let (a, b) = (preset("FT8", 14_074_000), preset("40m", 7_074_000));
        store.save_presets(&[a.clone(), b.clone()]).unwrap();
        assert_eq!(store.presets().0, [b, a]);

        std::fs::write(dir.join("presets.json"), "not json").unwrap();
        assert!(store.presets().1.is_some());
        assert!(dir.join("presets.unreadable.json").exists());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
