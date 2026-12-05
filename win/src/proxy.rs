use winreg::enums::*;
use winreg::RegKey;

const REG_PATH: &str = r"Software\Microsoft\Windows\CurrentVersion\Internet Settings";

fn open() -> Option<RegKey> {
    RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey_with_flags(REG_PATH, KEY_ALL_ACCESS)
        .ok()
}

pub fn enable(port: u16) {
    if let Some(key) = open() {
        let proxy_str = format!("127.0.0.1:{}", port);
        let _ = key.set_value("ProxyEnable", &1u32);
        let _ = key.set_value("ProxyServer", &proxy_str);
    }
}

pub fn restore() {
    if let Some(key) = open() {
        let _ = key.set_value("ProxyEnable", &0u32);
    }
}

pub fn recover_after_crash() {
    restore();
}