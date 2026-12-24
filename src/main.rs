//! 米家 Mac —— 用 Rust 重写的米家客户端
#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]
mod camera;
mod cloud;

use camera::{CamMsg, CamSession};
use cloud::*;
use egui::{self, ColorImage};
use serde_json::{json, Value};
use std::collections::HashMap;

const REGIONS: [&str; 8] = ["cn", "de", "us", "ru", "tw", "sg", "in", "i2"];

/// 内嵌应用图标（浅蓝圆角 + 白色米家 M），登录页/侧栏/详情页 logo 同源
const APP_ICON_PNG: &[u8] = include_bytes!("app_icon.png");

/// 解码内嵌图标为 egui 纹理（同 id 重复调用只取缓存）
fn app_icon_texture(ctx: &egui::Context) -> Option<egui::TextureHandle> {
    let img = image::load_from_memory(APP_ICON_PNG).ok()?;
    let rgba = img.to_rgba8();
    let (w, h) = rgba.dimensions();
    let col = ColorImage::from_rgba_unmultiplied([w as usize, h as usize], rgba.as_raw());
    Some(ctx.load_texture("mijia_app_icon", col, egui::TextureOptions::LINEAR))
}

/// 画米家 logo：直接铺应用图标（圆角浅蓝底 + 白 M），rect 为整个 logo 区域
fn draw_m_logo(ctx: &egui::Context, painter: &egui::Painter, rect: egui::Rect) {
    if let Some(tex) = app_icon_texture(ctx) {
        painter.image(
            tex.id(),
            rect,
            egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
            egui::Color32::WHITE,
        );
    }
}

fn config_path() -> std::path::PathBuf {
    dirs::data_dir()
        .unwrap_or_else(|| std::path::PathBuf::from("."))
        .join("MijiaMac")
        .join("config.json")
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, Default)]
struct SavedConfig {
    username: String,
    password: String,
    region: String,
    device_id: String,
    user_id: String,
    pass_token: String,
    ssecurity: String,
    service_token: String,
    /// 摄像头中继地址（家里常开机器的 tailscale IP），留空=局域网直连
    #[serde(default)]
    cam_relay: String,
}

#[derive(Clone)]
struct DeviceRow {
    name: String,
    model: String,
    did: String,
    token: String,
    online: Option<bool>,
    raw: Value,
}

#[derive(Clone, Copy)]
enum Probe {
    Legacy,
    Miot(u32, u32),
}

#[derive(PartialEq)]
enum Screen {
    Login,
    Qr,
    Otp,
    Captcha,
    Main,
}

/// 扫码登录后台线程发给主线程的消息
enum QrMsg {
    /// 长轮询完成，携带完整登录 JSON
    Done(Value),
    /// 轮询失败/过期
    Err(String),
    /// 进度信息，写入日志
    Info(String),
}

struct MijiaApp {
    screen: Screen,
    login_user: String,
    login_pass: String,
    region: String,
    device_id: String,
    login_err: String,
    session: Option<Session>,
    // 登录中间态
    pending_sign: String,
    pending_qs: String,
    // OTP
    otp_context: String,
    otp_flag: u32,
    otp_code: String,
    // 验证码
    captcha_img: Vec<u8>,
    captcha_tex: Option<egui::TextureHandle>,
    captcha_code: String,
    // 扫码登录
    qr_img: Vec<u8>,
    qr_tex: Option<egui::TextureHandle>,
    qr_login_url: String,
    qr_rx: Option<std::sync::mpsc::Receiver<QrMsg>>,
    qr_waiting: bool,
    // 主界面
    devices: Vec<DeviceRow>,
    homes: Vec<Value>,
    sel_home: Option<u64>,
    sel_room: Option<u64>,
    search: String,
    login_mode: u8,
    states: HashMap<String, String>,
    states_b: HashMap<String, String>,
    /// 扩展属性缓存：did -> {"si,pi": "value"}，由后台线程批量读取
    ext: HashMap<String, Value>,
    probes: HashMap<String, Probe>,
    state_rx: Option<std::sync::mpsc::Receiver<(String, String, u32, Option<String>, Value)>>,
    /// 详情页打开时的持续轮询通道
    detail_rx: Option<std::sync::mpsc::Receiver<(String, String, u32, Option<String>, Value)>>,
    last_poll: Option<std::time::Instant>,
    detail: Option<String>,
    brig: i32,
    log: Vec<String>,
    raw_endpoint: usize,
    raw_data: String,
    raw_resp: String,
    first_run: bool,
    fonts_loaded: bool,
    // 摄像头实时画面
    cam_session: Option<CamSession>,
    cam_frame: Option<Vec<u8>>,
    cam_tex: Option<egui::TextureHandle>,
    cam_open: bool,
    cam_title: String,
    cam_status: String,
    /// 摄像头中继地址（家里常开机器 tailscale IP），空=局域网直连
    cam_relay: String,
}

impl Default for MijiaApp {
    fn default() -> Self {
        Self {
            screen: Screen::Login,
            login_user: String::new(),
            login_pass: String::new(),
            region: "cn".to_string(),
            device_id: gen_device_id(),
            login_err: String::new(),
            session: None,
            pending_sign: String::new(),
            pending_qs: String::new(),
            otp_context: String::new(),
            otp_flag: 4,
            otp_code: String::new(),
            captcha_img: Vec::new(),
            captcha_tex: None,
            captcha_code: String::new(),
            qr_img: Vec::new(),
            qr_tex: None,
            qr_login_url: String::new(),
            qr_rx: None,
            qr_waiting: false,
            devices: Vec::new(),
            homes: Vec::new(),
            sel_home: None,
            sel_room: None,
            search: String::new(),
            login_mode: 0,
            states: HashMap::new(),
            states_b: HashMap::new(),
            ext: HashMap::new(),
            probes: HashMap::new(),
            state_rx: None,
            detail_rx: None,
            last_poll: None,
            detail: None,
            brig: 50,
            log: Vec::new(),
            raw_endpoint: 0,
            raw_data: String::new(),
            raw_resp: String::new(),
            first_run: true,
            fonts_loaded: false,
            cam_session: None,
            cam_frame: None,
            cam_tex: None,
            cam_open: false,
            cam_title: String::new(),
            cam_status: String::new(),
            cam_relay: String::new(),
        }
    }
}

impl MijiaApp {
    /// 注入 macOS 系统中文字体，解决 egui 默认字体无中文的问题
    fn ensure_cjk_font(&mut self, ctx: &egui::Context) {
        if self.fonts_loaded {
            return;
        }
        // macOS 与 Windows 系统中文字体候选，按序取第一个存在的
        const CANDIDATES: [&str; 8] = [
            "/Library/Fonts/Arial Unicode.ttf",
            "/System/Library/Fonts/Supplemental/Arial Unicode.ttf",
            "/System/Library/Fonts/PingFang.ttc",
            "/System/Library/Fonts/Hiragino Sans GB.ttc",
            "C:/Windows/Fonts/msyh.ttc",
            "C:/Windows/Fonts/simhei.ttf",
            "C:/Windows/Fonts/simsun.ttc",
            "C:/Windows/Fonts/arialuni.ttf",
        ];
        for p in CANDIDATES {
            if let Ok(bytes) = std::fs::read(p) {
                let mut fonts = egui::FontDefinitions::default();
                fonts
                    .font_data
                    .insert("cjk".to_owned(), egui::FontData::from_owned(bytes));
                for fam in [
                    egui::FontFamily::Proportional,
                    egui::FontFamily::Monospace,
                ] {
                    if let Some(list) = fonts.families.get_mut(&fam) {
                        list.insert(0, "cjk".to_owned());
                    }
                }
                ctx.set_fonts(fonts);
                self.fonts_loaded = true;
                self.log(format!("已加载系统中文字体: {p}"));
                break;
            }
        }
    }

    fn log(&mut self, s: String) {
        self.log.push(s.clone());
        if self.log.len() > 300 {
            self.log.drain(0..100);
        }
        // 调试：同步写文件，便于排查
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(if cfg!(target_os = "windows") {
                std::env::temp_dir().join("mijia_runtime.log")
            } else {
                std::path::PathBuf::from("/tmp/mijia_runtime.log")
            })
        {
            use std::io::Write;
            let _ = writeln!(f, "{s}");
        }
    }

    fn save_config(&mut self) {
        let Some(s) = &self.session else { return };
        let cfg = SavedConfig {
            username: s.username.clone(),
            password: s.password.clone(),
            region: s.region.clone(),
            device_id: s.device_id.clone(),
            user_id: s.user_id.clone(),
            pass_token: s.pass_token.clone(),
            ssecurity: s.ssecurity.clone(),
            service_token: s.service_token.clone(),
            cam_relay: self.cam_relay.clone(),
        };
        if let Ok(text) = serde_json::to_string_pretty(&cfg) {
            let path = config_path();
            if let Some(parent) = path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            if std::fs::write(&path, text).is_ok() {
                #[cfg(unix)]
                {
                    let _ = std::fs::set_permissions(&path, perms600());
                }
                self.log(format!("凭据已保存到 {}", path.display()));
            }
        }
    }

    fn load_config() -> Option<SavedConfig> {
        let text = std::fs::read_to_string(config_path()).ok()?;
        serde_json::from_str(&text).ok()
    }

    fn try_auto_login(&mut self) {
        let Some(cfg) = Self::load_config() else { return };
        if cfg.ssecurity.is_empty() || cfg.service_token.is_empty() {
            return;
        }
        self.login_user = cfg.username.clone();
        self.login_pass = cfg.password.clone();
        self.region = if cfg.region.is_empty() { "cn".into() } else { cfg.region };
        self.device_id = if cfg.device_id.is_empty() { gen_device_id() } else { cfg.device_id };
        self.session = Some(Session {
            username: cfg.username,
            password: cfg.password,
            region: self.region.clone(),
            device_id: self.device_id.clone(),
            user_id: cfg.user_id,
            pass_token: cfg.pass_token,
            ssecurity: cfg.ssecurity,
            service_token: cfg.service_token,
        });
        self.cam_relay = cfg.cam_relay;
        self.screen = Screen::Main;
        self.log("已加载本地凭据，自动登录".into());
        self.refresh_data();
    }

    fn refresh_data(&mut self) {
        let Some(s) = self.session.clone() else { return };
        match s.device_list() {
            Ok(list) => {
                self.devices = list
                    .into_iter()
                    .map(|d| DeviceRow {
                        name: d.get("name").and_then(|v| v.as_str()).unwrap_or("?").to_string(),
                        model: d.get("model").and_then(|v| v.as_str()).unwrap_or("?").to_string(),
                        did: d.get("did").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                        token: d.get("token").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                        online: d
                            .get("isOnline")
                            .or_else(|| d.get("online"))
                            .and_then(|v| v.as_bool()),
                        raw: d,
                    })
                    .collect();
                self.log(format!("设备列表：{} 台", self.devices.len()));
                if let Ok(m) = std::env::var("MIJIA_SEL_MODEL") {
                    if self.detail.is_none() {
                        if let Some(d) = self.devices.iter().find(|d| d.model.to_lowercase().contains(&m.to_lowercase())) {
                            let did = d.did.clone();
                            self.detail = Some(did);
                        }
                    }
                }
            }
            Err(e) => {
                self.log(format!("设备列表失败: {e}"));
                self.login_err = e;
            }
        }
        match s.home_list() {
            Ok(h) => {
                if let Some(first) = h.first() {
                    let keys = first.as_object().map(|o| o.keys().cloned().collect::<Vec<_>>().join(",")).unwrap_or_default();
                    let rl = first.get("roomlist").and_then(|r| r.as_array()).map(|a| a.len()).unwrap_or(0);
                    self.log(format!("gethome: {} 个家庭, keys={keys}, roomlist={rl}", h.len()));
                    let hid_raw = first.get("id");
                    self.log(format!("home id raw = {hid_raw:?} (type {:?})", hid_raw.map(|v| v)));
                    if let Some(r0) = first.get("roomlist").and_then(|r| r.as_array()).and_then(|a| a.first()) {
                        self.log(format!("room0 = {r0:?}"));
                    }
                }
                self.homes = h;
            }
            Err(e) => self.log(format!("家庭列表失败（不影响使用）: {e}")),
        }
        let no_rooms = self.homes.iter().all(|h| h.get("roomlist").and_then(|r| r.as_array()).map_or(true, |a| a.is_empty()));
        if (self.homes.is_empty() || no_rooms) && !self.devices.is_empty() {
            // gethome 无房间数据时，按设备 room_name 合成房间分组
            if let Some(k) = self.devices[0].raw.as_object().map(|o| o.keys().cloned().collect::<Vec<_>>().join(",")) {
                self.log(format!("device raw keys: {k}"));
            }
            let mut rooms: Vec<(String, Vec<String>)> = vec![];
            for d in &self.devices {
                let rn = d
                    .raw
                    .get("room_name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("未分组")
                    .to_string();
                match rooms.iter_mut().find(|(n, _)| *n == rn) {
                    Some(r) => r.1.push(d.did.clone()),
                    None => rooms.push((rn, vec![d.did.clone()])),
                }
            }
            let roomlist: Vec<Value> = rooms
                .iter()
                .enumerate()
                .map(|(i, (n, ds))| json!({"id": i as u64 + 1, "name": n, "dids": ds}))
                .collect();
            self.homes = vec![json!({"id": 1, "name": "我的家", "roomlist": roomlist})];
            self.log(format!("家庭接口为空，已按 room_name 合成 {} 个房间", rooms.len()));
        }
        // 后台线程批量读取在线设备状态，避免逐卡手动点
        let jobs: Vec<DeviceRow> = self.devices.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        self.state_rx = Some(rx);
        self.log("后台开始读取设备状态…".into());
        std::thread::spawn(move || {
            for d in &jobs {
                if !d.online.unwrap_or(false) {
                    continue;
                }
                // (2,1) 主灯服务开关优先，(3,1) 备选，legacy 兜底
                let mut got: Option<(u32, String, Option<String>)> = None;
                for si in [2u32, 3u32] {
                    if let Ok(r) = s.miot_get(&d.did, si, 1) {
                        if r.get("code").and_then(|c| c.as_i64()) == Some(0) {
                            let v = r.get("value").cloned().unwrap_or(Value::Null);
                            let brig = s.miot_get(&d.did, si, 2).ok().and_then(|rb| {
                                if rb.get("code").and_then(|c| c.as_i64()) == Some(0) {
                                    Some(format!(
                                        "{}",
                                        rb.get("value").cloned().unwrap_or(Value::Null)
                                    ))
                                } else {
                                    None
                                }
                            });
                            got = Some((si, format!("{v}"), brig));
                            break;
                        }
                    }
                }
                if got.is_none() {
                    if let Ok(r) = s.legacy_rpc(&d.did, "get_prop", json!(["power"])) {
                        if let Some(v) = r.as_array().and_then(|a| a.first()) {
                            got = Some((0, format!("{v}"), None));
                        }
                    }
                }
                // 扩展属性：按 miot-spec.org 规格书逐型号读取真实通道
                let mut ext = serde_json::Map::new();
                for (si, pi) in ext_props(&d.model) {
                    if let Ok(r) = s.miot_get(&d.did, si, pi) {
                        if r.get("code").and_then(|c| c.as_i64()) == Some(0) {
                            ext.insert(
                                format!("{si},{pi}"),
                                r.get("value").cloned().unwrap_or(Value::Null),
                            );
                        }
                    }
                }
                match got {
                    Some((si, val, brig)) => {
                        let _ = tx.send((d.did.clone(), val, si, brig, Value::Object(ext)));
                    }
                    None => {
                        // 无 power 属性的设备（传感器/路由等）只送扩展属性，si=99 表示不写 probes/states
                        let _ = tx.send((d.did.clone(), String::new(), 99, None, Value::Object(ext)));
                    }
                }
            }
        });
    }

    fn finish_login(&mut self, v: &Value) -> Result<(), String> {
        // 扫码登录时账号密码为空，用响应里的 user 或占位符
        let username = if self.login_user.is_empty() {
            v.get("user").and_then(|x| x.as_str()).unwrap_or("扫码用户").to_string()
        } else {
            self.login_user.clone()
        };
        let mut sess = session_from_login(
            &username,
            &self.login_pass,
            &self.region,
            &self.device_id,
            v,
        )?;
        let location = jstr_pub(v, "location").ok_or("缺少 location")?;
        let client = acct_client(&self.device_id);
        // 扫码登录响应没有 nonce，直接 GET location 取 cookie；密码登录走 clientSign 流程
        sess.service_token = match jstr_pub(v, "nonce") {
            Some(nonce) => fetch_service_token(&client, &location, &nonce, &sess.ssecurity)?,
            None => qr_fetch_service_token(&client, &location)?,
        };
        self.log(format!("登录成功，userId={}", sess.user_id));
        self.session = Some(sess);
        // 保留已保存的中转地址（登录界面不编辑它），避免 save_config 覆盖
        if self.cam_relay.is_empty() {
            if let Some(cfg) = Self::load_config() {
                self.cam_relay = cfg.cam_relay;
            }
        }
        self.save_config();
        self.screen = Screen::Main;
        self.refresh_data();
        Ok(())
    }

    fn do_login(&mut self, ctx: &egui::Context) {
        self.login_err.clear();
        let client = acct_client(&self.device_id);
        let v1 = match login_step1(&client, &self.login_user, &self.device_id) {
            Ok(v) => v,
            Err(e) => {
                self.login_err = e;
                return;
            }
        };
        if v1.get("ssecurity").is_some() {
            if let Err(e) = self.finish_login(&v1) {
                self.login_err = e;
            }
            return;
        }
        self.pending_sign = v1.get("_sign").and_then(|x| x.as_str()).unwrap_or("").to_string();
        self.pending_qs = v1.get("qs").and_then(|x| x.as_str()).unwrap_or("").to_string();
        self.do_login_step2(&client, ctx, None);
    }

    fn do_login_step2(&mut self, client: &reqwest::blocking::Client, ctx: &egui::Context, capt: Option<&str>) {
        let v2 = match login_step2(
            client,
            &self.login_user,
            &self.login_pass,
            &self.pending_sign,
            &self.pending_qs,
            capt,
        ) {
            Ok(v) => v,
            Err(e) => {
                self.login_err = e;
                return;
            }
        };
        if v2.get("ssecurity").is_some() {
            if let Err(e) = self.finish_login(&v2) {
                self.login_err = e;
            }
            return;
        }
        if let Some(ntf) = v2.get("notificationUrl").and_then(|x| x.as_str()) {
            // OTP 两步验证
            if let Err(e) = otp_open(client, ntf) {
                self.login_err = e;
                return;
            }
            let context = reqwest::Url::parse(ntf)
                .ok()
                .and_then(|u| u.query_pairs().find(|(k, _)| k == "context").map(|(_, v)| v.to_string()))
                .unwrap_or_default();
            let list = otp_list(client, &context).unwrap_or_default();
            self.otp_flag = list.get("flag").and_then(|x| x.as_u64()).unwrap_or(4) as u32;
            self.otp_context = context;
            match otp_send(client, self.otp_flag, &self.otp_context) {
                Ok(_) => self.log(if self.otp_flag == 8 { "验证码已发送到邮箱".into() } else { "验证码已发送到手机".into() }),
                Err(e) => self.log(format!("触发发送验证码失败: {e}")),
            }
            self.screen = Screen::Otp;
            return;
        }
        if let Some(cu) = v2.get("captchaUrl").and_then(|x| x.as_str()) {
            match client.get(cu).send() {
                Ok(r) => match r.bytes() {
                    Ok(bytes) => {
                        self.captcha_img = bytes.to_vec();
                        if let Ok(img) = image::load_from_memory(&self.captcha_img) {
                            let rgba = img.to_rgba8();
                            let (w, h) = rgba.dimensions();
                            let raw = rgba.into_raw();
                            self.captcha_tex = Some(ctx.load_texture(
                                "captcha",
                                ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &raw),
                                egui::TextureOptions::LINEAR,
                            ));
                        }
                        self.screen = Screen::Captcha;
                        return;
                    }
                    Err(e) => self.login_err = format!("验证码图片下载失败: {e}"),
                },
                Err(e) => self.login_err = format!("验证码图片下载失败: {e}"),
            }
            return;
        }
        self.login_err = format!("登录失败: {v2}");
    }

    fn do_otp_submit(&mut self) {
        self.login_err.clear();
        let client = acct_client(&self.device_id);
        let v = match otp_verify(&client, self.otp_flag, &self.otp_code, &self.otp_context) {
            Ok(v) => v,
            Err(e) => {
                self.login_err = e;
                return;
            }
        };
        let location = match v.get("location").and_then(|x| x.as_str()) {
            Some(l) => l.to_string(),
            None => {
                self.login_err = format!("验证响应缺少 location: {v}");
                return;
            }
        };
        let v2 = match otp_finish(&client, &location, &self.device_id) {
            Ok(v) => v,
            Err(e) => {
                self.login_err = e;
                return;
            }
        };
        if let Err(e) = self.finish_login(&v2) {
            self.login_err = e;
        }
    }

    fn do_captcha_submit(&mut self, ctx: &egui::Context) {
        self.login_err.clear();
        let client = acct_client(&self.device_id);
        let code = self.captcha_code.clone();
        self.do_login_step2(&client, ctx, Some(&code));
    }

    /// 发起扫码登录：取二维码图片并启动后台长轮询
    fn do_qr_login(&mut self, ctx: &egui::Context) {
        self.login_err.clear();
        let client = acct_client(&self.device_id);
        let (qr_url, login_url, lp_url) = match qr_get_login_info(&client) {
            Ok(v) => v,
            Err(e) => {
                self.login_err = e;
                return;
            }
        };
        self.qr_login_url = login_url;
        match qr_download_image(&client, &qr_url) {
            Ok(bytes) => {
                self.qr_img = bytes.clone();
                if let Ok(img) = image::load_from_memory(&bytes) {
                    let rgba = img.to_rgba8();
                    let (w, h) = rgba.dimensions();
                    let raw = rgba.into_raw();
                    self.qr_tex = Some(ctx.load_texture(
                        "qrcode",
                        ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &raw),
                        egui::TextureOptions::LINEAR,
                    ));
                }
                self.qr_waiting = true;
                self.screen = Screen::Qr;
                self.log("二维码已生成，请用米家 App 扫码".into());
            }
            Err(e) => {
                self.login_err = e;
                return;
            }
        }
        // 后台线程长轮询等待扫码结果
        let (tx, rx) = std::sync::mpsc::channel();
        self.qr_rx = Some(rx);
        let device_id = self.device_id.clone();
        std::thread::spawn(move || {
            let client = acct_client(&device_id);
            let tx2 = tx.clone();
            match qr_wait_login(&client, &lp_url, 300, move |s| {
                let _ = tx2.send(QrMsg::Info(s));
            }) {
                Ok(v) => {
                    let _ = tx.send(QrMsg::Done(v));
                }
                Err(e) => {
                    let _ = tx.send(QrMsg::Err(e));
                }
            }
        });
    }

    /// 轮询扫码结果：收到 Done 后换 serviceToken 并完成登录
    fn poll_qr_result(&mut self) {
        // 注意：不能 take()，否则第一帧 Empty 之后接收端就丢了
        if self.qr_rx.is_none() {
            return;
        }
        let msg = self.qr_rx.as_ref().unwrap().try_recv();
        match msg {
            Ok(QrMsg::Done(v)) => {
                self.qr_rx = None;
                self.qr_waiting = false;
                let preview: String = serde_json::to_string(&v).unwrap_or_default().chars().take(400).collect();
                self.log(format!("[扫码] 登录响应: {preview}"));
                if let Err(e) = self.finish_login(&v) {
                    self.login_err = e;
                    self.screen = Screen::Login;
                }
            }
            Ok(QrMsg::Err(e)) => {
                self.qr_rx = None;
                self.qr_waiting = false;
                self.log(format!("扫码登录失败: {e}"));
                self.login_err = e;
                self.screen = Screen::Login;
            }
            Ok(QrMsg::Info(s)) => self.log(format!("[扫码] {s}")),
            Err(std::sync::mpsc::TryRecvError::Empty) => {}
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.qr_rx = None;
                self.qr_waiting = false;
                self.login_err = "扫码登录线程已退出（可能已超时），请刷新二维码重试".into();
                self.screen = Screen::Login;
            }
        }
    }

    fn read_state(&mut self, did: &str) {
        let Some(s) = self.session.clone() else { return };
        let mut result: Option<String> = None;
        let mut probe: Option<Probe> = None;
        // 已探测到的方式优先
        if let Some(p) = self.probes.get(did).copied() {
            result = match p {
                Probe::Legacy => s.legacy_rpc(did, "get_prop", json!(["power"])).ok().map(|r| format!("{}", r)),
                Probe::Miot(si, pi) => s.miot_get(did, si, pi).ok().and_then(|r| {
                    if r.get("code").and_then(|c| c.as_i64()) == Some(0) {
                        Some(format!("{}", r.get("value").cloned().unwrap_or(Value::Null)))
                    } else {
                        None
                    }
                }),
            };
            probe = Some(p);
        }
        if result.is_none() {
            // (2,1) 是主灯服务开关（吸顶灯/台灯实测均走它），(3,1) 备选，legacy 兜底
            for (si, pi) in [(2, 1), (3, 1)] {
                if let Ok(r) = s.miot_get(did, si, pi) {
                    if r.get("code").and_then(|c| c.as_i64()) == Some(0) {
                        result = Some(format!("{}", r.get("value").cloned().unwrap_or(Value::Null)));
                        probe = Some(Probe::Miot(si, pi));
                        break;
                    }
                }
            }
        }
        if result.is_none() {
            if let Ok(r) = s.legacy_rpc(did, "get_prop", json!(["power"])) {
                if let Some(v) = r.as_array().and_then(|a| a.first()) {
                    result = Some(format!("{v}"));
                    probe = Some(Probe::Legacy);
                }
            }
        }
        if let Some(p) = probe {
            self.probes.insert(did.to_string(), p);
            // 灯类顺带读同服务亮度 (si,2)
            if let Probe::Miot(si, _) = p {
                if let Ok(r) = s.miot_get(did, si, 2) {
                    if r.get("code").and_then(|c| c.as_i64()) == Some(0) {
                        let b = r.get("value").cloned().unwrap_or(Value::Null);
                        self.states_b.insert(did.to_string(), format!("{b}"));
                        if let Some(n) = b.as_i64() {
                            if self.detail.as_deref() == Some(did) {
                                self.brig = n as i32;
                            }
                        }
                    }
                }
            }
        }
        match result {
            Some(v) => {
                self.log(format!("[{did}] 状态: {v}"));
                self.states.insert(did.to_string(), v);
            }
            None => {
                self.log(format!("[{did}] 状态读取失败（该设备可能无 power 属性）"));
                self.states.insert(did.to_string(), "未知".into());
            }
        }
    }

    fn toggle_power(&mut self, did: &str, on: bool) {
        let Some(s) = self.session.clone() else { return };
        let mut errs = vec![];
        // 候选顺序：已探测通道优先，再试另一个 MIoT 通道，legacy 兜底
        let mut order: Vec<(u32, u32)> = vec![];
        match self.probes.get(did).copied() {
            Some(Probe::Miot(si, pi)) => {
                order.push((si, pi));
                order.push(if si == 2 { (3, 1) } else { (2, 1) });
            }
            Some(Probe::Legacy) => {}
            None => {
                order.push((2, 1));
                order.push((3, 1));
            }
        }
        let mut flipped = false;
        for (si, pi) in order {
            match s.miot_set(did, si, pi, json!(on)) {
                Ok(r) if r.get("code").and_then(|c| c.as_i64()) == Some(0) => {
                    self.log(format!("[{did}] miot ({si},{pi})={on} 已下发"));
                    // 同通道回读验证：识破「返回成功但状态不动」的空操作通道
                    std::thread::sleep(std::time::Duration::from_millis(900));
                    if let Ok(rb) = s.miot_get(did, si, pi) {
                        let val = rb.get("value").cloned().unwrap_or(Value::Null);
                        let got = val.as_bool().unwrap_or(val.as_str() == Some("true"));
                        if got == on {
                            self.log(format!("[{did}] 回读验证 ({si},{pi})={on} 真实生效"));
                            self.probes.insert(did.to_string(), Probe::Miot(si, pi));
                            flipped = true;
                            break;
                        }
                        self.log(format!("[{did}] ({si},{pi}) 回读仍为 {got}，空操作通道，换通道重试"));
                    }
                }
                Ok(r) => errs.push(format!("miot ({si},{pi}): {r}")),
                Err(e) => errs.push(format!("miot ({si},{pi}): {e}")),
            }
        }
        if !flipped {
            if let Ok(r) = s.legacy_rpc(did, "set_power", json!([on])) {
                self.log(format!("[{did}] legacy set_power({on}) 兜底: {r}"));
                std::thread::sleep(std::time::Duration::from_millis(900));
                self.read_state(did);
                let want = if on { "true" } else { "false" };
                if self.states.get(did).map(|v| v.as_str()) == Some(want) {
                    self.probes.insert(did.to_string(), Probe::Legacy);
                }
                flipped = true;
            } else {
                errs.push("legacy set_power 失败".into());
            }
        }
        if flipped {
            self.read_state(did);
        } else {
            self.log(format!("[{did}] 开关全部失败 => {}", errs.join(" | ")));
        }
    }

    fn set_brig(&mut self, did: &str) {
        let Some(s) = self.session.clone() else { return };
        // 亮度挂在开关同一服务的 piid=2 上
        let si = match self.probes.get(did).copied() {
            Some(Probe::Miot(si, _)) => si,
            _ => 3,
        };
        match s.miot_set(did, si, 2, json!(self.brig)) {
            Ok(r) => {
                self.log(format!("[{did}] 亮度设为 {}: {r}", self.brig));
                self.states_b.insert(did.to_string(), self.brig.to_string());
            }
            Err(e) => self.log(format!("[{did}] 亮度设置失败: {e}")),
        }
    }

    fn set_raw_template(&mut self) {
        let did = self.detail.clone().unwrap_or_else(|| "DID".to_string());
        self.raw_data = match self.raw_endpoint {
            0 => r#"{"getVirtualModel":false,"getHuamiDevices":0}"#.to_string(),
            1 => "{}".to_string(),
            2 => format!(r#"{{"params":[{{"did":"{did}","siid":2,"piid":1}}]}}"#),
            3 => format!(r#"{{"params":[{{"did":"{did}","siid":2,"piid":1,"value":true}}]}}"#),
            4 => format!(r#"{{"did":"{did}","siid":2,"aiid":1,"in":[]}}"#),
            _ => format!(r#"{{"id":1,"method":"get_prop","accessKey":"IOS00026747c5acafc2","params":["power"]}}"#),
        };
    }

    fn send_raw(&mut self) {
        let Some(s) = self.session.clone() else { return };
        let uri = match self.raw_endpoint {
            0 => "/home/device_list".to_string(),
            1 => "/homeroom/gethome".to_string(),
            2 => "/miotspec/prop/get".to_string(),
            3 => "/miotspec/prop/set".to_string(),
            4 => "/miotspec/action".to_string(),
            _ => {
                let did = self.detail.clone().unwrap_or_default();
                // 从 data 里取 did
                let did = serde_json::from_str::<Value>(&self.raw_data)
                    .ok()
                    .and_then(|v| v.get("did").or_else(|| v.get("device_id")).and_then(|d| d.as_str()).map(|s| s.to_string()))
                    .unwrap_or(did);
                format!("/home/rpc/{did}")
            }
        };
        match s.api(&uri, &self.raw_data) {
            Ok(r) => {
                self.raw_resp = serde_json::to_string_pretty(&r).unwrap_or_else(|_| r.to_string());
                self.log(format!("→ {uri} 成功"));
            }
            Err(e) => {
                self.raw_resp = e.clone();
                self.log(format!("→ {uri} 失败: {e}"));
            }
        }
    }

    fn home_dids(&self, hid: u64) -> Option<Vec<String>> {
        for h in &self.homes {
            if h.get("id").map(jid).unwrap_or(0) == hid {
                let mut dids = vec![];
                if let Some(rooms) = h.get("roomlist").and_then(|r| r.as_array()) {
                    for room in rooms {
                        if let Some(ds) = room.get("dids").and_then(|d| d.as_array()) {
                            for d in ds {
                                if let Some(s) = d.as_str() {
                                    dids.push(s.to_string());
                                }
                            }
                        }
                    }
                }
                return Some(dids);
            }
        }
        None
    }
}

/// 灵活取字符串：数字也转字符串（did 有时是数字）
fn jstr_flex(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        _ => String::new(),
    }
}

/// 灵活取 id：数字或字符串数字都行
fn jid(v: &Value) -> u64 {
    match v {
        Value::Number(n) => n.as_u64().unwrap_or(0),
        Value::String(s) => s.parse().unwrap_or(0),
        _ => 0,
    }
}

/// 按型号返回要批量读取的扩展属性通道（来自 miot-spec.org 规格书实测）
fn ext_props(model: &str) -> Vec<(u32, u32)> {
    let m = model;
    if m.contains("light") {
        return vec![(2, 1), (2, 2), (2, 3)];
    }
    if m.contains("acpartner") {
        return vec![(2, 1), (2, 2), (2, 3), (3, 1)];
    }
    if m.contains("aircondition") {
        return vec![(2, 1), (2, 2)];
    }
    if m.contains("fan") {
        return vec![(2, 1), (2, 2), (2, 3), (2, 4)];
    }
    if m.contains("cuco.plug") {
        return vec![(2, 1), (11, 1), (11, 2)];
    }
    if m.contains("plug") {
        return vec![(2, 1), (5, 1), (5, 3), (5, 6)];
    }
    if m.contains("camera") {
        return vec![(2, 1), (2, 3), (5, 1)];
    }
    if m.contains("wifispeaker") {
        return vec![(2, 1), (2, 2), (3, 1)];
    }
    if m.contains("tv") {
        return vec![(4, 1), (4, 2), (2, 2), (7, 1)];
    }
    if m.contains("router") {
        return vec![(2, 1), (2, 2), (2, 3)];
    }
    if m.contains("vacuum") {
        return vec![(2, 1), (2, 9), (2, 11), (3, 1)];
    }
    if m.contains("washer") || m.contains("dry") || m.contains("dishwasher") {
        return vec![(2, 1), (2, 3), (2, 5), (2, 7), (2, 9), (2, 10), (2, 16)];
    }
    if m.contains("feeder") {
        return vec![(2, 3), (2, 6), (2, 25)];
    }
    if m.contains("magic_touch") {
        return vec![(2, 1), (2, 2), (2, 3)];
    }
    if m.contains("juicer") {
        return vec![(2, 1), (2, 4)];
    }
    if m.contains("fryer") {
        return vec![(2, 1), (2, 3), (2, 4), (2, 5)];
    }
    if m.contains("kettle") {
        return vec![(2, 1), (3, 2), (3, 6)];
    }
    if m.contains("sensor_ht") {
        return vec![(2, 1), (2, 2), (3, 1)];
    }
    if m.contains("scales") {
        return vec![(13, 10)];
    }
    if m.contains("bpm") {
        return vec![(3, 1003)];
    }
    if m.contains("watch") {
        return vec![(6, 1)];
    }
    vec![]
}

#[cfg(unix)]
fn perms600() -> std::fs::Permissions {
    use std::os::unix::fs::PermissionsExt as P;
    P::from_mode(0o600)
}

impl eframe::App for MijiaApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if self.first_run {
            self.first_run = false;
            if let Ok(d) = std::env::var("MIJIA_SEL_DID") {
                self.detail = Some(d);
            }
            if std::env::var("MIJIA_FORCE_OTP").is_ok() {
                self.otp_flag = 4;
                self.screen = Screen::Otp;
            } else if std::env::var("MIJIA_FORCE_LOGIN").is_ok() {
                // 停在登录页；带 MIJIA_FORCE_QR 则默认扫码 tab
                if std::env::var("MIJIA_FORCE_QR").is_ok() {
                    self.login_mode = 1;
                    self.do_qr_login(ctx);
                }
            } else {
                self.try_auto_login();
            }
        }
        self.ensure_cjk_font(ctx);

        // 接收后台状态读取结果
        if let Some(rx) = self.state_rx.take() {
            let mut got_any = false;
            let mut keep = true;
            loop {
                match rx.try_recv() {
                    Ok((did, val, si, brig, ext)) => {
                        got_any = true;
                        if si != 99 {
                            self.states.insert(did.clone(), val);
                        }
                        match si {
                            0 => {
                                self.probes.insert(did.clone(), Probe::Legacy);
                            }
                            99 => {}
                            _ => {
                                self.probes.insert(did.clone(), Probe::Miot(si, 1));
                            }
                        }
                        if let Some(b) = brig {
                            self.states_b.insert(did.clone(), b);
                        }
                        if ext.as_object().map_or(false, |m| !m.is_empty()) {
                            self.ext.insert(did.clone(), ext);
                        }
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => break,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        keep = false;
                        self.log("设备状态读取完成".into());
                        break;
                    }
                }
            }
            if keep {
                self.state_rx = Some(rx);
                // egui 无交互时不重绘，update 不会被调用 => 通道永远排不空；加载期间定时重绘
                ctx.request_repaint_after(std::time::Duration::from_millis(300));
            }
            if got_any {
                ctx.request_repaint();
            }
        }

        // 详情页持续轮询：每 5 秒后台刷新一次实时数据（插座功率/温度/电量等）
        if self.detail.is_some() {
            let due = match self.last_poll {
                Some(t) => t.elapsed().as_secs() >= 5,
                None => true,
            };
            if due {
                self.last_poll = Some(std::time::Instant::now());
                if let (Some(did), Some(s)) = (self.detail.clone(), self.session.clone()) {
                    if let Some(row) = self.devices.iter().find(|d| d.did == did).cloned() {
                        let (tx, rx) = std::sync::mpsc::channel();
                        self.detail_rx = Some(rx);
                        std::thread::spawn(move || {
                            let mut ext = serde_json::Map::new();
                            for (si, pi) in ext_props(&row.model) {
                                if let Ok(r) = s.miot_get(&row.did, si, pi) {
                                    if r.get("code").and_then(|c| c.as_i64()) == Some(0) {
                                        ext.insert(
                                            format!("{si},{pi}"),
                                            r.get("value").cloned().unwrap_or(Value::Null),
                                        );
                                    }
                                }
                            }
                            let mut got: Option<(u32, String, Option<String>)> = None;
                            for si in [2u32, 3u32] {
                                if let Ok(r) = s.miot_get(&row.did, si, 1) {
                                    if r.get("code").and_then(|c| c.as_i64()) == Some(0) {
                                        let brig = s.miot_get(&row.did, si, 2).ok().and_then(|rb| {
                                            if rb.get("code").and_then(|c| c.as_i64()) == Some(0) {
                                                Some(format!(
                                                    "{}",
                                                    rb.get("value").cloned().unwrap_or(Value::Null)
                                                ))
                                            } else {
                                                None
                                            }
                                        });
                                        got = Some((
                                            si,
                                            format!("{}", r.get("value").cloned().unwrap_or(Value::Null)),
                                            brig,
                                        ));
                                        break;
                                    }
                                }
                            }
                            if got.is_none() {
                                if let Ok(r) = s.legacy_rpc(&row.did, "get_prop", json!(["power"])) {
                                    if let Some(v) = r.as_array().and_then(|a| a.first()) {
                                        got = Some((0, format!("{v}"), None));
                                    }
                                }
                            }
                            match got {
                                Some((si, val, brig)) => {
                                    let _ = tx.send((row.did.clone(), val, si, brig, Value::Object(ext)));
                                }
                                None => {
                                    let _ = tx.send((row.did.clone(), String::new(), 99, None, Value::Object(ext)));
                                }
                            }
                        });
                    }
                }
            }
            // 详情页打开时保持重绘，轮询结果一到即刷新界面
            ctx.request_repaint_after(std::time::Duration::from_millis(500));
        }

        // 接收详情页轮询结果
        if let Some(rx) = self.detail_rx.take() {
            let mut got_any = false;
            let mut keep = true;
            loop {
                match rx.try_recv() {
                    Ok((did, val, si, brig, ext)) => {
                        got_any = true;
                        if si != 99 {
                            self.states.insert(did.clone(), val);
                        }
                        match si {
                            0 => {
                                self.probes.insert(did.clone(), Probe::Legacy);
                            }
                            99 => {}
                            _ => {
                                self.probes.insert(did.clone(), Probe::Miot(si, 1));
                            }
                        }
                        if let Some(b) = brig {
                            self.states_b.insert(did.clone(), b);
                        }
                        if ext.as_object().map_or(false, |m| !m.is_empty()) {
                            self.ext.insert(did.clone(), ext);
                        }
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => break,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        keep = false;
                        break;
                    }
                }
            }
            if got_any {
                if let Some(d) = self.detail.clone() {
                    // 插座把电量计数器原始值也写进日志，便于核对单位换算
                    let mut extra = String::new();
                    if let Some(row) = self.devices.iter().find(|r| r.did == d) {
                        if row.model.contains("plug") {
                            let w = if row.model.contains("cuco") {
                                self.ext_get(&d, "11,2").and_then(|v| v.as_f64())
                            } else {
                                self.ext_get(&d, "5,6").and_then(|v| v.as_i64()).map(|i| i as f64)
                            };
                            let e = if row.model.contains("cuco") {
                                self.ext_get(&d, "11,1").and_then(|v| v.as_i64())
                            } else {
                                self.ext_get(&d, "5,1").and_then(|v| v.as_i64())
                            };
                            extra = format!(" 功率={w:?}W 电量raw={e:?}");
                        }
                    }
                    self.log(format!("[{d}] 详情轮询刷新{extra}"));
                }
                ctx.request_repaint();
            }
            if keep {
                self.detail_rx = Some(rx);
            }
        }

        // 摄像头实时画面：非阻塞收帧，更新纹理
        if self.cam_open {
            let mut msgs: Vec<CamMsg> = Vec::new();
            if let Some(sess) = self.cam_session.as_ref() {
                loop {
                    match sess.rx.try_recv() {
                        Ok(m) => msgs.push(m),
                        Err(std::sync::mpsc::TryRecvError::Empty) => break,
                        Err(std::sync::mpsc::TryRecvError::Disconnected) => break,
                    }
                }
            }
            let mut got = false;
            for m in msgs {
                match m {
                    CamMsg::Frame(rgb) => {
                        self.cam_frame = Some(rgb);
                        got = true;
                    }
                    CamMsg::Status(s) => {
                        self.cam_status = s;
                        got = true;
                    }
                    CamMsg::Err(e) => {
                        self.cam_status = format!("错误: {e}");
                        self.log(format!("[摄像头] {e}"));
                        self.cam_open = false;
                        self.cam_session = None;
                        got = true;
                    }
                }
            }
            if got {
                ctx.request_repaint();
            }
            // 画面窗口持续重绘（视频流）
            ctx.request_repaint_after(std::time::Duration::from_millis(33));
        }

        // 日志
        egui::TopBottomPanel::bottom("log").resizable(true).default_height(140.0).show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.strong("日志");
                if ui.button("清空").clicked() {
                    self.log.clear();
                }
            });
            egui::ScrollArea::vertical()
                .stick_to_bottom(true)
                .show(ui, |ui| {
                    for line in self.log.iter() {
                        ui.monospace(line);
                    }
                });
        });

        // 扫码登录：每帧非阻塞检查后台轮询结果
        if self.screen == Screen::Qr && self.qr_waiting {
            self.poll_qr_result();
            ctx.request_repaint_after(std::time::Duration::from_millis(500));
        }

        match self.screen {
            Screen::Login => self.login_ui(ctx),
            Screen::Qr => self.qr_ui(ctx),
            Screen::Otp => self.otp_ui(ctx),
            Screen::Captcha => self.captcha_ui(ctx),
            Screen::Main => self.main_ui(ctx),
        }

        // 摄像头实时画面：独立窗口
        if self.cam_open {
            let mut open = true;
            egui::Window::new(format!("实时画面 · {}", self.cam_title))
                .open(&mut open)
                .resizable(true)
                .default_size([1280.0, 780.0])
                .collapsible(false)
                .show(ctx, |ui| {
                    if let Some(rgb) = self.cam_frame.clone() {
                        let img = ColorImage::from_rgb([1280, 720], &rgb);
                        if let Some(t) = &mut self.cam_tex {
                            t.set(img, egui::TextureOptions::LINEAR);
                        } else {
                            self.cam_tex = Some(
                                ctx.load_texture("cam", img, egui::TextureOptions::LINEAR),
                            );
                        }
                        if let Some(t) = &self.cam_tex {
                            ui.image((t.id(), egui::vec2(1280.0, 720.0)));
                        }
                    } else {
                        ui.vertical_centered(|ui| {
                            ui.add_space(40.0);
                            ui.spinner();
                            ui.label(
                                egui::RichText::new(format!("连接中… {}", self.cam_status))
                                    .size(13.0),
                            );
                        });
                    }
                    ui.add_space(6.0);
                    ui.separator();
                    ui.label(
                        egui::RichText::new(&self.cam_status)
                            .size(11.0)
                            .color(egui::Color32::from_rgb(110, 110, 115)),
                    );
                });
            if !open {
                self.cam_open = false;
                if let Some(mut s) = self.cam_session.take() {
                    s.stop();
                }
                self.log("摄像头画面窗口已关闭".into());
            }
        }
    }
}

impl MijiaApp {
    fn login_ui(&mut self, ctx: &egui::Context) {
        // 主题色
        let blue = egui::Color32::from_rgb(108, 189, 255);
        let blue_dark = egui::Color32::from_rgb(64, 156, 232);
        let ink = egui::Color32::from_rgb(28, 32, 38);
        let sub = egui::Color32::from_rgb(128, 134, 142);
        // 背景：浅蓝渐变（上浅下稍深），用 painter 画
        ctx.style_mut(|s| s.visuals.panel_fill = egui::Color32::from_rgb(238, 246, 255));
        egui::CentralPanel::default()
            .frame(egui::Frame::default().fill(egui::Color32::from_rgb(238, 246, 255)))
            .show(ctx, |ui| {
                let rect = ui.available_rect_before_wrap();
                let painter = ui.painter_at(rect);
                // 垂直渐变
                let top = egui::Color32::from_rgb(232, 244, 255);
                let bottom = egui::Color32::from_rgb(214, 235, 255);
                let steps = 24;
                for i in 0..steps {
                    let t = i as f32 / steps as f32;
                    let c = egui::Color32::from_rgb(
                        (top.r() as f32 + (bottom.r() as f32 - top.r() as f32) * t) as u8,
                        (top.g() as f32 + (bottom.g() as f32 - top.g() as f32) * t) as u8,
                        (top.b() as f32 + (bottom.b() as f32 - top.b() as f32) * t) as u8,
                    );
                    let y0 = rect.min.y + rect.height() * i as f32 / steps as f32;
                    let y1 = rect.min.y + rect.height() * (i + 1) as f32 / steps as f32;
                    painter.rect_filled(
                        egui::Rect::from_min_max(egui::pos2(rect.min.x, y0), egui::pos2(rect.max.x, y1)),
                        0.0,
                        c,
                    );
                }
                // 居中卡片
                let card_w = 400.0;
                let card_rect = egui::Rect::from_center_size(
                    egui::pos2(rect.center().x, rect.center().y - 10.0),
                    egui::vec2(card_w, 560.0),
                );
                // 卡片阴影（三层近似）
                for (spread, alpha) in [(10.0f32, 8u8), (6.0, 12), (3.0, 18)] {
                    let r = card_rect.expand(spread);
                    painter.rect_filled(
                        r,
                        20.0 + spread,
                        egui::Color32::from_rgba_unmultiplied(80, 120, 170, alpha),
                    );
                }
                painter.rect_filled(card_rect, 18.0, egui::Color32::WHITE);
                painter.rect_stroke(card_rect, 18.0, egui::Stroke::new(1.0, egui::Color32::from_rgb(228, 236, 246)));

                // 卡片内容：用 allocate 出的 rect 建子 UI
                let content_rect = egui::Rect::from_min_size(
                    egui::pos2(card_rect.min.x + 30.0, card_rect.min.y + 20.0),
                    egui::vec2(card_w - 60.0, 520.0),
                );
                let mut child = ui.child_ui(content_rect, egui::Layout::top_down(egui::Align::Center));
                child.vertical_centered(|ui| {
                    ui.add_space(36.0);
                    // logo：圆角浅蓝块 + 白色 M（内嵌米家字形）
                    let (lr, _) = ui.allocate_exact_size(egui::vec2(64.0, 64.0), egui::Sense::hover());
                    draw_m_logo(ctx, ui.painter(), lr);
                    ui.add_space(14.0);
                    ui.label(egui::RichText::new("米家").size(24.0).strong().color(ink));
                    ui.add_space(2.0);
                    ui.label(
                        egui::RichText::new("登录以管理全屋智能设备").size(12.5).color(sub),
                    );
                    ui.add_space(26.0);
                    ui.set_width(320.0);
                    // 分段切换：胶囊底 + 白色滑块
                    ui.horizontal(|ui| {
                        let seg_rect = egui::Rect::from_min_size(
                            ui.cursor().min,
                            egui::vec2(320.0, 34.0),
                        );
                        ui.painter().rect_filled(
                            egui::Rect::from_min_size(seg_rect.min, egui::vec2(320.0, 34.0)),
                            17.0,
                            egui::Color32::from_rgb(238, 242, 247),
                        );
                        let half = 158.0;
                        let sel_x = if self.login_mode == 0 {
                            seg_rect.min.x + 2.0
                        } else {
                            seg_rect.min.x + half + 2.0
                        };
                        ui.painter().rect_filled(
                            egui::Rect::from_min_size(egui::pos2(sel_x, seg_rect.min.y + 2.0), egui::vec2(half - 4.0, 30.0)),
                            15.0,
                            egui::Color32::WHITE,
                        );
                        let t0 = ui.add(
                            egui::Button::new(
                                egui::RichText::new("密码登录")
                                    .size(13.0)
                                    .strong()
                                    .color(if self.login_mode == 0 { blue_dark } else { sub }),
                            )
                            .fill(egui::Color32::TRANSPARENT)
                            .frame(false)
                            .min_size(egui::vec2(half, 30.0)),
                        );
                        let t1 = ui.add(
                            egui::Button::new(
                                egui::RichText::new("扫码登录")
                                    .size(13.0)
                                    .strong()
                                    .color(if self.login_mode == 1 { blue_dark } else { sub }),
                            )
                            .fill(egui::Color32::TRANSPARENT)
                            .frame(false)
                            .min_size(egui::vec2(half, 30.0)),
                        );
                        if t0.clicked() {
                            self.login_mode = 0;
                        }
                        if t1.clicked() && self.login_mode != 1 {
                            self.login_mode = 1;
                            self.do_qr_login(ctx);
                        }
                    });
                    ui.add_space(18.0);
                    if self.login_mode == 0 {
                        // 输入框：圆角描边风格
                        ui.add_space(2.0);
                        let user_resp = ui.add_sized(
                            egui::vec2(320.0, 40.0),
                            egui::TextEdit::singleline(&mut self.login_user)
                                .hint_text("手机号 / 邮箱")
                                .desired_width(320.0)
                                .frame(true),
                        );
                        ui.add_space(10.0);
                        let pass_resp = ui.add_sized(
                            egui::vec2(320.0, 40.0),
                            egui::TextEdit::singleline(&mut self.login_pass)
                                .password(true)
                                .hint_text("密码")
                                .desired_width(320.0)
                                .frame(true),
                        );
                        // 聚焦描蓝边
                        if user_resp.has_focus() || pass_resp.has_focus() {
                            let p = ui.painter();
                            let ur = user_resp.rect;
                            let pr = pass_resp.rect;
                            p.rect_stroke(ur, 8.0, egui::Stroke::new(1.5, blue));
                            p.rect_stroke(pr, 8.0, egui::Stroke::new(1.5, blue));
                        } else {
                            let p = ui.painter();
                            p.rect_stroke(user_resp.rect, 8.0, egui::Stroke::new(1.0, egui::Color32::from_rgb(222, 230, 240)));
                            p.rect_stroke(pass_resp.rect, 8.0, egui::Stroke::new(1.0, egui::Color32::from_rgb(222, 230, 240)));
                        }
                        ui.add_space(10.0);
                        ui.horizontal(|ui| {
                            ui.label(egui::RichText::new("服务器区域").size(12.0).color(sub));
                            let cur = self.region.clone();
                            egui::ComboBox::from_id_source("region")
                                .selected_text(cur.clone())
                                .show_ui(ui, |ui| {
                                    for r in REGIONS {
                                        if ui.selectable_label(cur == r, r).clicked() {
                                            self.region = r.to_string();
                                        }
                                    }
                                });
                        });
                        ui.add_space(14.0);
                        // 主按钮：蓝色渐变感（纯色+圆角胶囊）
                        let login_btn = ui.add_sized(
                            egui::vec2(320.0, 42.0),
                            egui::Button::new(
                                egui::RichText::new("登 录").size(15.0).strong().color(egui::Color32::WHITE),
                            )
                            .fill(blue)
                            .rounding(21.0),
                        );
                        if login_btn.clicked() {
                            self.do_login(ctx);
                        }
                        // 回车提交
                        if pass_resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                            self.do_login(ctx);
                        }
                        ui.add_space(8.0);
                        ui.label(
                            egui::RichText::new("触发二次验证时会自动进入验证码页")
                                .size(11.0)
                                .color(egui::Color32::from_rgb(178, 184, 192)),
                        );
                    } else {
                        if let Some(tex) = &self.qr_tex {
                            let qr_rect = ui.available_rect_before_wrap();
                            ui.painter().rect_filled(qr_rect, 10.0, egui::Color32::WHITE);
                            ui.add(egui::Image::from_texture(tex).max_size(egui::vec2(240.0, 240.0)));
                        } else {
                            ui.add_space(80.0);
                            ui.spinner();
                            ui.add_space(80.0);
                        }
                        if self.qr_waiting {
                            ui.horizontal(|ui| {
                                ui.spinner();
                                ui.label(egui::RichText::new("等待扫码确认…").size(12.5).color(sub));
                            });
                        }
                        ui.add_space(10.0);
                        ui.horizontal(|ui| {
                            if ui.add(egui::Button::new(egui::RichText::new("刷新二维码").size(12.5)).fill(egui::Color32::from_rgb(238, 242, 247)).rounding(14.0)).clicked() {
                                self.do_qr_login(ctx);
                            }
                            ui.add_space(8.0);
                            if ui.add(egui::Button::new(egui::RichText::new("返回密码登录").size(12.5)).fill(egui::Color32::TRANSPARENT).stroke(egui::Stroke::new(1.0, egui::Color32::from_rgb(222, 230, 240))).rounding(14.0)).clicked() {
                                self.login_mode = 0;
                                self.qr_waiting = false;
                                self.qr_rx = None;
                                self.screen = Screen::Login;
                            }
                        });
                    }
                    if !self.login_err.is_empty() {
                        ui.add_space(10.0);
                        let er = ui.cursor();
                        ui.painter().rect_filled(
                            egui::Rect::from_min_size(er.min, egui::vec2(320.0, 30.0)),
                            8.0,
                            egui::Color32::from_rgb(255, 240, 240),
                        );
                        ui.colored_label(egui::Color32::from_rgb(214, 69, 69), &self.login_err);
                    }
                });
            });
    }

    fn qr_ui(&mut self, ctx: &egui::Context) {
        ctx.style_mut(|s| s.visuals.panel_fill = egui::Color32::from_rgb(245, 245, 247));
        let hair = egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(232, 232, 235));
        egui::CentralPanel::default()
            .frame(egui::Frame::default().fill(egui::Color32::from_rgb(245, 245, 247)))
            .show(ctx, |ui| {
                ui.vertical_centered(|ui| {
                    ui.add_space(40.0);
                    egui::Frame::default()
                        .fill(egui::Color32::WHITE)
                        .stroke(hair)
                        .rounding(12.0)
                        .inner_margin(24.0)
                        .show(ui, |ui| {
                            ui.set_width(340.0);
                            ui.strong("扫码登录");
                            ui.add_space(4.0);
                            ui.label(
                                egui::RichText::new("请用米家 App 扫码，并在手机上确认")
                                    .size(12.0)
                                    .color(egui::Color32::from_rgb(110, 110, 115)),
                            );
                            ui.add_space(10.0);
                            if let Some(tex) = &self.qr_tex {
                                ui.add(egui::Image::from_texture(tex).max_width(240.0));
                            }
                            ui.add_space(6.0);
                            if self.qr_waiting {
                                ui.horizontal(|ui| {
                                    ui.spinner();
                                    ui.label("等待扫码确认…");
                                });
                            }
                            if !self.login_err.is_empty() {
                                ui.colored_label(egui::Color32::from_rgb(220, 80, 80), &self.login_err);
                            }
                            ui.add_space(8.0);
                            ui.horizontal(|ui| {
                                if ui.button("刷新二维码").clicked() {
                                    self.do_qr_login(ctx);
                                }
                                if ui.button("返回密码登录").clicked() {
                                    self.qr_waiting = false;
                                    self.qr_rx = None;
                                    self.login_mode = 0;
                                    self.screen = Screen::Login;
                                }
                                if !self.qr_login_url.is_empty() && ui.button("浏览器打开").clicked() {
                                    let _ = std::process::Command::new("open").arg(&self.qr_login_url).spawn();
                                }
                            });
                        });
                });
            });
    }

    fn otp_ui(&mut self, ctx: &egui::Context) {
        ctx.style_mut(|s| s.visuals.panel_fill = egui::Color32::from_rgb(245, 245, 247));
        let hair = egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(232, 232, 235));
        egui::CentralPanel::default()
            .frame(egui::Frame::default().fill(egui::Color32::from_rgb(245, 245, 247)))
            .show(ctx, |ui| {
                ui.vertical_centered(|ui| {
                    ui.add_space(80.0);
                    egui::Frame::default()
                        .fill(egui::Color32::WHITE)
                        .stroke(hair)
                        .rounding(12.0)
                        .inner_margin(24.0)
                        .show(ui, |ui| {
                            ui.set_width(340.0);
                            ui.strong("两步验证");
                            ui.add_space(6.0);
                            ui.label(
                                egui::RichText::new(if self.otp_flag == 8 {
                                    "登录触发了二次认证，验证码已发送到邮箱"
                                } else {
                                    "登录触发了二次认证，验证码已发送到手机"
                                })
                                .size(12.0)
                                .color(egui::Color32::from_rgb(110, 110, 115)),
                            );
                            ui.add_space(10.0);
                            ui.add_sized(
                                egui::vec2(ui.available_width(), 30.0),
                                egui::TextEdit::singleline(&mut self.otp_code).hint_text("验证码"),
                            );
                            ui.add_space(10.0);
                            ui.horizontal(|ui| {
                                if ui
                                    .add(egui::Button::new(egui::RichText::new("提交验证").size(13.0)))
                                    .clicked()
                                {
                                    self.do_otp_submit();
                                }
                                if ui.button("重新发送").clicked() {
                                    let client = acct_client(&self.device_id);
                                    match otp_send(&client, self.otp_flag, &self.otp_context) {
                                        Ok(_) => self.log("已重新发送验证码".into()),
                                        Err(e) => self.log(format!("重发失败: {e}")),
                                    }
                                }
                                if ui.button("返回登录").clicked() {
                                    self.screen = Screen::Login;
                                }
                            });
                            if !self.login_err.is_empty() {
                                ui.add_space(6.0);
                                ui.colored_label(egui::Color32::from_rgb(220, 80, 80), &self.login_err);
                            }
                        });
                });
            });
    }

    fn captcha_ui(&mut self, ctx: &egui::Context) {
        egui::CentralPanel::default().show(ctx, |ui| {
            ui.vertical_centered(|ui| {
                ui.add_space(30.0);
                ui.heading("需要图形验证码");
                if let Some(tex) = &self.captcha_tex {
                    ui.add(egui::Image::from_texture(tex));
                }
                ui.horizontal(|ui| {
                    ui.label("验证码");
                    ui.text_edit_singleline(&mut self.captcha_code);
                });
                if ui.button("提交").clicked() {
                    self.do_captcha_submit(ctx);
                }
                if !self.login_err.is_empty() {
                    ui.colored_label(egui::Color32::from_rgb(220, 80, 80), &self.login_err);
                }
            });
        });
    }

    fn room_dids(&self, hid: u64, rid: u64) -> Option<Vec<String>> {
        for h in &self.homes {
            if h.get("id").map(jid).unwrap_or(0) == hid {
                if let Some(rooms) = h.get("roomlist").and_then(|r| r.as_array()) {
                    for room in rooms {
                        if room.get("id").map(jid).unwrap_or(0) == rid {
                            return Some(
                                room.get("dids")
                                    .and_then(|d| d.as_array())
                                    .map(|ds| ds.iter().filter_map(|d| d.as_str().map(|s| s.to_string())).collect())
                                    .unwrap_or_default(),
                            );
                        }
                    }
                }
            }
        }
        None
    }

    /// 品类：决定图标、检查器分支
    fn cat_of(model: &str) -> &'static str {
        let m = model;
        if m.contains("light") {
            "light"
        } else if m.contains("plug") || m.contains("fitting") {
            "plug"
        } else if m.contains("acpartner") {
            "ac"
        } else if m.contains("aircondition") {
            "irac"
        } else if m.contains("fan") {
            "fan"
        } else if m.contains("camera") {
            "cam"
        } else if m.contains("wifispeaker") {
            "spk"
        } else if m.contains("tv") {
            "tv"
        } else if m.contains("router") {
            "router"
        } else if m.contains("vacuum") {
            "vac"
        } else if m.contains("washer") {
            "wash"
        } else if m.contains("dry") {
            "dry"
        } else if m.contains("dishwasher") {
            "dish"
        } else if m.contains("feeder") {
            "feeder"
        } else if m.contains("magic_touch") {
            "mass"
        } else if m.contains("juicer") {
            "blend"
        } else if m.contains("fryer") {
            "fry"
        } else if m.contains("kettle") {
            "kettle"
        } else if m.contains("sensor_ht") || m.contains("thermo") {
            "sense"
        } else if m.contains("scales") {
            "scale"
        } else if m.contains("bpm") {
            "bpm"
        } else if m.contains("printer") {
            "printer"
        } else if m.contains("remote") {
            "sw"
        } else if m.contains("watch") {
            "watch"
        } else if m.contains("phone") {
            "phone"
        } else {
            "other"
        }
    }

    /// 三档控制：1=电源拨杆 2=开关机按钮 3=仅在线/离线
    fn tier_of(&self, did: &str, model: &str) -> u8 {
        const T1: [&str; 10] = [
            "975217582", "308449355", "1094576355", "532598107", "427715215", "437025520",
            "570988103", "672633064", "1075428719", "1192544701",
        ];
        const T2: [&str; 7] = [
            "1174806277", "732672552", "911635073", "834403023", "2244065670", "1095551598",
            "2013770613",
        ];
        if T1.contains(&did) {
            return 1;
        }
        if T2.contains(&did) {
            return 2;
        }
        let c = Self::cat_of(model);
        match c {
            "light" | "plug" | "ac" | "fan" | "cam" => 1,
            "vac" | "wash" | "dry" | "dish" | "mass" | "tv" => 2,
            _ => 3,
        }
    }

    /// 图标色块底色（macOS 浅色系 tint）
    fn tile_tint(cat: &str) -> egui::Color32 {
        match cat {
            "light" => egui::Color32::from_rgb(232, 244, 255),
            "plug" => egui::Color32::from_rgb(232, 244, 255),
            "fan" => egui::Color32::from_rgb(230, 248, 245),
            "ac" | "irac" => egui::Color32::from_rgb(233, 246, 255),
            "cam" => egui::Color32::from_rgb(243, 235, 255),
            "spk" => egui::Color32::from_rgb(255, 235, 240),
            "tv" => egui::Color32::from_rgb(238, 238, 255),
            "router" => egui::Color32::from_rgb(235, 244, 255),
            "vac" | "wash" | "dry" | "dish" => egui::Color32::from_rgb(232, 246, 238),
            _ => egui::Color32::from_rgb(242, 242, 245),
        }
    }

    fn icon_color(cat: &str) -> egui::Color32 {
        match cat {
            "light" => egui::Color32::from_rgb(108, 189, 255),
            "plug" => egui::Color32::from_rgb(10, 132, 255),
            "fan" => egui::Color32::from_rgb(48, 176, 160),
            "ac" | "irac" => egui::Color32::from_rgb(0, 122, 255),
            "cam" => egui::Color32::from_rgb(175, 82, 222),
            "spk" => egui::Color32::from_rgb(255, 45, 85),
            "tv" => egui::Color32::from_rgb(88, 86, 214),
            "vac" | "wash" | "dry" | "dish" => egui::Color32::from_rgb(52, 199, 89),
            "router" => egui::Color32::from_rgb(0, 122, 255),
            _ => egui::Color32::from_rgb(142, 142, 147),
        }
    }

    /// T2 设备的开机状态：从扩展属性读真实通道
    fn boot_on(&self, did: &str, model: &str) -> Option<bool> {
        let e = self.ext.get(did)?;
        if model.contains("vacuum") {
            return e.get("2,9").and_then(|v| v.as_str()).map(|s| s == "on");
        }
        if model.contains("tv") {
            return e.get("7,1").and_then(|v| v.as_bool());
        }
        e.get("2,1").and_then(|v| v.as_bool())
    }

    /// T1 开关状态
    fn power_on(&self, did: &str) -> Option<bool> {
        self.states.get(did).and_then(|s| s.parse::<bool>().ok().or_else(|| (s == "true").then_some(true)))
    }

    fn ext_get(&self, did: &str, key: &str) -> Option<Value> {
        self.ext.get(did)?.get(key).cloned()
    }

    /// 下发单个属性并回读刷新缓存
    fn set_p(&mut self, did: &str, si: u32, pi: u32, v: Value) {
        let Some(s) = self.session.clone() else { return };
        match s.miot_set(did, si, pi, v.clone()) {
            Ok(r) => {
                let code = r.get("code").and_then(|c| c.as_i64()).unwrap_or(-1);
                self.log(format!("[{did}] set ({si},{pi})={v} code={code}"));
                if code == 0 {
                    std::thread::sleep(std::time::Duration::from_millis(700));
                    if let Ok(rb) = s.miot_get(did, si, pi) {
                        if rb.get("code").and_then(|c| c.as_i64()) == Some(0) {
                            let val = rb.get("value").cloned().unwrap_or(Value::Null);
                            let e = self.ext.entry(did.to_string()).or_default();
                            e[format!("{si},{pi}")] = val;
                        }
                    }
                }
            }
            Err(e) => self.log(format!("[{did}] set ({si},{pi}) 失败: {e}")),
        }
    }

    /// T2 开关机按钮：按型号走真实通道
    fn boot_power(&mut self, did: &str, model: &str, on: bool) {
        if model.contains("vacuum") {
            self.set_p(did, 2, 9, json!(if on { "on" } else { "off" }));
        } else if model.contains("tv") {
            self.set_p(did, 7, 1, json!(on));
        } else {
            self.set_p(did, 2, 1, json!(on));
        }
        // 回读开机状态
        if let Some(s) = self.session.clone() {
            if let Ok(r) = s.miot_get(did, 2, 1) {
                if r.get("code").and_then(|c| c.as_i64()) == Some(0) {
                    let val = r.get("value").cloned().unwrap_or(Value::Null);
                    let e = self.ext.entry(did.to_string()).or_default();
                    e["2,1"] = val;
                }
            }
        }
    }

    /// 简约线条家电 pictogram（矢量绘制，对应原型图标）
    fn draw_pictogram(p: &egui::Painter, cat: &str, c: egui::Pos2, col: egui::Color32) {
        let st = egui::Stroke::new(1.5, col);
        let seg = |a: egui::Pos2, b: egui::Pos2| egui::Shape::line_segment([a, b], st);
        let cir = |r: f32| egui::Shape::circle_stroke(c, r, st);
        let rct = |w: f32, h: f32, rr: f32, dy: f32| {
            egui::Shape::rect_stroke(
                egui::Rect::from_center_size(egui::pos2(c.x, c.y + dy), egui::vec2(w, h)),
                rr,
                st,
            )
        };
        match cat {
            "light" => {
                p.add(cir(5.0));
                p.add(seg(egui::pos2(c.x - 3.0, c.y + 6.0), egui::pos2(c.x + 3.0, c.y + 6.0)));
                p.add(seg(egui::pos2(c.x - 2.0, c.y + 8.0), egui::pos2(c.x + 2.0, c.y + 8.0)));
            }
            "plug" => {
                p.add(rct(10.0, 8.0, 2.0, 2.0));
                p.add(seg(egui::pos2(c.x - 3.0, c.y - 7.0), egui::pos2(c.x - 3.0, c.y - 2.0)));
                p.add(seg(egui::pos2(c.x + 3.0, c.y - 7.0), egui::pos2(c.x + 3.0, c.y - 2.0)));
            }
            "fan" => {
                p.add(cir(2.0));
                for a in 0..3 {
                    let ang = std::f32::consts::TAU / 3.0 * a as f32 - 1.5708;
                    p.add(egui::Shape::circle_stroke(
                        egui::pos2(c.x + ang.cos() * 6.5, c.y + ang.sin() * 6.5),
                        3.0,
                        st,
                    ));
                }
            }
            "ac" | "irac" => {
                p.add(rct(15.0, 8.0, 2.0, -1.0));
                p.add(seg(egui::pos2(c.x - 5.0, c.y), egui::pos2(c.x + 5.0, c.y)));
                p.add(seg(egui::pos2(c.x - 5.0, c.y + 2.5), egui::pos2(c.x + 5.0, c.y + 2.5)));
            }
            "cam" => {
                p.add(rct(14.0, 10.0, 3.0, 0.0));
                p.add(egui::Shape::circle_stroke(c, 3.0, st));
            }
            "spk" => {
                p.add(rct(9.0, 15.0, 4.0, 0.0));
                p.add(egui::Shape::circle_stroke(egui::pos2(c.x, c.y - 2.0), 2.5, st));
                p.add(seg(egui::pos2(c.x - 2.0, c.y + 4.0), egui::pos2(c.x + 2.0, c.y + 4.0)));
            }
            "tv" => {
                p.add(rct(15.0, 9.0, 1.5, -1.5));
                p.add(seg(egui::pos2(c.x - 4.0, c.y + 5.0), egui::pos2(c.x + 4.0, c.y + 5.0)));
            }
            "router" => {
                p.add(rct(14.0, 5.0, 2.0, 2.0));
                p.add(seg(egui::pos2(c.x - 4.0, c.y - 2.0), egui::pos2(c.x - 4.0, c.y - 7.0)));
                p.add(seg(egui::pos2(c.x + 4.0, c.y - 2.0), egui::pos2(c.x + 4.0, c.y - 7.0)));
            }
            "vac" => {
                p.add(cir(7.0));
                p.add(egui::Shape::circle_stroke(egui::pos2(c.x, c.y - 2.0), 2.0, st));
            }
            "wash" | "dry" | "dish" => {
                p.add(rct(13.0, 14.0, 2.0, 0.0));
                p.add(egui::Shape::circle_stroke(egui::pos2(c.x, c.y + 1.0), 3.5, st));
                p.add(seg(egui::pos2(c.x - 4.0, c.y - 5.0), egui::pos2(c.x - 1.0, c.y - 5.0)));
            }
            "feeder" => {
                p.add(seg(egui::pos2(c.x - 6.0, c.y - 6.0), egui::pos2(c.x + 6.0, c.y - 6.0)));
                p.add(seg(egui::pos2(c.x + 6.0, c.y - 6.0), egui::pos2(c.x + 3.0, c.y + 2.0)));
                p.add(seg(egui::pos2(c.x + 3.0, c.y + 2.0), egui::pos2(c.x - 3.0, c.y + 2.0)));
                p.add(seg(egui::pos2(c.x - 3.0, c.y + 2.0), egui::pos2(c.x - 6.0, c.y - 6.0)));
                p.add(egui::Shape::circle_stroke(egui::pos2(c.x, c.y + 6.0), 2.0, st));
            }
            "mass" => {
                p.add(cir(6.5));
                p.add(egui::Shape::circle_stroke(c, 2.5, st));
            }
            "blend" => {
                p.add(seg(egui::pos2(c.x - 5.0, c.y - 7.0), egui::pos2(c.x + 5.0, c.y - 7.0)));
                p.add(seg(egui::pos2(c.x + 5.0, c.y - 7.0), egui::pos2(c.x + 3.0, c.y + 2.0)));
                p.add(seg(egui::pos2(c.x + 3.0, c.y + 2.0), egui::pos2(c.x - 3.0, c.y + 2.0)));
                p.add(seg(egui::pos2(c.x - 3.0, c.y + 2.0), egui::pos2(c.x - 5.0, c.y - 7.0)));
                p.add(seg(egui::pos2(c.x - 5.0, c.y + 5.0), egui::pos2(c.x + 5.0, c.y + 5.0)));
            }
            "fry" => {
                p.add(rct(12.0, 9.0, 2.0, 1.0));
                p.add(seg(egui::pos2(c.x + 6.0, c.y - 2.0), egui::pos2(c.x + 9.0, c.y - 5.0)));
            }
            "kettle" => {
                p.add(rct(9.0, 10.0, 3.0, 1.0));
                p.add(seg(egui::pos2(c.x - 4.5, c.y - 2.0), egui::pos2(c.x - 7.0, c.y - 5.0)));
            }
            "sense" | "bpm" => {
                p.add(rct(10.0, 12.0, 3.0, 0.0));
                p.add(egui::Shape::circle_stroke(c, 2.0, st));
            }
            "scale" => {
                p.add(rct(14.0, 5.0, 2.5, 3.0));
                p.add(egui::Shape::circle_stroke(egui::pos2(c.x, c.y - 3.0), 3.0, st));
            }
            "printer" => {
                p.add(rct(12.0, 7.0, 1.5, 2.0));
                p.add(rct(8.0, 4.0, 1.0, -3.0));
            }
            "sw" => {
                p.add(cir(7.0));
                p.add(egui::Shape::circle_stroke(c, 2.0, st));
            }
            "watch" => {
                p.add(rct(8.0, 9.0, 2.0, 0.0));
                p.add(seg(egui::pos2(c.x - 2.5, c.y - 7.0), egui::pos2(c.x + 2.5, c.y - 7.0)));
                p.add(seg(egui::pos2(c.x - 2.5, c.y + 7.0), egui::pos2(c.x + 2.5, c.y + 7.0)));
            }
            "phone" => {
                p.add(rct(7.0, 14.0, 2.0, 0.0));
                p.add(seg(egui::pos2(c.x - 1.5, c.y + 5.0), egui::pos2(c.x + 1.5, c.y + 5.0)));
            }
            _ => {
                p.add(cir(7.0));
            }
        }
    }

    fn device_card(&mut self, ui: &mut egui::Ui, row: &DeviceRow, w: f32) {
        let did = row.did.clone();
        let online = row.online.unwrap_or(false);
        let tier = self.tier_of(&did, &row.model);
        let cat = Self::cat_of(&row.model);
        let sel = self.detail.as_deref() == Some(did.as_str());
        self.device_card_rect(ui, row, egui::Rect::from_min_size(ui.cursor().min, egui::vec2(w, 56.0)))
    }

    /// 按给定 rect 绘制设备卡片（网格绝对坐标用）
    fn device_card_rect(&mut self, ui: &mut egui::Ui, row: &DeviceRow, rect: egui::Rect) {
        let w = rect.width();
        let did = row.did.clone();
        let online = row.online.unwrap_or(false);
        let tier = self.tier_of(&did, &row.model);
        let cat = Self::cat_of(&row.model);
        let sel = self.detail.as_deref() == Some(did.as_str());
        ui.painter().rect(
            rect,
            12.0,
            egui::Color32::WHITE,
            egui::Stroke::new(
                if sel { 1.5 } else { 1.0 },
                if sel {
                    egui::Color32::from_rgb(108, 189, 255)
                } else {
                    egui::Color32::from_rgb(232, 232, 235)
                },
            ),
        );
        // 整卡透明点击层（先放，拨杆/按钮后放盖在其上仍可点）
        let card_resp = ui.put(
            rect,
            egui::Button::new("").frame(false).fill(egui::Color32::TRANSPARENT),
        );
        let dim = !online;
        let tile = egui::Rect::from_min_size(
            egui::pos2(rect.min.x + 8.0, rect.center().y - 20.0),
            egui::vec2(40.0, 40.0),
        );
        ui.painter().rect(
            tile,
            10.0,
            if dim {
                egui::Color32::from_rgb(240, 240, 242)
            } else {
                Self::tile_tint(cat)
            },
            egui::Stroke::NONE,
        );
        Self::draw_pictogram(
            ui.painter(),
            cat,
            egui::pos2(tile.center().x, tile.center().y),
            if dim {
                egui::Color32::from_rgb(170, 170, 175)
            } else {
                Self::icon_color(cat)
            },
        );
        let x0 = rect.min.x + 56.0;
        let name_w = (w - 56.0 - 56.0).max(40.0);
        ui.put(
            egui::Rect::from_min_size(egui::pos2(x0, rect.min.y + 10.0), egui::vec2(name_w, 17.0)),
            egui::Label::new(
                egui::RichText::new(row.name.clone())
                    .strong()
                    .size(13.0)
                    .color(egui::Color32::from_rgb(29, 29, 31)),
            )
            .truncate(true),
        );
        let green = egui::Color32::from_rgb(52, 199, 89);
        let gray = egui::Color32::from_rgb(174, 174, 178);
        let (stxt, dot) = if !online {
            ("离线".to_string(), None)
        } else if tier == 1 {
            match self.power_on(&did) {
                Some(true) => ("已打开".to_string(), Some(green)),
                Some(false) => ("已关闭".to_string(), Some(gray)),
                None => ("读取中…".to_string(), Some(gray)),
            }
        } else if tier == 2 {
            match self.boot_on(&did, &row.model) {
                Some(true) => ("已开机".to_string(), Some(green)),
                Some(false) => ("已关机".to_string(), Some(gray)),
                None => ("在线".to_string(), Some(green)),
            }
        } else {
            ("在线".to_string(), Some(green))
        };
        if let Some(dc) = dot {
            ui.painter().circle_filled(egui::pos2(x0 + 3.0, rect.min.y + 38.0), 3.0, dc);
        }
        ui.put(
            egui::Rect::from_min_size(
                egui::pos2(x0 + if dot.is_some() { 10.0 } else { 0.0 }, rect.min.y + 31.0),
                egui::vec2(name_w, 14.0),
            ),
            egui::Label::new(
                egui::RichText::new(stxt)
                    .size(11.0)
                    .color(egui::Color32::from_rgb(110, 110, 115)),
            )
            .truncate(true),
        );
        if online {
            if tier == 1 {
                let on = self.power_on(&did).unwrap_or(false);
                let tr = egui::Rect::from_min_size(
                    egui::pos2(rect.max.x - 52.0, rect.center().y - 11.0),
                    egui::vec2(40.0, 22.0),
                );
                let tr_resp = ui.put(tr, egui::Button::new("").frame(false));
                ui.painter().rect(
                    tr,
                    11.0,
                    if on {
                        egui::Color32::from_rgb(108, 189, 255)
                    } else {
                        egui::Color32::from_rgb(233, 233, 236)
                    },
                    egui::Stroke::NONE,
                );
                let kx = if on { tr.max.x - 11.0 } else { tr.min.x + 11.0 };
                ui.painter().circle_filled(egui::pos2(kx, tr.center().y), 9.0, egui::Color32::WHITE);
                if tr_resp.clicked() {
                    self.toggle_power(&did, !on);
                }
            } else if tier == 2 {
                let on = self.boot_on(&did, &row.model).unwrap_or(false);
                let br = egui::Rect::from_min_size(
                    egui::pos2(rect.max.x - 52.0, rect.center().y - 12.0),
                    egui::vec2(44.0, 24.0),
                );
                let bresp = ui.put(
                    br,
                    egui::Button::new(
                        egui::RichText::new(if on { "关机" } else { "开机" }).size(12.0),
                    )
                    .fill(if on {
                        egui::Color32::from_rgb(108, 189, 255)
                    } else {
                        egui::Color32::from_rgb(242, 242, 245)
                    })
                    .rounding(12.0),
                );
                if bresp.clicked() {
                    self.boot_power(&did, &row.model, !on);
                }
            }
        }
        if card_resp.clicked() {
            self.detail = Some(did.clone());
            self.raw_endpoint = 0;
            self.set_raw_template();
            self.raw_resp.clear();
            if let Some(b) = self.states_b.get(&did).and_then(|v| v.parse::<i32>().ok()) {
                self.brig = b;
            }
            self.read_state(&did);
        }
    }

    fn room_name_of(&self, did: &str) -> String {
        let hid = self
            .sel_home
            .or_else(|| self.homes.first().and_then(|h| h.get("id").map(|v| jid(&v))));
        for h in &self.homes {
            if let Some(hid) = hid {
                if h.get("id").map(jid).unwrap_or(0) != hid {
                    continue;
                }
            }
            if let Some(rooms) = h.get("roomlist").and_then(|r| r.as_array()) {
                for room in rooms {
                    if let Some(ds) = room.get("dids").and_then(|d| d.as_array()) {
                        if ds.iter().any(|d| jstr_flex(d) == did) {
                            return room
                                .get("name")
                                .and_then(|v| v.as_str())
                                .unwrap_or("?")
                                .to_string();
                        }
                    }
                }
            }
        }
        "未分组".to_string()
    }

    /// macOS segmented control 风格：灰底容器 + 选中白片
    fn seg_row(&mut self, ui: &mut egui::Ui, opts: &[&str], cur: &str) -> Option<String> {
        let mut picked = None;
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.horizontal(|ui| {
                for o in opts {
                    let sel = *o == cur;
                    let btn = egui::Button::new(egui::RichText::new(*o).size(12.0)).fill(if sel {
                        egui::Color32::WHITE
                    } else {
                        egui::Color32::TRANSPARENT
                    });
                    if ui.add(btn).clicked() {
                        picked = Some(o.to_string());
                    }
                }
            });
        });
        picked
    }

    fn cells(ui: &mut egui::Ui, vals: &[(&str, &str)]) {
        ui.horizontal(|ui| {
            for (b, s) in vals {
                egui::Frame::default()
                    .fill(egui::Color32::WHITE)
                    .stroke(egui::Stroke::new(1.0, egui::Color32::from_rgb(236, 236, 240)))
                    .rounding(10.0)
                    .inner_margin(egui::Margin::same(8.0))
                    .show(ui, |ui| {
                        ui.vertical(|ui| {
                            ui.label(egui::RichText::new(*b).strong().size(15.0));
                            ui.label(
                                egui::RichText::new(*s)
                                    .size(10.5)
                                    .color(egui::Color32::from_rgb(142, 142, 147)),
                            );
                        });
                    });
                ui.add_space(6.0);
            }
        });
    }

    /// 右侧检查器：控制 / 实时数据 / 动作 / 设置 四段式
    fn inspector_ui(&mut self, ui: &mut egui::Ui, row: &DeviceRow) {
        let did = row.did.clone();
        let cat = Self::cat_of(&row.model);
        let tier = self.tier_of(&did, &row.model);
        let online = row.online.unwrap_or(false);
        // 头部卡片：大图标 + 名称 + 房间·型号 + 在线状态
        egui::Frame::default()
            .fill(egui::Color32::WHITE)
            .stroke(egui::Stroke::new(1.0, egui::Color32::from_rgb(232, 232, 235)))
            .rounding(12.0)
            .inner_margin(12.0)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    let (tr, _) =
                        ui.allocate_exact_size(egui::vec2(44.0, 44.0), egui::Sense::hover());
                    // 头部统一用蓝色米家 M logo（同登录页/侧栏品牌标）
                    draw_m_logo(ui.ctx(), ui.painter(), tr);
                    ui.add_space(10.0);
                    ui.vertical(|ui| {
                        ui.label(egui::RichText::new(&row.name).strong().size(15.0));
                        ui.label(
                            egui::RichText::new(format!(
                                "{} · {}",
                                self.room_name_of(&did),
                                row.model
                            ))
                            .size(11.5)
                            .color(egui::Color32::from_rgb(110, 110, 115)),
                        );
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(
                            egui::RichText::new(if online { "在线" } else { "离线" })
                                .size(11.5)
                                .color(egui::Color32::from_rgb(110, 110, 115)),
                        );
                        let (r, _) = ui.allocate_exact_size(egui::vec2(8.0, 8.0), egui::Sense::hover());
                        ui.painter().circle_filled(
                            r.center(),
                            3.0,
                            if online {
                                egui::Color32::from_rgb(52, 199, 89)
                            } else {
                                egui::Color32::from_rgb(174, 174, 178)
                            },
                        );
                    });
                });
            });
        ui.add_space(14.0);
        ui.label(
            egui::RichText::new("控制")
                .strong()
                .size(11.0)
                .color(egui::Color32::from_rgb(110, 110, 115)),
        );
        ui.add_space(4.0);
        // 控制卡片
        egui::Frame::default()
            .fill(egui::Color32::from_rgb(248, 248, 250))
            .stroke(egui::Stroke::new(1.0, egui::Color32::from_rgb(236, 236, 240)))
            .rounding(12.0)
            .inner_margin(12.0)
            .show(ui, |ui| {
        if tier == 1 {
            let mut on = self.power_on(&did).unwrap_or(false);
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("电源").size(13.0));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.toggle_value(&mut on, "").changed() {
                        self.toggle_power(&did, on);
                    }
                });
            });
        } else if tier == 2 {
            let on = self.boot_on(&did, &row.model).unwrap_or(false);
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("开关机").size(13.0));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .add(
                            egui::Button::new(
                                egui::RichText::new(if on { "关机" } else { "开机" }).size(12.0),
                            )
                            .fill(if on {
                                egui::Color32::from_rgb(108, 189, 255)
                            } else {
                                egui::Color32::from_rgb(242, 242, 245)
                            })
                            .rounding(12.0),
                        )
                        .clicked()
                    {
                        self.boot_power(&did, &row.model, !on);
                    }
                });
            });
        }
        match cat {
            "light" => {
                let si = match self.probes.get(&did) {
                    Some(Probe::Miot(si, _)) => *si,
                    _ => 2,
                };
                let mut b = self.brig;
                ui.add(egui::Slider::new(&mut b, 1..=100).text("亮度"));
                if ui.button("应用亮度").clicked() {
                    self.brig = b;
                    self.set_brig(&did);
                }
                if let Some(ct) = self.ext_get(&did, "2,3").and_then(|v| v.as_i64()) {
                    ui.horizontal(|ui| {
                        if ui.button(format!("色温 {ct}K → 暖光")).clicked() {
                            self.set_p(&did, si, 3, json!(2700));
                        }
                        if ui.button("→ 冷光").clicked() {
                            self.set_p(&did, si, 3, json!(6000));
                        }
                    });
                }
            }
            "plug" => {
                let cuco = row.model.contains("cuco");
                let w = if cuco {
                    self.ext_get(&did, "11,2").and_then(|v| v.as_f64())
                } else {
                    self.ext_get(&did, "5,6")
                        .and_then(|v| v.as_i64())
                        .map(|i| i as f64)
                };
                let v = self.ext_get(&did, "5,3").and_then(|v| v.as_i64());
                // 电量计数器单位经云端增量实测确认：
                //  cuco.plug.v3 (11,1) = 今日电量，整数 kWh（与米家 App 一致）
                //  chuangmi.plug.212a01 (5,1) = 累计电量，单位 0.01 kWh（36W 跑 4 分钟 +1）
                let (e_val, e_lab) = if cuco {
                    let kwh = self.ext_get(&did, "11,1").and_then(|v| v.as_i64()).unwrap_or(0);
                    (format!("{kwh} 度"), "今日电量".to_string())
                } else {
                    let raw = self.ext_get(&did, "5,1").and_then(|v| v.as_i64()).unwrap_or(0);
                    (format!("{:.2} 度", raw as f64 / 100.0), "累计电量".to_string())
                };
                ui.add_space(4.0);
                Self::cells(
                    ui,
                    &[
                        (
                            &format!("{:.0}W", w.unwrap_or(0.0)),
                            "实时功率",
                        ),
                        (&e_val, &e_lab),
                        (&format!("{}V", v.unwrap_or(220)), "电压"),
                    ],
                );
            }
            "ac" => {
                let t = self.ext_get(&did, "2,3").and_then(|v| v.as_f64()).unwrap_or(26.0);
                let mut t2 = t as f32;
                ui.add(egui::Slider::new(&mut t2, 16.0..=30.0).text("温度"));
                if ui.button("应用温度").clicked() {
                    self.set_p(&did, 2, 3, json!(t2));
                }
                let m = self.ext_get(&did, "2,2").and_then(|v| v.as_i64()).unwrap_or(0);
                let opts = ["制冷", "制热", "送风", "除湿"];
                let cur = opts[m as usize % 4];
                if let Some(p) = self.seg_row(ui, &opts, cur) {
                    self.set_p(&did, 2, 2, json!(opts.iter().position(|o| *o == p.as_str()).unwrap_or(0)));
                }
                let f = self.ext_get(&did, "3,1").and_then(|v| v.as_i64()).unwrap_or(0);
                let opts = ["自动", "低风", "中风", "高风"];
                let cur = opts[f as usize % 4];
                if let Some(p) = self.seg_row(ui, &opts, cur) {
                    self.set_p(&did, 3, 1, json!(opts.iter().position(|o| *o == p.as_str()).unwrap_or(0)));
                }
            }
            "irac" => {
                let t = self.ext_get(&did, "2,2").and_then(|v| v.as_f64()).unwrap_or(24.0);
                let mut t2 = t as f32;
                ui.add(egui::Slider::new(&mut t2, 16.0..=30.0).text("温度"));
                if ui.button("应用温度").clicked() {
                    self.set_p(&did, 2, 2, json!(t2));
                }
                let opts = ["制冷", "制热", "送风", "除湿"];
                let m = self.ext_get(&did, "2,1").and_then(|v| v.as_i64()).unwrap_or(0);
                if let Some(p) = self.seg_row(ui, &opts, opts[m as usize % 4]) {
                    self.set_p(&did, 2, 1, json!(opts.iter().position(|o| *o == p.as_str()).unwrap_or(0)));
                }
            }
            "fan" => {
                let opts = ["自然", "睡眠", "强劲"];
                let m = self.ext_get(&did, "2,3").and_then(|v| v.as_i64()).unwrap_or(0);
                if let Some(p) = self.seg_row(ui, &opts, opts[m as usize % 3]) {
                    self.set_p(&did, 2, 3, json!(opts.iter().position(|o| *o == p.as_str()).unwrap_or(0)));
                }
                let swing = self.ext_get(&did, "2,4").and_then(|v| v.as_bool()).unwrap_or(false);
                let mut sw = swing;
                ui.horizontal(|ui| {
                    ui.label("摆风");
                    if ui.toggle_value(&mut sw, "").changed() {
                        self.set_p(&did, 2, 4, json!(sw));
                    }
                });
            }
            "cam" => {
                let opts = ["关闭", "自动", "开启"];
                let n = self.ext_get(&did, "2,3").and_then(|v| v.as_i64()).unwrap_or(1);
                if let Some(p) = self.seg_row(ui, &opts, opts[n as usize % 3]) {
                    self.set_p(&did, 2, 3, json!(opts.iter().position(|o| *o == p.as_str()).unwrap_or(1)));
                }
                // 实时画面
                ui.add_space(8.0);
                if ui
                    .add(
                        egui::Button::new(
                            egui::RichText::new("打开实时画面").size(13.0).strong(),
                        )
                        .fill(egui::Color32::from_rgb(108, 189, 255))
                        .min_size(egui::vec2(240.0, 32.0)),
                    )
                    .clicked()
                {
                    self.open_camera(row);
                }
                if let Some(ip) = row.raw.get("localip").and_then(|v| v.as_str()) {
                    ui.add_space(4.0);
                    ui.label(
                        egui::RichText::new(format!("局域网 IP：{ip}"))
                            .size(11.0)
                            .color(egui::Color32::from_rgb(110, 110, 115)),
                    );
                }
                // 中继：在外面（不同网络）看画面时，填家里常开机器的 tailscale IP
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new("中转")
                            .size(11.5)
                            .color(egui::Color32::from_rgb(110, 110, 115)),
                    );
                    let mut relay = self.cam_relay.clone();
                    let resp = ui.add(
                        egui::TextEdit::singleline(&mut relay)
                            .hint_text("留空=仅局域网直连；填 IP=先试直连、不通自动走中继")
                            .desired_width(220.0),
                    );
                    if resp.changed() {
                        self.cam_relay = relay;
                        self.save_config();
                    }
                });
                ui.label(
                    egui::RichText::new(
                        "中继需在家里机器上运行 camrelay.exe（UDP+TCP 32108）",
                    )
                    .size(10.0)
                    .color(egui::Color32::from_rgb(150, 150, 155)),
                );
            }
            "spk" => {
                let v = self.ext_get(&did, "2,1").and_then(|v| v.as_i64()).unwrap_or(30);
                let mut v2 = v as f32;
                ui.add(egui::Slider::new(&mut v2, 0.0..=100.0).text("音量"));
                if ui.button("应用音量").clicked() {
                    self.set_p(&did, 2, 1, json!(v2 as i32));
                }
            }
            "tv" => {
                let v = self.ext_get(&did, "4,1").and_then(|v| v.as_i64()).unwrap_or(20);
                let mut v2 = v as f32;
                ui.add(egui::Slider::new(&mut v2, 0.0..=100.0).text("音量"));
                if ui.button("应用音量").clicked() {
                    self.set_p(&did, 4, 1, json!(v2 as i32));
                }
            }
            "router" => {
                let c = self.ext_get(&did, "2,3").and_then(|v| v.as_i64()).unwrap_or(0);
                let d = self.ext_get(&did, "2,1").and_then(|v| v.as_i64()).unwrap_or(0);
                let u = self.ext_get(&did, "2,2").and_then(|v| v.as_i64()).unwrap_or(0);
                ui.add_space(4.0);
                Self::cells(
                    ui,
                    &[
                        (&format!("{c} 台"), "在线终端"),
                        (&format!("{d}"), "下载(KB/s)"),
                        (&format!("{u}"), "上传(KB/s)"),
                    ],
                );
            }
            "vac" => {
                let opts = ["安静", "标准", "强力"];
                let s = self.ext_get(&did, "2,11").and_then(|v| v.as_i64()).unwrap_or(1);
                if let Some(p) = self.seg_row(ui, &opts, opts[(s as usize).saturating_sub(1).min(2)]) {
                    self.set_p(&did, 2, 11, json!(opts.iter().position(|o| *o == p.as_str()).unwrap_or(1) + 1));
                }
                let st = self.ext_get(&did, "2,1").and_then(|v| v.as_i64()).unwrap_or(0);
                let bat = self.ext_get(&did, "3,1").and_then(|v| v.as_i64()).unwrap_or(0);
                ui.add_space(4.0);
                Self::cells(
                    ui,
                    &[(&format!("状态 {st}"), "清扫状态"), (&format!("{bat}%"), "电量")],
                );
            }
            "wash" | "dry" | "dish" => {
                let opts: &[&str] = if row.model.contains("v13") {
                    &["快洗15m", "煮洗", "仅脱水"]
                } else if row.model.contains("32") {
                    &["混合洗", "快洗15m", "除菌洗", "单脱水"]
                } else if row.model.contains("d04") {
                    &["标准", "熨烫", "除菌", "单烘干"]
                } else {
                    &["标准", "轻柔", "快速", "除菌"]
                };
                let m = self.ext_get(&did, "2,3").and_then(|v| v.as_i64()).unwrap_or(0);
                if let Some(p) = self.seg_row(ui, opts, opts[(m as usize).saturating_sub(1).min(opts.len() - 1)]) {
                    self.set_p(&did, 2, 3, json!(opts.iter().position(|o| *o == p.as_str()).unwrap_or(0) + 1));
                }
                let left = ["2,7", "2,10", "2,5"]
                    .iter()
                    .find_map(|k| self.ext_get(&did, k).and_then(|v| v.as_i64()))
                    .unwrap_or(0);
                let door = ["2,9", "2,16", "2,7"]
                    .iter()
                    .find_map(|k| self.ext_get(&did, k).and_then(|v| v.as_i64()));
                ui.add_space(4.0);
                Self::cells(
                    ui,
                    &[
                        (
                            &if left > 0 { format!("{left} 分钟") } else { "—".into() },
                            "剩余时间",
                        ),
                        (
                            &match door {
                                Some(0) | None => "已关门".to_string(),
                                _ => "已开门".to_string(),
                            },
                            "门状态",
                        ),
                    ],
                );
            }
            "mass" => {
                let heat = self.ext_get(&did, "2,3").and_then(|v| v.as_bool()).unwrap_or(false);
                let mut h = heat;
                ui.horizontal(|ui| {
                    ui.label("热敷");
                    if ui.toggle_value(&mut h, "").changed() {
                        self.set_p(&did, 2, 3, json!(h));
                    }
                });
            }
            "feeder" => {
                let left = self.ext_get(&did, "2,6").and_then(|v| v.as_i64()).unwrap_or(0);
                ui.horizontal(|ui| {
                    if ui.button("一键加饭").clicked() {
                        self.set_p(&did, 2, 25, json!(true));
                    }
                    ui.label(format!("余粮 {left}%"));
                });
            }
            "blend" => {
                ui.horizontal(|ui| {
                    if ui.button("开始料理").clicked() {
                        self.set_p(&did, 3, 1, json!("start"));
                    }
                    if ui.button("停止").clicked() {
                        self.set_p(&did, 3, 1, json!("stop"));
                    }
                });
            }
            "fry" => {
                ui.horizontal(|ui| {
                    if ui.button("开始烹饪(180°C/30min)").clicked() {
                        self.set_p(&did, 3, 4, json!(180));
                        self.set_p(&did, 3, 3, json!(30));
                    }
                });
            }
            "kettle" => {
                ui.horizontal(|ui| {
                    if ui.button("烧水").clicked() {
                        self.set_p(&did, 3, 2, json!(true));
                    }
                });
            }
            "sense" => {
                let t = self.ext_get(&did, "2,1").and_then(|v| v.as_f64());
                let h = self.ext_get(&did, "2,2").and_then(|v| v.as_f64());
                let bat = self.ext_get(&did, "3,1").and_then(|v| v.as_i64());
                ui.add_space(4.0);
                if let Some(t) = t {
                    let hs = h.map(|x| format!("{x:.0}%")).unwrap_or_else(|| "—".into());
                    Self::cells(
                        ui,
                        &[
                            (&format!("{t:.1}°"), "温度"),
                            (&hs, "湿度"),
                            (&format!("{}%", bat.unwrap_or(0)), "电池"),
                        ],
                    );
                } else if let Some(bat) = bat {
                    Self::cells(ui, &[(&format!("{bat}%"), "电池")]);
                }
            }
            "scale" | "bpm" | "watch" => {
                let bat = self
                    .ext_get(&did, "13,10")
                    .or_else(|| self.ext_get(&did, "3,1003"))
                    .or_else(|| self.ext_get(&did, "6,1"))
                    .and_then(|v| v.as_i64());
                if let Some(bat) = bat {
                    ui.add_space(4.0);
                    Self::cells(ui, &[(&format!("{bat}%"), "电池")]);
                }
            }
            _ => {}
        }
            });
        ui.add_space(14.0);
        ui.label(
            egui::RichText::new("设备信息")
                .strong()
                .size(11.0)
                .color(egui::Color32::from_rgb(110, 110, 115)),
        );
        ui.add_space(4.0);
        egui::Frame::default()
            .fill(egui::Color32::from_rgb(248, 248, 250))
            .stroke(egui::Stroke::new(1.0, egui::Color32::from_rgb(236, 236, 240)))
            .rounding(12.0)
            .inner_margin(12.0)
            .show(ui, |ui| {
                Self::info_row(ui, "房间", &self.room_name_of(&did));
                Self::info_row(ui, "型号", &row.model);
                if let Some(fw) = row.raw.get("fwVersion").and_then(|v| v.as_str()) {
                    Self::info_row(ui, "固件版本", fw);
                }
                Self::info_row(
                    ui,
                    "在线状态",
                    if online { "在线" } else { "离线" },
                );
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new("Token")
                            .size(12.0)
                            .color(egui::Color32::from_rgb(110, 110, 115)),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .small_button(
                                egui::RichText::new("复制")
                                    .size(11.0)
                                    .color(egui::Color32::from_rgb(108, 189, 255)),
                            )
                            .clicked()
                        {
                            ui.ctx().copy_text(row.token.clone());
                            self.log(format!("[{did}] token 已复制"));
                        }
                        ui.label(
                            egui::RichText::new(format!(
                                "{}…",
                                &row.token.chars().take(8).collect::<String>()
                            ))
                            .monospace()
                            .size(11.0)
                            .color(egui::Color32::from_rgb(60, 60, 67)),
                        );
                    });
                });
                ui.add_space(6.0);
                if ui
                    .add(
                        egui::Button::new(egui::RichText::new("关闭详情面板").size(12.0))
                            .min_size(egui::vec2(240.0, 28.0)),
                    )
                    .clicked()
                {
                    self.detail = None;
                }
            });
        ui.add_space(14.0);
        egui::CollapsingHeader::new(
            egui::RichText::new("原始接口控制台")
                .size(11.0)
                .color(egui::Color32::from_rgb(110, 110, 115)),
        )
        .show(ui, |ui| {
        let cur = self.raw_endpoint;
        egui::ComboBox::from_id_source("raw_ep2")
            .selected_text(format!("{cur}"))
            .show_ui(ui, |ui| {
                let labels = [
                    "/home/device_list",
                    "/homeroom/gethome",
                    "/miotspec/prop/get",
                    "/miotspec/prop/set",
                    "/miotspec/action",
                    "/home/rpc/<did>",
                ];
                for (idx, lb) in labels.iter().enumerate() {
                    if ui.selectable_label(cur == idx, *lb).clicked() {
                        self.raw_endpoint = idx;
                        self.set_raw_template();
                    }
                }
            });
        ui.add(
            egui::TextEdit::multiline(&mut self.raw_data)
                .desired_rows(5)
                .desired_width(f32::INFINITY),
        );
        if ui.button("发送请求").clicked() {
            self.send_raw();
        }
        if !self.raw_resp.is_empty() {
            egui::ScrollArea::vertical()
                .max_height(200.0)
                .show(ui, |ui| {
                    ui.monospace(&self.raw_resp);
                });
        }
        });
    }

    /// 打开摄像头实时画面窗口
    fn open_camera(&mut self, row: &DeviceRow) {
        // 已有会话先停掉
        if let Some(mut s) = self.cam_session.take() {
            s.stop();
        }
        let sess = match self.session.clone() {
            Some(s) => s,
            None => {
                self.log("未登录，无法打开摄像头".into());
                return;
            }
        };
        let ip = row
            .raw
            .get("localip")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let relay = self.cam_relay.trim().to_string();
        if ip.is_empty() && relay.is_empty() {
            self.log(format!("[{}] 设备无局域网 IP 且未设中继，无法拉流", row.did));
            return;
        }
        let relay_opt = if relay.is_empty() {
            None
        } else {
            Some(relay.clone())
        };
        match CamSession::open(
            sess,
            row.name.clone(),
            row.did.clone(),
            row.model.clone(),
            ip.clone(),
            relay_opt,
        ) {
            Ok(s) => {
                self.cam_session = Some(s);
                self.cam_open = true;
                self.cam_title = row.name.clone();
                self.cam_status = "正在连接…".into();
                self.cam_frame = None;
                self.cam_tex = None;
                if relay.is_empty() {
                    self.log(format!("[{}] 打开实时画面（直连 {ip}）", row.did));
                } else {
                    self.log(format!(
                        "[{}] 打开实时画面（经中继 {relay} → {ip}）",
                        row.did
                    ));
                }
            }
            Err(e) => {
                self.log(format!("[{}] 摄像头启动失败: {e}", row.did));
            }
        }
    }

    /// 设备信息行：左灰标签右值
    fn info_row(ui: &mut egui::Ui, k: &str, v: &str) {
        ui.horizontal(|ui| {
            ui.label(
                egui::RichText::new(k)
                    .size(12.0)
                    .color(egui::Color32::from_rgb(110, 110, 115)),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(
                    egui::RichText::new(v)
                        .size(12.0)
                        .color(egui::Color32::from_rgb(60, 60, 67)),
                );
            });
        });
    }

    fn main_ui(&mut self, ctx: &egui::Context) {
        ctx.style_mut(|s| s.visuals.panel_fill = egui::Color32::from_rgb(245, 245, 247));
        let white = egui::Color32::WHITE;
        let hair = egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(232, 232, 235));

        // 左侧栏：品牌 + 全部 + 房间分组容器
        egui::SidePanel::left("homes")
            .resizable(false)
            .default_width(190.0)
            .frame(egui::Frame::default().fill(white).stroke(hair).inner_margin(10.0))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    let (r, _) = ui.allocate_exact_size(egui::vec2(22.0, 22.0), egui::Sense::hover());
                    draw_m_logo(ctx, ui.painter(), r);
                    ui.add_space(6.0);
                    ui.strong("米家");
                });
                ui.add_space(10.0);
                if ui
                    .selectable_label(self.sel_home.is_none() && self.sel_room.is_none(), "全部设备")
                    .clicked()
                {
                    self.sel_home = None;
                    self.sel_room = None;
                }
                ui.add_space(6.0);
                let hid = self
                    .sel_home
                    .or_else(|| self.homes.first().and_then(|h| h.get("id").map(|v| jid(&v))));
                if let Some(hid) = hid {
                    if let Some(h) = self
                        .homes
                        .iter()
                        .find(|h| h.get("id").map(jid).unwrap_or(0) == hid)
                    {
                        egui::Frame::group(ui.style()).show(ui, |ui| {
                            if let Some(rooms) = h.get("roomlist").and_then(|r| r.as_array()) {
                                for room in rooms {
                                    let rid = room.get("id").map(jid).unwrap_or(0);
                                    let rname =
                                        room.get("name").and_then(|v| v.as_str()).unwrap_or("?");
                                    let cnt = room
                                        .get("dids")
                                        .and_then(|d| d.as_array())
                                        .map(|a| a.len())
                                        .unwrap_or(0);
                                    let on = self.sel_home == Some(hid) && self.sel_room == Some(rid);
                                    ui.horizontal(|ui| {
                                        if ui
                                            .add(
                                                egui::Button::new(
                                                    egui::RichText::new(rname.to_string())
                                                        .size(13.0)
                                                        .color(if on {
                                                            egui::Color32::from_rgb(108, 189, 255)
                                                        } else {
                                                            egui::Color32::from_rgb(60, 60, 67)
                                                        }),
                                                )
                                                .frame(false),
                                            )
                                            .clicked()
                                        {
                                            self.sel_home = Some(hid);
                                            self.sel_room = Some(rid);
                                        }
                                        ui.with_layout(
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                ui.label(
                                                    egui::RichText::new(cnt.to_string())
                                                        .size(11.0)
                                                        .color(egui::Color32::from_rgb(142, 142, 147)),
                                                );
                                            },
                                        );
                                    });
                                }
                            }
                        });
                    }
                }
                ui.add_space(10.0);
                ui.with_layout(egui::Layout::bottom_up(egui::Align::LEFT), |ui| {
                    if let Some(s) = &self.session {
                        ui.small(format!("账号 {}", s.username));
                    }
                    if ui.button("退出登录").clicked() {
                        self.session = None;
                        self.devices.clear();
                        self.screen = Screen::Login;
                    }
                });
            });

        // 右侧检查器
        if self.detail.is_some() {
            egui::SidePanel::right("detail")
                .resizable(true)
                .default_width(320.0)
                .frame(egui::Frame::default().fill(white).stroke(hair).inner_margin(14.0))
                .show(ctx, |ui| {
                    let did = self.detail.clone().unwrap_or_default();
                    let row = self.devices.iter().find(|d| d.did == did).cloned();
                    let Some(row) = row else {
                        // 设备列表尚未加载完成，等待而不是直接关闭面板
                        ctx.request_repaint_after(std::time::Duration::from_millis(500));
                        return;
                    };
                    egui::ScrollArea::vertical().show(ui, |ui| {
                        self.inspector_ui(ui, &row);
                    });
                });
        }

        // 中央：工具栏 + 紧凑卡片网格
        egui::CentralPanel::default()
            .frame(egui::Frame::default().fill(egui::Color32::from_rgb(245, 245, 247)))
            .show(ctx, |ui| {
                let filter_dids: Option<Vec<String>> = match (self.sel_home, self.sel_room) {
                    (Some(h), Some(r)) => self.room_dids(h, r),
                    (Some(h), None) => self.home_dids(h),
                    (None, _) => None,
                };
                let q = self.search.to_lowercase();
                let rows: Vec<DeviceRow> = self
                    .devices
                    .iter()
                    .filter(|d| match &filter_dids {
                        Some(dids) => dids.contains(&d.did),
                        None => true,
                    })
                    .filter(|d| {
                        q.is_empty()
                            || d.name.to_lowercase().contains(&q)
                            || d.model.to_lowercase().contains(&q)
                    })
                    .cloned()
                    .collect();
                ui.horizontal(|ui| {
                    ui.add_sized(
                        egui::vec2(240.0, 26.0),
                        egui::TextEdit::singleline(&mut self.search).hint_text("搜索设备 / 型号"),
                    );
                    ui.add_space(10.0);
                    ui.label(
                        egui::RichText::new(format!("{} 台设备", rows.len()))
                            .size(12.0)
                            .color(egui::Color32::from_rgb(110, 110, 115)),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button("刷新设备").clicked() {
                            self.refresh_data();
                        }
                    });
                });
                ui.add_space(6.0);
                let avail = ui.available_width() - 16.0; // 预留滚动条
                let cols = (((avail + 10.0) / 206.0).floor().max(1.0)) as usize;
                let w = (avail - (cols as f32 - 1.0) * 10.0) / cols as f32;
                let rows_n = rows.len().div_ceil(cols);
                // 滚动区内一次性分配整块网格区域，卡片坐标纯算术，杜绝逐行光标漂移
                egui::ScrollArea::vertical()
                    .id_source("grid_scroll")
                    .show(ui, |ui| {
                        let (gr, _) = ui.allocate_exact_size(
                            egui::vec2(avail, rows_n as f32 * 66.0 - 10.0),
                            egui::Sense::hover(),
                        );
                        for (i, row) in rows.iter().enumerate() {
                            let r = i / cols;
                            let c = i % cols;
                            let rect = egui::Rect::from_min_size(
                                egui::pos2(
                                    gr.min.x + c as f32 * (w + 10.0),
                                    gr.min.y + r as f32 * 66.0,
                                ),
                                egui::vec2(w, 56.0),
                            );
                            self.device_card_rect(ui, row, rect);
                        }
                    });
            });
    }
}

/// 窗口标题：Windows 上不再叫 Mac
const APP_TITLE: &str = if cfg!(windows) {
    "米家 Windows"
} else {
    "米家 Mac"
};

fn main() -> Result<(), eframe::Error> {
    // eframe 默认会在运行时把窗口图标设成 egui 自带的「黑底白 e」，
    // 导致应用一进 Dock 图标就变黑 e。这里用内嵌的蓝色米家图标覆盖它。
    let app_icon = std::sync::Arc::new(
        eframe::icon_data::from_png_bytes(APP_ICON_PNG)
            .expect("内嵌应用图标必须是合法 PNG"),
    );
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1280.0, 800.0])
            .with_position([80.0, 60.0])
            .with_title(APP_TITLE)
            .with_icon(app_icon),
        ..Default::default()
    };
    eframe::run_native(
        APP_TITLE,
        options,
        Box::new(|_cc| Box::new(MijiaApp::default())),
    )
}