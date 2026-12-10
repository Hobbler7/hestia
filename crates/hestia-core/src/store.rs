//! On-disk state: the client identity, known hosts and settings, as JSON files
//! in one data directory (XDG data dir on Linux, the app's internal storage
//! on Android).

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::HostRecord;
use crate::appearance::Appearance;
use crate::settings::StreamSettings;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredIdentity {
    pub unique_id: String,
    pub certificate_pem: String,
    pub private_key_pem: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct StoredHosts {
    pub hosts: Vec<HostRecord>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AppearanceTheme {
    Daylight,
    Midnight,
    Electric,
    FrostedGlass,
    Blue,
    DarkRainbow,
    #[default]
    #[serde(other)]
    Hearth,
}

impl AppearanceTheme {
    /// The order of the theme choices in Settings and the matching Slint palettes.
    pub const ALL: [Self; 7] = [
        Self::Hearth,
        Self::Daylight,
        Self::Midnight,
        Self::Electric,
        Self::FrostedGlass,
        Self::Blue,
        Self::DarkRainbow,
    ];

    pub fn index(self) -> usize {
        Self::ALL.iter().position(|&theme| theme == self).unwrap_or(0)
    }
}

/// Settings → Debug, unlocked by tapping About seven times. Device-wide,
/// never part of a host's settings.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DebugOptions {
    /// The Debug section shows in Settings.
    pub unlocked: bool,
    /// The app log and stream reports keep every library's Debug lines.
    pub verbose_log: bool,
}

#[derive(Debug, Clone)]
pub struct Store {
    dir: PathBuf,
}

impl Store {
    pub fn open(dir: impl Into<PathBuf>) -> io::Result<Self> {
        let dir = dir.into();
        create_private_dir(&dir)?;
        Ok(Self { dir })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn read<T: DeserializeOwned>(&self, name: &str) -> io::Result<Option<T>> {
        let path = self.dir.join(name);
        match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map(Some)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("{}: {e}", path.display()))),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Writes atomically (temp file + rename) so a crash never leaves a
    /// half-written host list behind. The temp file is private to this user
    /// from the moment it exists, before the content (for `identity.json`, the
    /// client's private key) is written to it.
    fn write<T: Serialize>(&self, name: &str, value: &T) -> io::Result<()> {
        let path = self.dir.join(name);
        let tmp = self.dir.join(format!(".{name}.tmp"));
        let json = serde_json::to_vec_pretty(value).map_err(io::Error::other)?;
        let mut file = create_private_file(&tmp)?;
        file.write_all(&json)?;
        drop(file);
        fs::rename(&tmp, &path)
    }

    pub fn load_identity(&self) -> io::Result<Option<StoredIdentity>> {
        self.read("identity.json")
    }

    pub fn save_identity(&self, identity: &StoredIdentity) -> io::Result<()> {
        self.write("identity.json", identity)
    }

    pub fn load_hosts(&self) -> io::Result<Vec<HostRecord>> {
        Ok(self.read::<StoredHosts>("hosts.json")?.unwrap_or_default().hosts)
    }

    pub fn save_hosts(&self, hosts: &[HostRecord]) -> io::Result<()> {
        self.write("hosts.json", &StoredHosts { hosts: hosts.to_vec() })
    }

    pub fn load_settings(&self) -> io::Result<StreamSettings> {
        Ok(self.read("settings.json")?.unwrap_or_default())
    }

    pub fn save_settings(&self, settings: &StreamSettings) -> io::Result<()> {
        self.write("settings.json", settings)
    }

    pub fn load_theme(&self) -> io::Result<AppearanceTheme> {
        Ok(self.load_appearance()?.theme)
    }

    pub fn save_theme(&self, theme: AppearanceTheme) -> io::Result<()> {
        let mut appearance = self.load_appearance()?;
        appearance.theme = theme;
        appearance.active_pack = None;
        self.save_appearance(&appearance)
    }

    pub fn load_appearance(&self) -> io::Result<Appearance> {
        Ok(self.read("appearance.json")?.unwrap_or_default())
    }

    pub fn save_appearance(&self, appearance: &Appearance) -> io::Result<()> {
        self.write("appearance.json", appearance)
    }

    pub fn load_debug_options(&self) -> io::Result<DebugOptions> {
        Ok(self.read("debug.json")?.unwrap_or_default())
    }

    pub fn save_debug_options(&self, options: &DebugOptions) -> io::Result<()> {
        self.write("debug.json", options)
    }

    pub fn load_profiles(&self) -> io::Result<Vec<crate::profiles::StreamProfile>> {
        Ok(self.read("profiles.json")?.unwrap_or_default())
    }

    /// The device-wide profiles from before each host had its own, once
    /// they're copied to the hosts: renamed to `profiles.legacy.json` (kept,
    /// and never copied again). No file: nothing to do.
    pub fn archive_legacy_profiles(&self) -> io::Result<()> {
        match fs::rename(self.dir.join("profiles.json"), self.dir.join("profiles.legacy.json")) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            done => done,
        }
    }
}

/// The data directory, readable by this user only (0700). A directory left
/// open by an older build is tightened; if that fails it is logged, so it
/// can't stop the app from starting.
#[cfg(unix)]
fn create_private_dir(dir: &Path) -> io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    if let Some(parent) = dir.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }
    match fs::DirBuilder::new().mode(0o700).create(dir) {
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists && dir.is_dir() => {}
        result => return result,
    }
    let mode = fs::metadata(dir)?.permissions().mode();
    if mode & 0o077 != 0
        && let Err(e) = fs::set_permissions(dir, fs::Permissions::from_mode(mode & 0o700))
    {
        log::warn!("could not make {} private: {e}", dir.display());
    }
    Ok(())
}

#[cfg(not(unix))]
fn create_private_dir(dir: &Path) -> io::Result<()> {
    fs::create_dir_all(dir)
}

/// Opens `path` for writing, empty, readable by this user only (0600) from
/// the moment it exists. A temp file left behind by an older build with wider
/// permissions keeps its mode on open, so it is tightened before anything is
/// written to it.
#[cfg(unix)]
fn create_private_file(path: &Path) -> io::Result<fs::File> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?;
    file.set_permissions(fs::Permissions::from_mode(0o600))?;
    Ok(file)
}

#[cfg(not(unix))]
fn create_private_file(path: &Path) -> io::Result<fs::File> {
    fs::File::create(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn theme_defaults_to_hearth_and_survives_reopening_the_store() {
        let dir = std::env::temp_dir().join(format!("hestia-appearance-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let store = Store::open(&dir).unwrap();
        assert_eq!(store.load_theme().unwrap(), AppearanceTheme::Hearth);
        for theme in AppearanceTheme::ALL {
            store.save_theme(theme).unwrap();
            assert_eq!(Store::open(&dir).unwrap().load_theme().unwrap(), theme);
        }
        fs::write(dir.join("appearance.json"), r#"{"theme":"future-theme"}"#).unwrap();
        assert_eq!(store.load_theme().unwrap(), AppearanceTheme::Hearth);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn debug_options_default_off_and_round_trip() {
        let dir = std::env::temp_dir().join(format!("hestia-store-debug-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let store = Store::open(&dir).unwrap();
        assert_eq!(store.load_debug_options().unwrap(), DebugOptions::default());
        let on = DebugOptions {
            unlocked: true,
            verbose_log: true,
        };
        store.save_debug_options(&on).unwrap();
        assert_eq!(store.load_debug_options().unwrap(), on);
        // A file from an older build, without the newer fields.
        fs::write(dir.join("debug.json"), br#"{"unlocked": true}"#).unwrap();
        assert_eq!(
            store.load_debug_options().unwrap(),
            DebugOptions {
                unlocked: true,
                verbose_log: false
            }
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn data_dir_and_files_are_private_to_the_user() {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        let dir = std::env::temp_dir().join(format!("hestia-store-modes-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let store = Store::open(dir.join("data")).unwrap();
        assert_eq!(mode(store.dir()), 0o700);
        store.save_debug_options(&DebugOptions::default()).unwrap();
        assert_eq!(mode(&store.dir().join("debug.json")), 0o600);

        // Left open by an older build: a 0755 directory and a stale 0644 temp file.
        fs::set_permissions(store.dir(), fs::Permissions::from_mode(0o755)).unwrap();
        let tmp = store.dir().join(".hosts.json.tmp");
        fs::write(&tmp, b"stale").unwrap();
        fs::set_permissions(&tmp, fs::Permissions::from_mode(0o644)).unwrap();
        let store = Store::open(store.dir()).unwrap();
        assert_eq!(mode(store.dir()), 0o700);
        store.save_hosts(&[]).unwrap();
        assert_eq!(mode(&store.dir().join("hosts.json")), 0o600);
        assert!(store.load_hosts().unwrap().is_empty());
        let _ = fs::remove_dir_all(&dir);
    }
}
