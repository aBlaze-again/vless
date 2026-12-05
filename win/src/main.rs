#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod data;
mod proxy;
mod util;
mod vless;
mod xray;

use data::{AppData, VlessKey};
use eframe::egui::{self, Color32, FontFamily, Key, Order, RichText, Rounding, Stroke, Vec2};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, TryRecvError};
use std::sync::Arc;
use std::time::{Duration, Instant};
use xray::Xray;

macro_rules! tr {
    ($self:expr, $ru:expr, $en:expr) => {
        if $self.data.settings.lang == "en" {
            $en
        } else {
            $ru
        }
    };
}

// ========== Win32: UAC + single instance ==========
#[cfg(windows)]
mod win32_api {
    use std::ffi::c_void;
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;

    #[link(name = "shell32")]
    extern "system" {
        pub fn IsUserAnAdmin() -> i32;
        pub fn ShellExecuteW(
            hwnd: *mut c_void,
            op: *const u16,
            file: *const u16,
            params: *const u16,
            dir: *const u16,
            n_show: i32,
        ) -> *mut c_void;
    }

    #[link(name = "kernel32")]
    extern "system" {
        pub fn CreateMutexW(attrs: *mut c_void, initial: i32, name: *const u16) -> *mut c_void;
        pub fn OpenMutexW(access: u32, inherit: i32, name: *const u16) -> *mut c_void;
        pub fn CloseHandle(handle: *mut c_void) -> i32;
        pub fn GetLastError() -> u32;
    }

    #[link(name = "user32")]
    extern "system" {
        pub fn FindWindowW(class: *const u16, title: *const u16) -> *mut c_void;
        pub fn ShowWindow(hwnd: *mut c_void, cmd: i32) -> i32;
        pub fn SetForegroundWindow(hwnd: *mut c_void) -> i32;
    }

    const SW_SHOW: i32 = 5;
    const SW_RESTORE: i32 = 9;
    const ERROR_ALREADY_EXISTS: u32 = 183;
    const MUTEX_NAME: &str = "my_vless_mutex_v6";

    fn wide(s: &str) -> Vec<u16> {
        OsStr::new(s).encode_wide().chain(Some(0)).collect()
    }

    pub fn is_elevated() -> bool {
        unsafe { IsUserAnAdmin() != 0 }
    }

    pub fn try_relaunch_as_admin() -> bool {
        let Ok(exe) = std::env::current_exe() else {
            return false;
        };
        let exe_w = wide(&exe.to_string_lossy());
        let verb = wide("runas");
        unsafe {
            (ShellExecuteW(
                std::ptr::null_mut(),
                verb.as_ptr(),
                exe_w.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                1,
            ) as isize) > 32
        }
    }

    pub fn has_existing_instance() -> bool {
        unsafe {
            let name = wide(MUTEX_NAME);
            let handle = OpenMutexW(0x0010_0000, 0, name.as_ptr());
            if handle.is_null() {
                false
            } else {
                let _ = CloseHandle(handle);
                true
            }
        }
    }

    pub fn create_mutex() -> bool {
        unsafe {
            let name = wide(MUTEX_NAME);
            let handle = CreateMutexW(std::ptr::null_mut(), 0, name.as_ptr());
            if handle.is_null() {
                return true;
            }
            if GetLastError() == ERROR_ALREADY_EXISTS {
                let _ = CloseHandle(handle);
                return false;
            }
            true
        }
    }

    pub fn show_existing() -> bool {
        let title = wide("my_vless");
        unsafe {
            let hwnd = FindWindowW(std::ptr::null(), title.as_ptr());
            if hwnd.is_null() {
                return false;
            }
            ShowWindow(hwnd, SW_SHOW);
            ShowWindow(hwnd, SW_RESTORE);
            SetForegroundWindow(hwnd);
            true
        }
    }
}

struct MyApp {
    data: AppData,
    xray: Xray,
    current_key: Option<VlessKey>,
    logs: String,
    ping_results: HashMap<String, Option<u128>>,
    is_pinging: bool,
    ping_cancel: Arc<AtomicBool>,
    rx_ping: Option<Receiver<(String, Option<u128>)>>,
    import_url_text: String,
    rx_import: Option<Receiver<Result<Vec<VlessKey>, String>>>,
    selected_keys: HashSet<String>,
    last_clicked_uid: Option<String>,
    show_settings: bool,
    show_sheets_manager: bool,
    new_sheet_name: String,
    manager_import_text: String,
    theme_applied: String,
}

impl MyApp {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        setup_fonts(&cc.egui_ctx);
        let mut style = (*cc.egui_ctx.style()).clone();
        // Уменьшаем отступы, так как рукописный шрифт занимает много места
        style.spacing.item_spacing = Vec2::new(8.0, 8.0);
        style.spacing.button_padding = Vec2::new(8.0, 4.0);
        style.visuals.window_rounding = Rounding::same(6.0);
        cc.egui_ctx.set_style(style);

        let data = data::load_data();
        let theme = data.settings.theme.clone();
        let mut app = Self {
            data,
            xray: Xray::new(),
            current_key: None,
            logs: String::new(),
            ping_results: HashMap::new(),
            is_pinging: false,
            ping_cancel: Arc::new(AtomicBool::new(false)),
            rx_ping: None,
            import_url_text: String::new(),
            rx_import: None,
            selected_keys: HashSet::new(),
            last_clicked_uid: None,
            show_settings: false,
            show_sheets_manager: false,
            new_sheet_name: String::new(),
            manager_import_text: String::new(),
            theme_applied: theme,
        };
        app.apply_theme(&cc.egui_ctx);
        app.log("Application started.");
        app
    }

    fn apply_theme(&mut self, ctx: &egui::Context) {
        let mut visuals = if self.data.settings.theme == "light" {
            egui::Visuals::light()
        } else {
            egui::Visuals::dark()
        };
        if self.data.settings.theme == "dark" {
            visuals.panel_fill = Color32::from_rgb(43, 43, 43);
            visuals.window_fill = Color32::from_rgb(43, 43, 43);
            visuals.extreme_bg_color = Color32::from_rgb(60, 63, 65);
            visuals.widgets.inactive.bg_fill = Color32::from_rgb(74, 74, 74);
            visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, Color32::from_rgb(85, 85, 85));
        } else {
            visuals.panel_fill = Color32::from_rgb(247, 247, 247);
            visuals.window_fill = Color32::from_rgb(255, 255, 255);
            visuals.extreme_bg_color = Color32::from_rgb(255, 255, 255);
        }
        ctx.set_visuals(visuals);
        self.theme_applied = self.data.settings.theme.clone();
    }

    fn log(&mut self, msg: &str) {
        self.logs.push_str(msg);
        self.logs.push('\n');
        if self.logs.len() > 6000 {
            let mut cut = self.logs.len() - 6000;
            while cut < self.logs.len() && !self.logs.is_char_boundary(cut) {
                cut += 1;
            }
            self.logs.drain(..cut);
        }
    }

    fn selected_key(&self) -> Option<VlessKey> {
        let keys = self.data.profiles.get(&self.data.current_profile)?;
        keys.iter()
            .find(|k| self.selected_keys.contains(&k.uid))
            .cloned()
    }

    fn add_input(&mut self, input: &str, ctx: &egui::Context) {
        let mut input = input.trim().to_string();
        if input.is_empty() {
            return;
        }

        if input.starts_with("happ://crypt") || input.starts_with("v2raytun://crypt/") {
            self.log("🔓 Расшифровка ссылки Happ...");
            match hpwnr::decrypt(&input) {
                Ok(decrypted_url) => {
                    input = decrypted_url;
                    self.log(&format!("✅ Ссылка расшифрована: {}", input));
                }
                Err(e) => {
                    self.log(&format!("❌ Не удалось расшифровать ссылку: {}", e));
                    return;
                }
            }
        }

        if input.starts_with("happ://add/") 
            || input.starts_with("happ://import/") 
            || input.starts_with("v2raytun://import/") 
        {
            let parts: Vec<&str> = input.splitn(2, "/").collect();
            if parts.len() > 1 {
                let inner_url = parts[1].trim_start_matches('/');
                input = inner_url.to_string();
                self.log(&format!("🔗 Извлечена вложенная ссылка: {}", input));
            }
        }

        if input.starts_with("vless://") {
            match vless::parse(&input) {
                Ok(key) => {
                    if let Some(profile) = self.data.profiles.get_mut(&self.data.current_profile) {
                        profile.push(key);
                    }
                    self.log("✅ VLESS Key added.");
                    data::save_data(&self.data);
                }
                Err(_) => self.log("❌ Failed to parse vless key."),
            }
        } else if input.starts_with("http://") || input.starts_with("https://") {
            self.start_import(input, ctx);
        } else if input.starts_with("vmess://") 
            || input.starts_with("trojan://") 
            || input.starts_with("ss://") 
            || input.starts_with("hysteria2://") 
            || input.starts_with("hy2://") 
        {
            self.log("⚠️ Протокол распознан, но текущий парсер Xray в приложении настроен только под VLESS.");
        } else {
            self.log("❌ Неизвестный формат ссылки.");
        }
    }

    fn start_import(&mut self, url: String, ctx: &egui::Context) {
        self.log(&format!("Loading subscription: {url}"));
        let (tx, rx) = channel();
        self.rx_import = Some(rx);
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let res = util::http_get(&url).map(|text| vless::parse_subscription(&text));
            let _ = tx.send(res);
            ctx.request_repaint();
        });
    }

    fn handle_import(&mut self) {
        let mut outcome: Option<Result<Vec<VlessKey>, String>> = None;
        if let Some(rx) = self.rx_import.as_ref() {
            match rx.try_recv() {
                Ok(res) => outcome = Some(res),
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => {
                    outcome = Some(Err("download thread exited".to_string()));
                }
            }
        }
        let Some(result) = outcome else {
            return;
        };
        self.rx_import = None;
        match result {
            Ok(keys) => {
                if keys.is_empty() {
                    self.log("❌ No valid vless:// links found.");
                    return;
                }
                let n = keys.len();
                if let Some(profile) = self.data.profiles.get_mut(&self.data.current_profile) {
                    profile.extend(keys);
                }
                data::save_data(&self.data);
                self.log(&format!("✅ Imported {n} keys."));
            }
            Err(e) => self.log(&format!("❌ Download failed: {e}")),
        }
    }

    fn start_ping(&mut self, ctx: &egui::Context) {
        let keys = match self.data.profiles.get(&self.data.current_profile) {
            Some(v) if !v.is_empty() => v.clone(),
            _ => {
                self.log("❌ No servers to ping.");
                return;
            }
        };
        self.is_pinging = true;
        self.ping_results.clear();
        self.ping_cancel.store(false, Ordering::Relaxed);
        self.selected_keys.clear();
        let (tx, rx) = channel();
        self.rx_ping = Some(rx);
        let ctx = ctx.clone();
        let cancel = self.ping_cancel.clone();
        std::thread::spawn(move || {
            for key in keys {
                if cancel.load(Ordering::Relaxed) {
                    break;
                }
                let addr = format!("{}:{}", key.host, key.port);
                let start = Instant::now();
                let result = addr.to_socket_addrs().ok().and_then(|addrs| {
                    for a in addrs {
                        if TcpStream::connect_timeout(&a, Duration::from_secs(3)).is_ok() {
                            return Some(start.elapsed().as_millis());
                        }
                    }
                    None
                });
                let _ = tx.send((key.uid, result));
                ctx.request_repaint();
            }
        });
    }

    fn handle_ping(&mut self) {
        let mut done = false;
        if let Some(rx) = self.rx_ping.as_ref() {
            loop {
                match rx.try_recv() {
                    Ok((uid, res)) => {
                        self.ping_results.insert(uid, res);
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        done = true;
                        break;
                    }
                }
            }
        }
        if done {
            self.is_pinging = false;
            self.rx_ping = None;
        }
    }

    fn connect(&mut self, key: &VlessKey) {
        match self.xray.start(key, &self.data.settings) {
            Ok(()) => {
                self.current_key = Some(key.clone());
                self.log(&format!("✅ Connected: {}", key.name));
                self.apply_proxy_for_mode();
            }
            Err(e) => self.log(&format!("❌ {e}")),
        }
    }

    fn apply_proxy_for_mode(&self) {
        if self.data.settings.tun_mode || !self.data.settings.sysproxy_enabled {
            proxy::restore();
        } else {
            proxy::enable(self.data.settings.http_port);
        }
    }

    fn disconnect(&mut self) {
        self.xray.stop();
        if self.current_key.take().is_some() {
            self.log("Disconnected.");
        }
        proxy::restore();
    }

    fn reconnect_if_active(&mut self) {
        if let Some(key) = self.current_key.clone() {
            self.log(tr!(
                self,
                "ℹ Переподключение для смены режима...",
                "ℹ Reconnecting to apply mode change..."
            ));
            self.disconnect();
            self.connect(&key);
        } else {
            self.apply_proxy_for_mode();
        }
    }

    // ========== UI ==========

    fn render_main(&mut self, ctx: &egui::Context) {
        let modal_open = self.show_settings || self.show_sheets_manager;
        egui::CentralPanel::default().show(ctx, |ui| {
            ui.add_enabled_ui(!modal_open, |ui| {
                ui.horizontal(|ui| {
                    ui.heading(RichText::new("my_vless").strong());
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button("⚙").clicked() {
                            self.show_settings = true;
                        }
                        if ui
                            .button(tr!(self, "Управление листами", "Manage Sheets"))
                            .clicked()
                        {
                            self.show_sheets_manager = true;
                        }
                    });
                });
                ui.add_space(5.0);

                ui.horizontal(|ui| {
                    ui.label(tr!(self, "Текущий лист:", "Current sheet:"));
                    let profiles: Vec<String> = self.data.profiles.keys().cloned().collect();
                    egui::ComboBox::from_id_source("profile_combo")
                        .selected_text(self.data.current_profile.clone())
                        .width(200.0)
                        .show_ui(ui, |ui| {
                            for p in profiles {
                                if ui
                                    .selectable_value(&mut self.data.current_profile, p.clone(), p)
                                    .clicked()
                                {
                                    data::save_data(&self.data);
                                }
                            }
                        });
                });

                ui.add_space(5.0);
                // === ИСПРАВЛЕННЫЙ БЛОК ВВОДА ССЫЛКИ ===
                ui.horizontal(|ui| {
                    let hint = tr!(self, "Ссылка, vless:// или happ://...", "URL, vless:// or happ://...");
                    let btn_width = 85.0;
                    let spacing = 16.0; // Отступы между элементами
                    // Вычисляем ширину текстового поля так, чтобы кнопки точно влезли
                    let text_width = (ui.available_width() - (btn_width * 2.0) - spacing).max(100.0);
                    
                    ui.add_sized(
                        [text_width, 24.0],
                        egui::TextEdit::singleline(&mut self.import_url_text).hint_text(hint),
                    );
                    if ui.add_sized([btn_width, 24.0], egui::Button::new(tr!(self, "Вставить", "Paste"))).clicked() {
                        if let Some(text) = util::clipboard_text() {
                            self.import_url_text = text.trim().to_string();
                        }
                    }
                    if ui.add_sized([btn_width, 24.0], egui::Button::new(tr!(self, "Добавить", "Add"))).clicked() {
                        let text = std::mem::take(&mut self.import_url_text);
                        self.add_input(&text, ctx);
                    }
                });

                ui.add_space(5.0);
                ui.horizontal(|ui| {
                    ui.label(tr!(self, "Сервера:", "Servers:"));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let del_btn = egui::Button::new(
                            RichText::new("✖").color(Color32::from_rgb(211, 47, 47)),
                        );
                        if ui.add(del_btn).clicked() {
                            if let Some(profile) =
                                self.data.profiles.get_mut(&self.data.current_profile)
                            {
                                profile.retain(|k| !self.selected_keys.contains(&k.uid));
                            }
                            self.selected_keys.clear();
                            self.log("Elements deleted.");
                            data::save_data(&self.data);
                        }
                        if self.is_pinging {
                            if ui.button(tr!(self, "⏹ Стоп", "⏹ Stop")).clicked() {
                                self.ping_cancel.store(true, Ordering::Relaxed);
                                self.is_pinging = false;
                            }
                            ui.spinner();
                        } else if ui.button(tr!(self, "⟳ Пинг", "⟳ Ping")).clicked() {
                            self.start_ping(ctx);
                        }
                    });
                });

                let is_shift = ui.input(|i| i.modifiers.shift);
                let is_ctrl = ui.input(|i| i.modifiers.ctrl);
                if is_ctrl && ui.input(|i| i.key_pressed(Key::C)) {
                    let uid = self.selected_keys.iter().next().cloned();
                    if let Some(uid) = uid {
                        let copied = self
                            .data
                            .profiles
                            .get(&self.data.current_profile)
                            .and_then(|keys| keys.iter().find(|k| k.uid == uid).cloned());
                        if let Some(key) = copied {
                            ctx.copy_text(key.raw.clone());
                            self.log("📋 Link copied.");
                        }
                    }
                }

                egui::Frame::none()
                    .fill(ui.visuals().extreme_bg_color)
                    .inner_margin(2.0)
                    .show(ui, |ui| {
                        ui.set_min_height(250.0);
                        ui.set_max_height(250.0);
                        egui::ScrollArea::vertical()
                            .id_source("key_list_scroll")
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                if let Some(keys) =
                                    self.data.profiles.get_mut(&self.data.current_profile)
                                {
                                    if !self.is_pinging {
                                        keys.sort_by(|a, b| {
                                            let pa = self.ping_results.get(&a.uid).unwrap_or(&None);
                                            let pb = self.ping_results.get(&b.uid).unwrap_or(&None);
                                            pa.unwrap_or(u128::MAX).cmp(&pb.unwrap_or(u128::MAX))
                                        });
                                    }
                                    let mut clicked: Option<(usize, String)> = None;
                                    for (idx, key) in keys.iter().enumerate() {
                                        let is_checked = self.selected_keys.contains(&key.uid);
                                        ui.horizontal(|ui| {
                                            let mut checked = is_checked;
                                            if ui.checkbox(&mut checked, "").changed() {
                                                if checked {
                                                    self.selected_keys.insert(key.uid.clone());
                                                } else {
                                                    self.selected_keys.remove(&key.uid);
                                                }
                                                self.last_clicked_uid = Some(key.uid.clone());
                                            }
                                            let ping_txt = match self.ping_results.get(&key.uid) {
                                                Some(Some(ms)) => format!("{ms} ms"),
                                                Some(None) => "n/a".to_string(),
                                                None => String::new(),
                                            };
                                            let text = format!(
                                                "[{}] {}    {}",
                                                key.key_type.to_uppercase(),
                                                key.name,
                                                ping_txt
                                            );
                                            let label = ui.selectable_label(is_checked, text);
                                            if label.clicked() {
                                                clicked = Some((idx, key.uid.clone()));
                                            }
                                            label.context_menu(|ui| {
                                                if ui.button("📋 Copy link").clicked() {
                                                    ui.ctx().copy_text(key.raw.clone());
                                                    ui.close_menu();
                                                }
                                            });
                                        });
                                        if let Some((idx, uid)) = clicked.take() {
                                            if is_shift {
                                                if let Some(last_uid) = &self.last_clicked_uid {
                                                    if let Some(last_idx) =
                                                        keys.iter().position(|k| &k.uid == last_uid)
                                                    {
                                                        for i in last_idx.min(idx)..=last_idx.max(idx)
                                                        {
                                                            self.selected_keys
                                                                .insert(keys[i].uid.clone());
                                                        }
                                                    }
                                                } else {
                                                    self.selected_keys.insert(uid.clone());
                                                }
                                            } else if is_ctrl {
                                                if !self.selected_keys.remove(&uid) {
                                                    self.selected_keys.insert(uid.clone());
                                                }
                                                self.last_clicked_uid = Some(uid);
                                            } else {
                                                self.selected_keys.clear();
                                                self.selected_keys.insert(uid.clone());
                                                self.last_clicked_uid = Some(uid);
                                            }
                                        }
                                    }
                                }
                            });
                    });

                ui.add_space(5.0);
                ui.horizontal(|ui| {
                    let btn_width = (ui.available_width() - 10.0) / 2.0;
                    let is_connected = self.current_key.is_some();
                    if ui
                        .add_enabled_ui(!is_connected, |ui| {
                            ui.add_sized(
                                [btn_width, 30.0],
                                egui::Button::new(tr!(self, "Подключиться", "Connect")),
                            )
                        })
                        .inner
                        .clicked()
                    {
                        match self.selected_key() {
                            Some(key) => self.connect(&key),
                            None => self.log("❌ Select a server first."),
                        }
                    }
                    if ui
                        .add_enabled_ui(is_connected, |ui| {
                            ui.add_sized(
                                [btn_width, 30.0],
                                egui::Button::new(tr!(self, "Отключиться", "Disconnect")),
                            )
                        })
                        .inner
                        .clicked()
                    {
                        self.disconnect();
                    }
                });

                ui.add_space(5.0);
                ui.label(tr!(self, "Статус:", "Status:"));
                egui::Frame::none()
                    .fill(ui.visuals().extreme_bg_color)
                    .stroke(Stroke::new(
                        1.0_f32,
                        ui.visuals().widgets.noninteractive.bg_stroke.color,
                    ))
                    .inner_margin(4.0)
                    .show(ui, |ui| {
                        ui.set_min_height(90.0);
                        ui.set_max_height(90.0);
                        ui.set_width(ui.available_width());
                        egui::ScrollArea::vertical()
                            .id_source("log_scroll")
                            .stick_to_bottom(true)
                            .show(ui, |ui| {
                                ui.label(
                                    RichText::new(&self.logs)
                                        .monospace()
                                        .size(12.0)
                                        .color(ui.visuals().text_color()),
                                );
                            });
                    });

                ui.add_space(10.0);
                // === ИСПРАВЛЕННЫЙ БЛОК С ПОДПИСЬЮ ВНИЗУ ===
                ui.with_layout(egui::Layout::right_to_left(egui::Align::BOTTOM), |ui| {
                    // Больше никаких отступов, текст прижмется к правому краю
                    // и не будет обрезан, так как окно стало шире
                    ui.label(
                        RichText::new("Created by aBlaze^^")
                            .size(11.0)
                            .color(Color32::from_rgb(120, 120, 120)),
                    );
                });
            });
        });
    }

    fn render_settings(&mut self, ctx: &egui::Context) {
        if !self.show_settings {
            return;
        }
        let mut open = self.show_settings;
        let mut save = false;
        egui::Window::new(tr!(self, "Настройки", "Settings"))
            .id(egui::Id::new("settings_window"))
            .open(&mut open)
            .resizable(false)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(tr!(self, "Язык:", "Language:"));
                    ui.selectable_value(&mut self.data.settings.lang, "ru".to_string(), "Русский");
                    ui.selectable_value(&mut self.data.settings.lang, "en".to_string(), "English");
                });
                ui.horizontal(|ui| {
                    ui.label(tr!(self, "Тема:", "Theme:"));
                    ui.selectable_value(
                        &mut self.data.settings.theme,
                        "light".to_string(),
                        tr!(self, "Светлая", "Light"),
                    );
                    ui.selectable_value(
                        &mut self.data.settings.theme,
                        "dark".to_string(),
                        tr!(self, "Тёмная", "Dark"),
                    );
                });
                
                ui.separator();
                ui.label(tr!(self, "Режим работы:", "Operation Mode:"));
                ui.horizontal(|ui| {
                    if ui.radio(self.data.settings.tun_mode, tr!(self, "TUN-режим", "TUN mode")).clicked() && !self.data.settings.tun_mode {
                        self.data.settings.tun_mode = true;
                        self.data.settings.sysproxy_enabled = false;
                        self.reconnect_if_active();
                        save = true;
                    }
                    if ui.radio(self.data.settings.sysproxy_enabled, tr!(self, "Системный прокси", "System proxy")).clicked() && !self.data.settings.sysproxy_enabled {
                        self.data.settings.tun_mode = false;
                        self.data.settings.sysproxy_enabled = true;
                        self.reconnect_if_active();
                        save = true;
                    }
                });

                ui.separator();
                ui.add(
                    egui::Slider::new(&mut self.data.settings.socks_port, 1024..=65535)
                        .text("SOCKS5"),
                );
                ui.add(
                    egui::Slider::new(&mut self.data.settings.http_port, 1024..=65535).text("HTTP"),
                );
                ui.separator();
                ui.label(tr!(
                    self,
                    "Раздельное туннелирование (домены):",
                    "Split Tunneling (domains):"
                ));
                ui.add(
                    egui::TextEdit::multiline(&mut self.data.settings.split_domains)
                        .desired_rows(3),
                );
                ui.checkbox(
                    &mut self.data.settings.dns_proxy,
                    tr!(self, "DNS через прокси", "DNS via proxy"),
                );
                ui.checkbox(
                    &mut self.data.settings.fragment_enabled,
                    tr!(self, "Анти-DPI (фрагментация)", "Anti-DPI (fragmentation)"),
                )
                .on_hover_text(tr!(
                    self,
                    "Дробит TLS ClientHello для обхода DPI.",
                    "Splits packets to bypass DPI."
                ));
                ui.add_space(10.0);
                if ui.button(tr!(self, "Сохранить", "Save")).clicked() {
                    save = true;
                }
            });
            
        if save {
            data::save_data(&self.data);
            open = false;
        }
        self.show_settings = open;
    }

    fn render_sheets_manager(&mut self, ctx: &egui::Context) {
        if !self.show_sheets_manager {
            return;
        }
        let mut open = self.show_sheets_manager;
        egui::Window::new(tr!(self, "Управление листами", "Manage Sheets"))
            .id(egui::Id::new("sheets_manager_window"))
            .open(&mut open)
            .resizable(false)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.text_edit_singleline(&mut self.new_sheet_name);
                    if ui
                        .button(tr!(self, "Создать лист", "Create sheet"))
                        .clicked()
                    {
                        let name = self.new_sheet_name.trim().to_string();
                        if !name.is_empty() && !self.data.profiles.contains_key(&name) {
                            self.data.profiles.insert(name.clone(), Vec::new());
                            self.data.current_profile = name;
                            self.new_sheet_name.clear();
                            data::save_data(&self.data);
                        }
                    }
                });
                ui.separator();
                ui.horizontal(|ui| {
                    ui.label(tr!(self, "Лист:", "Sheet:"));
                    let profiles: Vec<String> = self.data.profiles.keys().cloned().collect();
                    egui::ComboBox::from_id_source("manager_profile_combo")
                        .selected_text(self.data.current_profile.clone())
                        .show_ui(ui, |ui| {
                            for p in profiles {
                                if ui
                                    .selectable_value(
                                        &mut self.data.current_profile,
                                        p.clone(),
                                        p,
                                    )
                                    .clicked()
                                {
                                    data::save_data(&self.data);
                                }
                            }
                        });
                    if ui
                        .button(tr!(self, "Удалить лист", "Delete sheet"))
                        .clicked()
                        && self.data.profiles.len() > 1
                    {
                        self.data.profiles.remove(&self.data.current_profile);
                        if let Some(next) = self.data.profiles.keys().next().cloned() {
                            self.data.current_profile = next;
                        }
                        data::save_data(&self.data);
                    }
                });
                ui.separator();
                ui.label(tr!(self, "Добавить ссылки:", "Add links:"));
                ui.add(
                    egui::TextEdit::multiline(&mut self.manager_import_text).desired_rows(3),
                );
                if ui
                    .button(tr!(self, "Добавить в текущий лист", "Add to current sheet"))
                    .clicked()
                {
                    let text = std::mem::take(&mut self.manager_import_text);
                    self.add_input(&text, ctx);
                }
                ui.separator();
                ui.label(tr!(self, "Сервера в листе:", "Servers in sheet:"));
                let mut to_delete: Vec<usize> = Vec::new();
                egui::ScrollArea::vertical()
                    .max_height(150.0)
                    .show(ui, |ui| {
                        if let Some(profile) = self.data.profiles.get(&self.data.current_profile) {
                            for (i, key) in profile.iter().enumerate() {
                                ui.horizontal(|ui| {
                                    ui.label(format!(
                                        "[{}] {}",
                                        key.key_type.to_uppercase(),
                                        key.name
                                    ));
                                    if ui.button("❌").clicked() {
                                        to_delete.push(i);
                                    }
                                });
                            }
                        }
                    });
                if !to_delete.is_empty() {
                    if let Some(profile) = self.data.profiles.get_mut(&self.data.current_profile) {
                        for i in to_delete.into_iter().rev() {
                            profile.remove(i);
                        }
                    }
                    data::save_data(&self.data);
                }
            });
        self.show_sheets_manager = open;
    }

    fn render_overlay(&self, ctx: &egui::Context) {
        egui::Area::new(egui::Id::new("modal_overlay"))
            .order(Order::Background)
            .fixed_pos(egui::pos2(0.0, 0.0))
            .show(ctx, |ui| {
                let rect = ctx.screen_rect();
                ui.painter()
                    .rect_filled(rect, 0.0, Color32::from_black_alpha(120));
                ui.allocate_rect(rect, egui::Sense::click());
            });
    }
}

impl eframe::App for MyApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if self.data.settings.theme != self.theme_applied {
            self.apply_theme(ctx);
        }
        if self.current_key.is_some() {
            ctx.request_repaint_after(Duration::from_secs(1));
            if !self.xray.is_running() {
                self.current_key = None;
                proxy::restore();
                self.log("❌ Xray stopped unexpectedly.");
            }
        }
        self.handle_ping();
        self.handle_import();

        self.render_main(ctx);
        self.render_settings(ctx);
        self.render_sheets_manager(ctx);
        if self.show_settings || self.show_sheets_manager {
            self.render_overlay(ctx);
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.disconnect();
    }
}

// ========== СГЛАЖЕННАЯ (SMOOTH) ИКОНКА V ==========
fn generate_v_icon() -> egui::IconData {
    let size = 64;
    let mut rgba = vec![0u8; size * size * 4];
    
    // Фон - темно-серый (как панель)
    let bg_color = 43.0;
    for i in 0..(size * size) {
        rgba[i * 4] = bg_color as u8;
        rgba[i * 4 + 1] = bg_color as u8;
        rgba[i * 4 + 2] = bg_color as u8;
        rgba[i * 4 + 3] = 255;
    }

    // Функция для вычисления расстояния от точки до отрезка
    let dist_to_segment = |px: f32, py: f32, x1: f32, y1: f32, x2: f32, y2: f32| -> f32 {
        let dx = x2 - x1;
        let dy = y2 - y1;
        let l2 = dx * dx + dy * dy;
        if l2 == 0.0 { return ((px - x1).powi(2) + (py - y1).powi(2)).sqrt(); }
        let t = ((px - x1) * dx + (py - y1) * dy) / l2;
        let t = t.max(0.0).min(1.0);
        let proj_x = x1 + t * dx;
        let proj_y = y1 + t * dy;
        ((px - proj_x).powi(2) + (py - proj_y).powi(2)).sqrt()
    };

    // Рисуем V с плавными краями (anti-aliasing)
    let line_thickness = 4.0;
    for y in 0..size {
        for x in 0..size {
            let px = x as f32 + 0.5;
            let py = y as f32 + 0.5;

            // Координаты линий (левая и правая часть буквы V)
            let d1 = dist_to_segment(px, py, 16.0, 16.0, 32.0, 48.0);
            let d2 = dist_to_segment(px, py, 48.0, 16.0, 32.0, 48.0);
            let min_dist = d1.min(d2);

            if min_dist < line_thickness {
                // Плавный переход на краях (сглаживание)
                let alpha = (line_thickness - min_dist).clamp(0.0, 1.0);
                
                let idx = (y * size + x) * 4;
                // Смешиваем белый цвет с фоном
                let r = (255.0 * alpha + bg_color * (1.0 - alpha)) as u8;
                let g = (255.0 * alpha + bg_color * (1.0 - alpha)) as u8;
                let b = (255.0 * alpha + bg_color * (1.0 - alpha)) as u8;

                rgba[idx] = r;
                rgba[idx + 1] = g;
                rgba[idx + 2] = b;
            }
        }
    }

    egui::IconData {
        rgba,
        width: size as u32,
        height: size as u32,
    }
}

fn setup_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    let dir = std::path::Path::new("C:\\Windows\\Fonts");
    
    // Приоритет рукописным шрифтам
    let file = ["segoepr.ttf", "comic.ttf", "segoeui.ttf", "arial.ttf"]
        .iter()
        .find_map(|name| fs::read(dir.join(name)).ok());
        
    if let Some(bytes) = file {
        fonts
            .font_data
            .insert("ui".to_owned(), egui::FontData::from_owned(bytes));
        if let Some(list) = fonts.families.get_mut(&FontFamily::Proportional) {
            list.insert(0, "ui".to_owned());
        }
        if let Some(list) = fonts.families.get_mut(&FontFamily::Monospace) {
            list.push("ui".to_owned());
        }
    }
    ctx.set_fonts(fonts);
}

fn main() -> Result<(), eframe::Error> {
    #[cfg(windows)]
    {
        if win32_api::has_existing_instance() {
            win32_api::show_existing();
            std::process::exit(0);
        }
        if !win32_api::is_elevated() {
            if win32_api::try_relaunch_as_admin() {
                std::process::exit(0);
            }
        }
        if !win32_api::create_mutex() {
            win32_api::show_existing();
            std::process::exit(0);
        }
    }

    proxy::recover_after_crash();

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            // Увеличили размер окна, чтобы широкий шрифт помещался
            .with_inner_size([950.0, 750.0]) 
            .with_min_inner_size([850.0, 600.0])
            .with_icon(std::sync::Arc::new(generate_v_icon())),
        ..Default::default()
    };
    
    eframe::run_native(
        "my_vless",
        options,
        Box::new(|cc| Box::new(MyApp::new(cc))),
    )
}