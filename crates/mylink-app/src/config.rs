use std::path::PathBuf;

use mylink_core::{EdgeSide, KeyMapPreset};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum SmoothMode {
    #[default]
    Auto,
    Off,
    Fixed(u64),
}

impl SmoothMode {
    #[allow(dead_code)]
    pub fn to_option(self) -> Option<u64> {
        match self {
            Self::Auto => None,
            Self::Off => Some(0),
            Self::Fixed(ms) => Some(ms.clamp(1, 120)),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    // Windows Host settings
    pub pin: String,
    pub peer: String,
    pub mac_edge: EdgeSide,
    pub edge_offset: f64,
    pub keymap: KeyMapPreset,
    pub pointer_speed: f64,
    pub scroll_speed: f64,
    pub edge_resistance_px: f64,
    pub batch_ms: u64,
    #[serde(default)]
    pub batch_version: u8,
    pub host_auto_start: bool,
    pub start_minimized: bool,
    pub mac_function_row: bool,
    pub shake_to_find: bool,

    // Shared settings
    pub clipboard_sync: bool,
    pub dark_mode: bool,

    // macOS Receiver settings
    pub listen_port: u16,
    pub receiver_pin: String,
    pub natural_scroll: bool,
    pub smooth_mode: SmoothMode,
    pub receiver_auto_start: bool,
    pub share_wallpaper: bool,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            pin: String::new(),
            peer: String::new(),
            mac_edge: EdgeSide::Left,
            edge_offset: 0.0,
            keymap: KeyMapPreset::CtrlAsCmd,
            pointer_speed: 1.0,
            scroll_speed: 1.0,
            edge_resistance_px: 2.0,
            batch_ms: 16,
            batch_version: 1,
            host_auto_start: false,
            start_minimized: false,
            mac_function_row: true,
            shake_to_find: true,

            clipboard_sync: true,
            dark_mode: false,

            listen_port: mylink_net::DEFAULT_PORT,
            receiver_pin: generate_pin(),
            natural_scroll: false,
            smooth_mode: SmoothMode::Auto,
            receiver_auto_start: true,
            share_wallpaper: true,
        }
    }
}

pub fn generate_pin() -> String {
    #[cfg(target_os = "macos")]
    {
        use rand::Rng;
        format!("{:06}", rand::thread_rng().gen_range(0..1_000_000u32))
    }
    #[cfg(not(target_os = "macos"))]
    {
        use std::time::{SystemTime, UNIX_EPOCH};
        let n = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(482910, |d| (d.subsec_nanos() ^ (d.as_secs() as u32)) % 1_000_000);
        format!("{n:06}")
    }
}

impl AppConfig {
    pub fn config_path() -> PathBuf {
        #[cfg(windows)]
        let base = std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));

        #[cfg(target_os = "macos")]
        let base = std::env::var_os("HOME")
            .map(|h| PathBuf::from(h).join("Library/Application Support"))
            .unwrap_or_else(|| PathBuf::from("."));

        #[cfg(not(any(windows, target_os = "macos")))]
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));

        base.join("MyLink").join("config.json")
    }

    pub fn load() -> Self {
        let path = Self::config_path();
        let Ok(text) = std::fs::read_to_string(&path) else {
            return Self::default();
        };
        Self::parse(&text)
    }

    fn parse(text: &str) -> Self {
        let mut cfg: Self = serde_json::from_str(text).unwrap_or_default();
        // Old builds always serialized the 80 ms default, even if untouched.
        if cfg.batch_version == 0 {
            if cfg.batch_ms == 80 {
                cfg.batch_ms = 16;
            }
            cfg.batch_version = 1;
        }
        cfg.sanitize();
        cfg
    }

    pub fn save(&self) {
        let path = Self::config_path();
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(json) = serde_json::to_string_pretty(self) {
            let _ = std::fs::write(&path, json);
        }
    }

    pub fn sanitize(&mut self) {
        self.edge_offset = if self.edge_offset.is_finite() {
            self.edge_offset.clamp(-0.75, 0.75)
        } else {
            0.0
        };
        self.pointer_speed = if self.pointer_speed.is_finite() {
            self.pointer_speed.clamp(0.2, 3.0)
        } else {
            1.0
        };
        self.scroll_speed = if self.scroll_speed.is_finite() {
            self.scroll_speed.clamp(0.2, 3.0)
        } else {
            1.0
        };
        self.edge_resistance_px = if self.edge_resistance_px.is_finite() {
            self.edge_resistance_px.clamp(0.0, 40.0)
        } else {
            2.0
        };
        self.batch_ms = self.batch_ms.min(100);
        if self.receiver_pin.trim().len() < 6 {
            self.receiver_pin = generate_pin();
        }
        if self.listen_port == 0 {
            self.listen_port = mylink_net::DEFAULT_PORT;
        }
    }

    #[cfg(windows)]
    pub fn to_router_config(&self) -> mylink_router::RouterConfig {
        mylink_router::RouterConfig {
            mac_edge: self.mac_edge,
            keymap: self.keymap,
            mac_function_row: self.mac_function_row,
            pointer_speed: self.pointer_speed,
            scroll_speed: self.scroll_speed,
            edge_resistance_px: self.edge_resistance_px,
            edge_offset: self.edge_offset,
        }
    }
}

#[test]
fn migrate_old_batch_default_once() {
    assert_eq!(AppConfig::default().batch_ms, 16);
    let mut cfg = AppConfig::parse(r#"{"batch_ms":80}"#);
    assert_eq!(cfg.batch_ms, 16);
    assert_eq!(AppConfig::parse(r#"{"batch_ms":32}"#).batch_ms, 32);
    cfg.batch_ms = 80;
    assert_eq!(
        AppConfig::parse(&serde_json::to_string(&cfg).unwrap()).batch_ms,
        80
    );
}
