//! Persistence for the devices the GUI has seen.
//!
//! Pairing material (KSC) and PDID stay in the daemon.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};

use crate::i18n::LanguagePreference;
use crate::state::{BlockedNotificationApp, DeviceInfo};
use crate::theme::ThemeMode;

/// The only source of paths for a workspace's reads and writes, including
/// deferred writes at shutdown. Tests supply their own directory.
#[derive(Clone)]
pub(crate) struct Store(pub(crate) PathBuf);

impl Store {
    pub(crate) fn user() -> Self {
        Self(oplus_connect_daemon::net_utils::config_dir().join("oppo-connect"))
    }

    /// Migrate the legacy cache without restoring stale live fields.
    pub(crate) fn load_known_devices(&self) -> Vec<DeviceInfo> {
        match load_vec_at(&self.0.join("known-devices.json")) {
            Ok(Some(mut devices)) => {
                normalize(&mut devices);
                devices
            }
            Ok(None) => match load_at(&self.0.join("last-device.json")) {
                Ok(Some(device)) => {
                    let mut devices = vec![device];
                    normalize(&mut devices);
                    devices
                }
                Ok(None) => Vec::new(),
                Err(error) => {
                    tracing::warn!("Cannot read legacy device cache: {}", error);
                    Vec::new()
                }
            },
            Err(error) => {
                tracing::warn!("Cannot read known device cache: {}", error);
                Vec::new()
            }
        }
    }
}

/// One writer owns the file. While an atomic replacement is in progress, only
/// the latest waiting snapshot matters (including an empty list after forget).
pub(crate) struct KnownDeviceWriter {
    pending: Arc<Mutex<Option<Vec<DeviceInfo>>>>,
    wake: Option<mpsc::SyncSender<()>>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl KnownDeviceWriter {
    pub(crate) fn new(store: &Store) -> Self {
        let path = store.0.join("known-devices.json");
        Self::start(move |devices| {
            if let Err(error) = save_vec_at(&path, devices) {
                tracing::warn!("Cannot persist known devices: {error}");
            }
        })
    }

    fn start(mut save: impl FnMut(&[DeviceInfo]) + Send + 'static) -> Self {
        let pending = Arc::new(Mutex::new(None::<Vec<DeviceInfo>>));
        let slot = Arc::clone(&pending);
        let (wake, rx) = mpsc::sync_channel(1);
        let worker = std::thread::spawn(move || {
            while rx.recv().is_ok() {
                let snapshot = slot.lock().unwrap().take();
                if let Some(devices) = snapshot {
                    save(&devices);
                }
            }
        });
        Self {
            pending,
            wake: Some(wake),
            worker: Some(worker),
        }
    }

    pub(crate) fn submit(&self, devices: &[DeviceInfo]) -> bool {
        let Some(wake) = &self.wake else { return false };
        let snapshot = devices.to_vec();
        *self.pending.lock().unwrap() = Some(snapshot);
        match wake.try_send(()) {
            Ok(()) | Err(mpsc::TrySendError::Full(())) => true,
            Err(mpsc::TrySendError::Disconnected(())) => {
                tracing::warn!("Known device writer stopped");
                false
            }
        }
    }

    pub(crate) fn finish(&mut self) {
        self.wake.take();
        if let Some(worker) = self.worker.take()
            && worker.join().is_err()
        {
            tracing::error!("Known device writer failed during shutdown");
        }
    }
}

impl Drop for KnownDeviceWriter {
    fn drop(&mut self) {
        self.finish();
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
struct CastSettings {
    #[serde(default = "default_true")]
    audio: bool,
    #[serde(default = "default_true")]
    input: bool,
    #[serde(default = "default_true")]
    h265: bool,
}

fn default_true() -> bool {
    true
}

impl Store {
    /// Defaults stay enabled when the file is missing or unreadable.
    pub(crate) fn load_cast_settings(&self) -> (bool, bool, bool) {
        match fs::read(self.0.join("cast-settings.json")) {
            Ok(bytes) => match serde_json::from_slice::<CastSettings>(&bytes) {
                Ok(settings) => (settings.audio, settings.input, settings.h265),
                Err(error) => {
                    tracing::warn!("Cannot parse cast settings: {}", error);
                    (true, true, true)
                }
            },
            Err(_) => (true, true, true),
        }
    }

    pub(crate) fn save_cast_settings(
        &self,
        audio: bool,
        input: bool,
        h265: bool,
    ) -> io::Result<()> {
        let settings = CastSettings { audio, input, h265 };
        let bytes = serde_json::to_vec_pretty(&settings).map_err(io::Error::other)?;
        save_bytes(&self.0.join("cast-settings.json"), &bytes)
    }
}

pub const FPS_MIN: u32 = 1;
pub const FPS_MAX: u32 = 144;
pub const BITRATE_MIN: u32 = 500;
pub const BITRATE_MAX: u32 = 50_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct ExpandCastSettings {
    pub fps: u32,
    pub bitrate_kbps: u32,
    pub adaptive_bitrate: bool,
}

impl Default for ExpandCastSettings {
    fn default() -> Self {
        Self {
            fps: 30,
            bitrate_kbps: 6000,
            adaptive_bitrate: true,
        }
    }
}

impl ExpandCastSettings {
    pub fn is_valid(self) -> bool {
        (FPS_MIN..=FPS_MAX).contains(&self.fps)
            && (BITRATE_MIN..=BITRATE_MAX).contains(&self.bitrate_kbps)
    }
}

fn load_expand_cast_settings_at(path: &Path) -> ExpandCastSettings {
    fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<ExpandCastSettings>(&bytes).ok())
        .filter(|settings| settings.is_valid())
        .unwrap_or_default()
}

fn save_expand_cast_settings_at(path: &Path, settings: ExpandCastSettings) -> io::Result<()> {
    if !settings.is_valid() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid tablet sharing settings",
        ));
    }
    let bytes = serde_json::to_vec_pretty(&settings).map_err(io::Error::other)?;
    save_bytes(path, &bytes)
}

impl Store {
    pub(crate) fn load_expand_cast_settings(&self) -> ExpandCastSettings {
        load_expand_cast_settings_at(&self.0.join("expand-cast-settings.json"))
    }

    pub(crate) fn save_expand_cast_settings(&self, settings: ExpandCastSettings) -> io::Result<()> {
        save_expand_cast_settings_at(&self.0.join("expand-cast-settings.json"), settings)
    }
}

#[derive(Default, serde::Serialize, serde::Deserialize)]
struct KmsSettings {
    #[serde(default)]
    exit_direction: crate::kms_settings::ExitDirection,
}

impl Store {
    pub(crate) fn load_kms_direction(&self) -> crate::kms_settings::ExitDirection {
        fs::read(self.0.join("kms-settings.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<KmsSettings>(&bytes).ok())
            .unwrap_or_default()
            .exit_direction
    }

    pub(crate) fn save_kms_direction(
        &self,
        exit_direction: crate::kms_settings::ExitDirection,
    ) -> io::Result<()> {
        let bytes =
            serde_json::to_vec_pretty(&KmsSettings { exit_direction }).map_err(io::Error::other)?;
        save_bytes(&self.0.join("kms-settings.json"), &bytes)
    }
}

fn load_language_preference_at(path: &Path) -> LanguagePreference {
    fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn save_language_preference_at(path: &Path, preference: LanguagePreference) -> io::Result<()> {
    let bytes = serde_json::to_vec(&preference).map_err(io::Error::other)?;
    save_bytes(path, &bytes)
}

impl Store {
    pub(crate) fn load_language_preference(&self) -> LanguagePreference {
        load_language_preference_at(&self.0.join("language-settings.json"))
    }

    pub(crate) fn save_language_preference(
        &self,
        preference: LanguagePreference,
    ) -> io::Result<()> {
        save_language_preference_at(&self.0.join("language-settings.json"), preference)
    }
}

const MAX_NOTIFICATION_BLOCKLIST: usize = 256;
const MAX_NOTIFICATION_PACKAGE_LEN: usize = 256;

fn load_notification_blocklist_at(path: &Path) -> Vec<BlockedNotificationApp> {
    let apps: Vec<BlockedNotificationApp> = fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    let mut seen = std::collections::HashSet::new();
    apps.into_iter()
        .filter_map(|mut app| {
            app.package =
                oplus_connect_daemon::state::normalize_notification_package_name(&app.package);
            if app.package.is_empty()
                || app.package.len() > MAX_NOTIFICATION_PACKAGE_LEN
                || app.package.chars().any(char::is_control)
                || !seen.insert(app.package.clone())
            {
                return None;
            }
            Some(app)
        })
        .take(MAX_NOTIFICATION_BLOCKLIST)
        .collect()
}

fn save_notification_blocklist_at(
    path: &Path,
    blocklist: &[BlockedNotificationApp],
) -> io::Result<()> {
    let bytes = serde_json::to_vec_pretty(blocklist).map_err(io::Error::other)?;
    save_bytes(path, &bytes)
}

impl Store {
    pub(crate) fn load_notification_blocklist(&self) -> Vec<BlockedNotificationApp> {
        load_notification_blocklist_at(&self.0.join("notification-blocklist.json"))
    }

    pub(crate) fn save_notification_blocklist(
        &self,
        blocklist: &[BlockedNotificationApp],
    ) -> io::Result<()> {
        save_notification_blocklist_at(&self.0.join("notification-blocklist.json"), blocklist)
    }
}

#[derive(Default, serde::Serialize, serde::Deserialize)]
struct DownloadDirSettings {
    #[serde(default)]
    download_dir: Option<String>,
}

fn load_download_dir_at(path: &Path) -> Option<String> {
    fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<DownloadDirSettings>(&bytes).ok())
        .and_then(|settings| settings.download_dir)
        .filter(|dir| {
            oplus_connect_daemon::file_share::validate_download_dir(Path::new(dir)).is_ok()
        })
}

fn save_download_dir_at(path: &Path, download_dir: Option<&str>) -> io::Result<()> {
    if let Some(dir) = download_dir
        && let Err(error) = oplus_connect_daemon::file_share::validate_download_dir(Path::new(dir))
    {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, error));
    }
    let settings = DownloadDirSettings {
        download_dir: download_dir.map(str::to_string),
    };
    let bytes = serde_json::to_vec_pretty(&settings).map_err(io::Error::other)?;
    save_bytes(path, &bytes)
}

impl Store {
    pub(crate) fn load_download_dir(&self) -> Option<String> {
        load_download_dir_at(&self.0.join("download-dir-settings.json"))
    }

    pub(crate) fn save_download_dir(&self, download_dir: Option<&str>) -> io::Result<()> {
        save_download_dir_at(&self.0.join("download-dir-settings.json"), download_dir)
    }
}

fn load_theme_mode_at(path: &Path) -> ThemeMode {
    fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn save_theme_mode_at(path: &Path, mode: ThemeMode) -> io::Result<()> {
    let bytes = serde_json::to_vec(&mode).map_err(io::Error::other)?;
    save_bytes(path, &bytes)
}

impl Store {
    pub(crate) fn load_theme_mode(&self) -> ThemeMode {
        load_theme_mode_at(&self.0.join("theme-settings.json"))
    }

    pub(crate) fn save_theme_mode(&self, mode: ThemeMode) -> io::Result<()> {
        save_theme_mode_at(&self.0.join("theme-settings.json"), mode)
    }
}

fn normalize(devices: &mut Vec<DeviceInfo>) {
    let local = crate::state::LocalDeviceInfo::discover();
    devices.retain_mut(|device| local.sanitize_device(device));
    for device in devices {
        device.is_connected = false;
        device.battery = 0;
        device.is_charging = false;
    }
}

fn load_vec_at(path: &Path) -> io::Result<Option<Vec<DeviceInfo>>> {
    match fs::read(path) {
        Ok(bytes) => match serde_json::from_slice(&bytes) {
            // A corrupt cache must not stop the GUI from starting.
            Ok(devices) => Ok(Some(devices)),
            Err(error) => {
                tracing::warn!("Ignoring unreadable known device cache: {}", error);
                Ok(None)
            }
        },
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn load_at(path: &Path) -> io::Result<Option<DeviceInfo>> {
    match fs::read(path) {
        Ok(bytes) => match serde_json::from_slice(&bytes) {
            Ok(device) => Ok(Some(device)),
            Err(error) => {
                tracing::warn!("Ignoring unreadable last device cache: {}", error);
                Ok(None)
            }
        },
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn save_vec_at(path: &Path, devices: &[DeviceInfo]) -> io::Result<()> {
    let bytes = serde_json::to_vec_pretty(devices).map_err(io::Error::other)?;
    save_bytes(path, &bytes)
}

fn save_bytes(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let temp = path.with_extension(format!("json.{}.tmp", uuid::Uuid::new_v4()));
    let result = (|| {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&temp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        fs::rename(&temp, path)?;
        if let Some(dir) = path.parent() {
            fs::File::open(dir)?.sync_all()?;
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::DeviceKind;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn temp_path() -> PathBuf {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        std::env::temp_dir().join(format!(
            "oplus-connect-known-devices-{}-{}.json",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ))
    }

    #[test]
    fn notification_blocklist_round_trip() {
        let path = temp_path();
        assert!(load_notification_blocklist_at(&path).is_empty());
        let apps = vec![
            BlockedNotificationApp {
                package: "com.example.chat".into(),
                label: "Chat".into(),
                icon: Some("base64-icon".into()),
            },
            BlockedNotificationApp {
                package: "  ".into(),
                label: "Ignored".into(),
                icon: None,
            },
            BlockedNotificationApp {
                package: " COM.EXAMPLE.CHAT ".into(),
                label: "Duplicate".into(),
                icon: None,
            },
            BlockedNotificationApp {
                package: "bad\npkg".into(),
                label: "Control".into(),
                icon: None,
            },
            BlockedNotificationApp {
                package: "x".repeat(257),
                label: "TooLong".into(),
                icon: None,
            },
        ];
        save_notification_blocklist_at(&path, &apps).unwrap();
        assert_eq!(
            load_notification_blocklist_at(&path),
            vec![BlockedNotificationApp {
                package: "com.example.chat".into(),
                label: "Chat".into(),
                icon: Some("base64-icon".into()),
            }]
        );
        let many: Vec<BlockedNotificationApp> = (0..300)
            .map(|i| BlockedNotificationApp {
                package: format!("com.example.app{i}"),
                label: String::new(),
                icon: None,
            })
            .collect();
        save_notification_blocklist_at(&path, &many).unwrap();
        let loaded = load_notification_blocklist_at(&path);
        assert_eq!(loaded.len(), 256);
        assert_eq!(loaded[0].package, "com.example.app0");
        assert_eq!(loaded[255].package, "com.example.app255");
        fs::write(&path, b"not json").unwrap();
        assert!(load_notification_blocklist_at(&path).is_empty());
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn download_dir_round_trip_and_reset() {
        let path = temp_path();
        assert_eq!(load_download_dir_at(&path), None);
        assert!(save_download_dir_at(&path, Some("relative/path")).is_err());
        assert!(save_download_dir_at(&path, Some("/tmp/../etc")).is_err());
        assert!(save_download_dir_at(&path, Some("/tmp/bad\npath")).is_err());
        save_download_dir_at(&path, Some("/tmp/Received ")).unwrap();
        assert_eq!(
            load_download_dir_at(&path).as_deref(),
            Some("/tmp/Received ")
        );
        save_download_dir_at(&path, None).unwrap();
        assert_eq!(load_download_dir_at(&path), None);
        for raw in [
            br#"{"download_dir":"   "}"#.as_slice(),
            br#"{"download_dir":"relative/path"}"#.as_slice(),
            br#"{"download_dir":"/tmp/../etc"}"#.as_slice(),
            br#"{"download_dir":"/tmp/bad\npath"}"#.as_slice(),
            b"not json".as_slice(),
        ] {
            fs::write(&path, raw).unwrap();
            assert_eq!(load_download_dir_at(&path), None);
        }
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn language_preference_replaces_saved_value_and_defaults_to_system() {
        let path = temp_path();
        assert_eq!(
            load_language_preference_at(&path),
            LanguagePreference::System
        );
        for (preference, serialized) in [
            (LanguagePreference::English, "\"en\""),
            (LanguagePreference::SimplifiedChinese, "\"zh-CN\""),
            (LanguagePreference::System, "\"system\""),
        ] {
            save_language_preference_at(&path, preference).unwrap();
            assert_eq!(fs::read_to_string(&path).unwrap(), serialized);
            assert_eq!(load_language_preference_at(&path), preference);
        }
        fs::write(&path, b"\"unknown\"").unwrap();
        assert_eq!(
            load_language_preference_at(&path),
            LanguagePreference::System
        );
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn theme_mode_replaces_saved_value_and_defaults_to_system() {
        let path = temp_path();
        assert_eq!(load_theme_mode_at(&path), ThemeMode::System);
        for (mode, serialized) in [
            (ThemeMode::Light, "\"light\""),
            (ThemeMode::Dark, "\"dark\""),
            (ThemeMode::System, "\"system\""),
        ] {
            save_theme_mode_at(&path, mode).unwrap();
            assert_eq!(fs::read_to_string(&path).unwrap(), serialized);
            assert_eq!(load_theme_mode_at(&path), mode);
        }
        fs::write(&path, b"\"unknown\"").unwrap();
        assert_eq!(load_theme_mode_at(&path), ThemeMode::System);
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn expand_cast_settings_round_trip_and_reject_invalid_values() {
        let path = temp_path();
        assert_eq!(
            load_expand_cast_settings_at(&path),
            ExpandCastSettings::default()
        );
        let settings = ExpandCastSettings {
            fps: 120,
            bitrate_kbps: 12_000,
            adaptive_bitrate: false,
        };
        save_expand_cast_settings_at(&path, settings).unwrap();
        assert_eq!(load_expand_cast_settings_at(&path), settings);
        for invalid in [
            ExpandCastSettings { fps: 0, ..settings },
            ExpandCastSettings {
                fps: FPS_MAX + 1,
                ..settings
            },
            ExpandCastSettings {
                bitrate_kbps: BITRATE_MIN - 1,
                ..settings
            },
            ExpandCastSettings {
                bitrate_kbps: BITRATE_MAX + 1,
                ..settings
            },
        ] {
            assert_eq!(
                save_expand_cast_settings_at(&path, invalid)
                    .unwrap_err()
                    .kind(),
                io::ErrorKind::InvalidInput
            );
            fs::write(&path, serde_json::to_vec(&invalid).unwrap()).unwrap();
            assert_eq!(
                load_expand_cast_settings_at(&path),
                ExpandCastSettings::default()
            );
        }
        fs::write(&path, b"not json").unwrap();
        assert_eq!(
            load_expand_cast_settings_at(&path),
            ExpandCastSettings::default()
        );
        fs::write(&path, br#"{"fps":60}"#).unwrap();
        assert_eq!(
            load_expand_cast_settings_at(&path),
            ExpandCastSettings {
                fps: 60,
                ..ExpandCastSettings::default()
            }
        );
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn partial_cast_settings_preserve_enabled_defaults() {
        let settings: CastSettings = serde_json::from_str(r#"{"audio":false}"#).unwrap();
        assert!(!settings.audio);
        assert!(settings.input);
        assert!(settings.h265);
        let settings: CastSettings = serde_json::from_str("{}").unwrap();
        assert!(settings.audio && settings.input && settings.h265);
    }

    #[test]
    fn cast_settings_atomically_replace_previous_values() {
        let path = temp_path();
        save_bytes(&path, br#"{"audio":true,"input":true,"h265":true}"#).unwrap();
        save_bytes(&path, br#"{"audio":false,"input":false,"h265":false}"#).unwrap();
        let settings: CastSettings = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert!(!settings.audio && !settings.input && !settings.h265);
        let _ = fs::remove_file(path);
    }

    #[test]
    fn kms_direction_defaults_left_and_persists_direction_changes() {
        use crate::kms_settings::ExitDirection;
        let defaults: KmsSettings = serde_json::from_str("{}").unwrap();
        assert_eq!(defaults.exit_direction, ExitDirection::Left);
        let path = temp_path();
        for direction in [ExitDirection::Right, ExitDirection::Left] {
            let settings = KmsSettings {
                exit_direction: direction,
            };
            save_bytes(&path, &serde_json::to_vec(&settings).unwrap()).unwrap();
            let restored: KmsSettings = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            assert_eq!(restored.exit_direction, direction);
        }
        fs::remove_file(path).unwrap();
    }

    fn device(id: &str, name: &str) -> DeviceInfo {
        DeviceInfo {
            device_id: id.into(),
            device_name: name.into(),
            device_model: "PLZ110".into(),
            device_type: "phone".into(),
            brand: "OnePlus".into(),
            os_version: "ColorOS 17".into(),
            battery: 87,
            is_charging: true,
            connect_type: "wlan".into(),
            ip_address: Some("192.168.2.181".into()),
            is_connected: true,
            last_seen: 1793521038,
        }
    }

    #[test]
    fn device_writer_coalesces_and_drains_final_forget_on_quit() {
        let path = temp_path();
        let worker_path = path.clone();
        let (started, first_write) = mpsc::channel();
        let (resume, wait) = mpsc::channel();
        let mut first = true;
        let mut writer = KnownDeviceWriter::start(move |devices| {
            if first {
                first = false;
                started.send(()).unwrap();
                wait.recv().unwrap();
            } else {
                assert!(devices.is_empty(), "intermediate snapshots should coalesce");
            }
            save_vec_at(&worker_path, devices).unwrap();
        });
        assert!(writer.submit(&[device("A", "old")]));
        first_write.recv().unwrap();
        assert!(writer.submit(&[device("A", "renamed")]));
        assert!(writer.submit(&[]));
        resume.send(()).unwrap();
        writer.finish();
        assert_eq!(load_vec_at(&path).unwrap(), Some(vec![]));
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn round_trips_multiple_devices() {
        let path = temp_path();
        let phone = device("3B161P013CM00000", "一加 15T");
        let mut tablet = device("3B161P013CM00001", "OPPO Pad Mini");
        tablet.device_type = "tablet".into();
        let devices = vec![phone, tablet];
        save_vec_at(&path, &devices).unwrap();
        let loaded = load_vec_at(&path).unwrap().expect("saved devices");
        assert_eq!(loaded, devices);
        assert!(matches!(loaded[0].kind(), DeviceKind::Phone));
        assert!(matches!(loaded[1].kind(), DeviceKind::Tablet));
        let _ = fs::remove_file(path);
    }

    #[test]
    fn legacy_single_device_cache_still_loads() {
        let path = temp_path();
        let mut saved = serde_json::to_value(device("3B161P013CM00000", "一加 15T")).unwrap();
        saved.as_object_mut().unwrap().remove("device_type");
        fs::write(&path, serde_json::to_vec(&saved).unwrap()).unwrap();
        let loaded = load_at(&path).unwrap().expect("legacy device");
        assert_eq!(loaded.device_id, "3B161P013CM00000");
        assert!(matches!(loaded.kind(), DeviceKind::Unknown));
        assert_eq!(loaded.reconnect_address(), Some("192.168.2.181"));
        let _ = fs::remove_file(path);
    }

    #[test]
    fn corrupt_cache_is_ignored() {
        let path = temp_path();
        fs::write(&path, b"not json").unwrap();
        assert_eq!(load_vec_at(&path).unwrap(), None);
        let _ = fs::remove_file(path);
    }

    #[test]
    fn missing_cache_is_not_an_error() {
        let path = temp_path();
        assert_eq!(load_vec_at(&path).unwrap(), None);
    }
}
