use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;

/// Каталог рядом с исполняемым файлом — вся портативная "память" живёт здесь
/// (на live-usb это корень флешки, на host-системе ничего не остаётся).
pub fn exe_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|p| p.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."))
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct VlessKey {
    pub uid: String,
    pub name: String,
    #[serde(rename = "type")]
    pub key_type: String,
    pub host: String,
    pub port: u16,
    pub raw: String,
    pub uuid: String,
    pub params: HashMap<String, String>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct Settings {
    pub theme: String,
    pub lang: String,
    pub socks_port: u16,
    pub http_port: u16,
    pub tun_mode: bool,
    pub sysproxy_enabled: bool,
    pub split_domains: String,
    pub dns_proxy: bool,
    pub fragment_enabled: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            theme: "dark".to_string(),
            lang: "ru".to_string(),
            socks_port: 1080,
            http_port: 1081,
            tun_mode: false,
            sysproxy_enabled: true,
            split_domains: String::new(),
            dns_proxy: true,
            fragment_enabled: true,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct AppData {
    pub profiles: HashMap<String, Vec<VlessKey>>,
    pub current_profile: String,
    pub settings: Settings,
}

impl Default for AppData {
    fn default() -> Self {
        let mut profiles = HashMap::new();
        profiles.insert("Default".to_string(), Vec::new());
        Self {
            profiles,
            current_profile: "Default".to_string(),
            settings: Settings::default(),
        }
    }
}

pub fn load_data() -> AppData {
    let path = exe_dir().join("app_data.json");
    let mut data: AppData = fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    if data.profiles.is_empty() {
        data.profiles.insert("Default".to_string(), Vec::new());
    }
    if !data.profiles.contains_key(&data.current_profile) {
        if let Some(first) = data.profiles.keys().next().cloned() {
            data.current_profile = first;
        }
    }
    data
}

/// Атомарная (насколько это возможно на Windows) запись: tmp + подмена.
pub fn save_data(data: &AppData) {
    let Ok(json) = serde_json::to_string_pretty(data) else {
        return;
    };
    let dir = exe_dir();
    let path = dir.join("app_data.json");
    let tmp = dir.join("app_data.json.tmp");
    if fs::write(&tmp, json).is_ok() {
        let _ = fs::remove_file(&path);
        let _ = fs::rename(&tmp, &path);
    }
}
