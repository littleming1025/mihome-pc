//! 米家云 API 客户端（小米账号登录 + MIoT 设备控制）
//! 算法对齐 PiotrMachowski/Xiaomi-cloud-tokens-extractor 与 Yonsm/MiService。

use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use rand::RngCore;
use serde_json::{json, Value};
use sha1::Sha1;
use sha2::{Digest, Sha256};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

pub const UA_LOGIN: &str = "APP/com.xiaomi.mihome APPV/11.3.203 iosPassportSDK/4.2.50 iOS/26.3.1 MK/aVBob25lMTcsMg== DEVT/aVBob25l DEVS/aU9T BRA/QXBwbGU= L/zh_CN";
pub const UA_OTP: &str = "Mozilla/5.0 (iPhone; CPU iPhone OS 18_7 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Mobile/15E148 iOS/26.3.1 MiHome/11.3.203 iPhone/iPhone17,2 DeviceId/D84D9205859533D504042022029B988E6F7DD180 APP/com.xiaomi.mihome APPV/11.3.203 Platform/iPhone Region/CN L/zh_CN";
pub const UA_MIIO: &str = "iOS-18.5-9.6.603-iPhone12,3--D7744744F7AF32F0544445285880DD63E47D9BE9-8816080-84A3F44E137B71AE-iPhone";

const ACCOUNT: &str = "https://account.xiaomi.com";
const JSON_PREFIX: &str = "&&&START&&&";


pub fn b64dec(s: &str) -> Result<Vec<u8>, String> {
    B64.decode(s.trim()).map_err(|e| format!("base64 解码失败: {e}"))
}

pub fn md5_hex_upper(s: &str) -> String {
    let d = md5::compute(s.as_bytes());
    let mut hex = String::with_capacity(32);
    for b in d.iter() {
        hex.push_str(&format!("{:02x}", b));
    }
    hex.to_uppercase()
}

pub fn gen_device_id() -> String {
    const C: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
    let mut s = String::new();
    let mut r = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut r);
    for b in r {
        s.push(C[(b % 36) as usize] as char);
    }
    s
}

pub fn gen_nonce() -> String {
    let mut b = vec![0u8; 8];
    rand::thread_rng().fill_bytes(&mut b);
    let t = (SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
        / 60) as u32;
    b.extend_from_slice(&t.to_be_bytes());
    B64.encode(b)
}

pub fn sign_nonce(ssecurity: &str, nonce: &str) -> Result<String, String> {
    let mut h = Sha256::new();
    h.update(b64dec(ssecurity)?);
    h.update(b64dec(nonce)?);
    Ok(B64.encode(h.finalize()))
}

/// 手写 HMAC-SHA256（避免 hmac crate 版本 API 差异）
fn hmac_sha256(key: &[u8], msg: &[u8]) -> [u8; 32] {
    let mut k = [0u8; 64];
    if key.len() > 64 {
        k[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        k[..key.len()].copy_from_slice(key);
    }
    let mut ipad = [0x36u8; 64];
    let mut opad = [0x5cu8; 64];
    for i in 0..64 {
        ipad[i] ^= k[i];
        opad[i] ^= k[i];
    }
    let mut inner = Sha256::new();
    inner.update(ipad);
    inner.update(msg);
    let inner_digest = inner.finalize();
    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner_digest);
    outer.finalize().into()
}

fn hmac_sha256_b64(key: &[u8], msg: &str) -> String {
    B64.encode(hmac_sha256(key, msg.as_bytes()))
}

fn strip_prefix(text: &str) -> &str {
    text.strip_prefix(JSON_PREFIX).unwrap_or(text)
}

fn parse_json(text: &str) -> Result<Value, String> {
    // 按字符截断，避免在多字节 UTF-8 字符中间切开导致 panic
    let preview: String = text.chars().take(500).collect();
    serde_json::from_str(strip_prefix(text)).map_err(|e| format!("JSON 解析失败: {e}\n原文: {preview}"))
}

/// 账号域客户端（带 cookie jar，用于登录 / OTP 链路）
pub fn acct_client(device_id: &str) -> reqwest::blocking::Client {
    use reqwest::cookie::Jar;
    let jar = Arc::new(Jar::default());
    let url: reqwest::Url = ACCOUNT.parse().unwrap();
    jar.add_cookie_str(&format!("sdkVersion=3.9; deviceId={device_id}; Path=/; Domain=.xiaomi.com"), &url);
    reqwest::blocking::Client::builder()
        .cookie_provider(jar)
        .user_agent(UA_LOGIN)
        .build()
        .unwrap()
}

// ---------------- 登录 ----------------

/// 第一步：serviceLogin，返回含 _sign 的 JSON（或 code==0 的完整会话）
pub fn login_step1(client: &reqwest::blocking::Client, username: &str, device_id: &str) -> Result<Value, String> {
    let resp = client
        .get(format!("{ACCOUNT}/pass/serviceLogin?sid=xiaomiio&_json=true"))
        .header("Cookie", format!("sdkVersion=3.9; deviceId={device_id}; userId={username}"))
        .header("User-Agent", UA_LOGIN)
        .send()
        .map_err(|e| format!("serviceLogin 请求失败: {e}"))?;
    let text = resp.text().map_err(|e| e.to_string())?;
    parse_json(&text)
}

/// 第二步：serviceLoginAuth2，返回 JSON（含 ssecurity 即成功；或 notificationUrl / captchaUrl）
pub fn login_step2(
    client: &reqwest::blocking::Client,
    username: &str,
    password: &str,
    sign: &str,
    qs: &str,
    capt_code: Option<&str>,
) -> Result<Value, String> {
    let mut form: Vec<(&str, String)> = vec![
        ("_json", "true".into()),
        ("qs", qs.to_string()),
        ("sid", "xiaomiio".into()),
        ("_sign", sign.to_string()),
        ("callback", "https://sts.api.io.mi.com/sts".into()),
        ("user", username.to_string()),
        ("hash", md5_hex_upper(password)),
    ];
    if let Some(c) = capt_code {
        form.push(("captCode", c.to_string()));
    }
    let resp = client
        .post(format!("{ACCOUNT}/pass/serviceLoginAuth2"))
        .header("User-Agent", UA_LOGIN)
        .form(&form)
        .send()
        .map_err(|e| format!("serviceLoginAuth2 请求失败: {e}"))?;
    let text = resp.text().map_err(|e| e.to_string())?;
    parse_json(&text)
}

/// 用 location + nonce + ssecurity 换取 serviceToken
pub fn fetch_service_token(
    client: &reqwest::blocking::Client,
    location: &str,
    nonce: &str,
    ssecurity: &str,
) -> Result<String, String> {
    let nsec = format!("nonce={nonce}&{ssecurity}");
    let client_sign = B64.encode(Sha1::digest(nsec.as_bytes()));
    let encoded: String = form_urlencoded::byte_serialize(client_sign.as_bytes()).collect();
    let resp = client
        .get(format!("{location}&clientSign={encoded}"))
        .header("User-Agent", UA_LOGIN)
        .send()
        .map_err(|e| format!("serviceToken 请求失败: {e}"))?;
    let status = resp.status();
    let mut token = None;
    for v in resp.headers().get_all("set-cookie") {
        if let Ok(s) = v.to_str() {
            for part in s.split(';') {
                let p = part.trim();
                if let Some(rest) = p.strip_prefix("serviceToken=") {
                    token = Some(rest.to_string());
                }
            }
        }
    }
    if token.is_none() {
        for c in resp.cookies() {
            if c.name() == "serviceToken" {
                token = Some(c.value().to_string());
            }
        }
    }
    match token {
        Some(t) => Ok(t),
        None => {
            let body = resp.text().unwrap_or_default();
            Err(format!("未取得 serviceToken (HTTP {status}): {}", &body[..body.len().min(300)]))
        }
    }
}

// ---------------- 扫码登录 ----------------

/// 第一步：获取二维码图片地址、登录页地址、长轮询地址
pub fn qr_get_login_info(client: &reqwest::blocking::Client) -> Result<(String, String, String), String> {
    let dc = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis();
    let resp = client
        .get(format!("{ACCOUNT}/longPolling/loginUrl"))
        .query(&[
            ("_qrsize", "480"),
            ("qs", "%3Fsid%3Dxiaomiio%26_json%3Dtrue"),
            ("callback", "https://sts.api.io.mi.com/sts"),
            ("_hasLogo", "false"),
            ("sid", "xiaomiio"),
            ("serviceParam", ""),
            ("_locale", "zh_CN"),
            ("_dc", dc.to_string().as_str()),
        ])
        .header("User-Agent", UA_LOGIN)
        .send()
        .map_err(|e| format!("获取二维码地址失败: {e}"))?;
    let v = parse_json(&resp.text().map_err(|e| e.to_string())?)?;
    let qr = v.get("qr").and_then(|x| x.as_str()).ok_or("响应缺少 qr")?.to_string();
    let login_url = v.get("loginUrl").and_then(|x| x.as_str()).unwrap_or("").to_string();
    let lp = v.get("lp").and_then(|x| x.as_str()).ok_or("响应缺少 lp")?.to_string();
    Ok((qr, login_url, lp))
}

/// 下载二维码图片
pub fn qr_download_image(client: &reqwest::blocking::Client, qr_url: &str) -> Result<Vec<u8>, String> {
    let resp = client
        .get(qr_url)
        .send()
        .map_err(|e| format!("下载二维码图片失败: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("下载二维码失败 HTTP {}", resp.status()));
        }
    Ok(resp.bytes().map_err(|e| e.to_string())?.to_vec())
}

/// 长轮询等待扫码确认；返回含 ssecurity 的完整登录 JSON。
/// notify 回调用于把轮询进度回传给 UI 日志。
pub fn qr_wait_login(
    client: &reqwest::blocking::Client,
    lp_url: &str,
    timeout_secs: u64,
    notify: impl Fn(String),
) -> Result<Value, String> {
    let start = std::time::Instant::now();
    loop {
        if start.elapsed().as_secs() > timeout_secs {
            return Err("二维码已过期，请重新获取".into());
        }
        match client.get(lp_url).timeout(std::time::Duration::from_secs(45)).send() {
            Ok(resp) => {
                let status = resp.status();
                let text = resp.text().map_err(|e| e.to_string())?;
                if status.is_success() {
                    let preview: String = text.chars().take(200).collect();
                    notify(format!("长轮询返回: {preview}"));
                    let v = parse_json(&text)?;
                    if v.get("ssecurity").is_some() || v.get("userId").is_some() {
                        return Ok(v);
                    }
                    notify("扫码状态未就绪，继续等待…".into());
                } else {
                    notify(format!("长轮询 HTTP {status}，继续等待…"));
                }
            }
            Err(e) => {
                notify(format!("轮询网络抖动，继续等待: {e}"));
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
}

/// 用长轮询返回的 location 换 serviceToken
pub fn qr_fetch_service_token(
    client: &reqwest::blocking::Client,
    location: &str,
) -> Result<String, String> {
    let resp = client
        .get(location)
        .header("User-Agent", UA_LOGIN)
        .send()
        .map_err(|e| format!("换取 serviceToken 失败: {e}"))?;
    let mut token = None;
    for v in resp.headers().get_all("set-cookie") {
        if let Ok(s) = v.to_str() {
            for part in s.split(';') {
                let p = part.trim();
                if let Some(rest) = p.strip_prefix("serviceToken=") {
                    token = Some(rest.to_string());
                }
            }
        }
    }
    if token.is_none() {
        for c in resp.cookies() {
            if c.name() == "serviceToken" {
                token = Some(c.value().to_string());
            }
        }
    }
    token.ok_or_else(|| "未取得 serviceToken".to_string())
}

// ---------------- OTP 两步验证 ----------------

pub fn otp_open(client: &reqwest::blocking::Client, url: &str) -> Result<(), String> {
    let url = if url.starts_with("http") {
        url.to_string()
    } else {
        format!("{ACCOUNT}{url}")
    };
    let resp = client
        .get(&url)
        .header("User-Agent", UA_OTP)
        .send()
        .map_err(|e| format!("打开验证会话失败: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("打开验证会话失败 HTTP {}", resp.status()));
    }
    Ok(())
}

pub fn otp_list(client: &reqwest::blocking::Client, context: &str) -> Result<Value, String> {
    let resp = client
        .get(format!("{ACCOUNT}/identity/list"))
        .query(&[("sid", "xiaomiio"), ("supportedMask", "0"), ("_locale", "zh_CN"), ("context", context)])
        .header("User-Agent", UA_OTP)
        .send()
        .map_err(|e| format!("identity/list 失败: {e}"))?;
    parse_json(&resp.text().map_err(|e| e.to_string())?)
}

/// 触发发送验证码。flag: 4=手机短信, 8=邮箱
pub fn otp_send(client: &reqwest::blocking::Client, flag: u32, context: &str) -> Result<Value, String> {
    if flag == 8 {
        let resp = client
            .post(format!("{ACCOUNT}/identity/auth/sendEmailTicket"))
            .query(&[
                ("_dc", SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis().to_string()),
                ("sid", "xiaomiio".to_string()),
                ("context", context.to_string()),
                ("mask", "0".to_string()),
                ("_locale", "zh_CN".to_string()),
            ])
            .form(&[("retry", "0"), ("icode", ""), ("_json", "true")])
            .header("User-Agent", UA_OTP)
            .send()
            .map_err(|e| format!("sendEmailTicket 失败: {e}"))?;
        parse_json(&resp.text().map_err(|e| e.to_string())?)
    } else {
        let resp = client
            .get(format!("{ACCOUNT}/identity/auth/verifyPhone"))
            .query(&[("_flag", "4"), ("_json", "true")])
            .header("User-Agent", UA_OTP)
            .send()
            .map_err(|e| format!("verifyPhone 失败: {e}"))?;
        let _ = parse_json(&resp.text().unwrap_or_default());
        let resp = client
            .post(format!("{ACCOUNT}/identity/auth/sendPhoneTicket"))
            .form(&[("retry", "0"), ("icode", ""), ("_json", "true")])
            .header("User-Agent", UA_OTP)
            .send()
            .map_err(|e| format!("sendPhoneTicket 失败: {e}"))?;
        parse_json(&resp.text().map_err(|e| e.to_string())?)
    }
}

/// 提交验证码，返回含 location 的 JSON
pub fn otp_verify(
    client: &reqwest::blocking::Client,
    flag: u32,
    code: &str,
    context: &str,
) -> Result<Value, String> {
    let method = if flag == 8 { "verifyEmail" } else { "verifyPhone" };
    let resp = client
        .post(format!("{ACCOUNT}/identity/auth/{method}"))
        .query(&[
            ("_dc", SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis().to_string()),
            ("_flag", flag.to_string()),
            ("_json", "true".to_string()),
            ("sid", "xiaomiio".to_string()),
            ("context", context.to_string()),
            ("mask", "0".to_string()),
            ("_locale", "zh_CN".to_string()),
        ])
        .form(&[
            ("_flag", flag.to_string()),
            ("ticket", code.to_string()),
            ("trust", "false".to_string()),
            ("_json", "true".to_string()),
            ("retry", "0".to_string()),
            ("icode", "".to_string()),
        ])
        .header("User-Agent", UA_OTP)
        .send()
        .map_err(|e| format!("{method} 失败: {e}"))?;
    parse_json(&resp.text().map_err(|e| e.to_string())?)
}

/// OTP 完成后：跟随 location（含 confirmUrl），重做 serviceLogin 拿完整会话
pub fn otp_finish(
    client: &reqwest::blocking::Client,
    location: &str,
    device_id: &str,
) -> Result<Value, String> {
    let mut url = if location.starts_with("http") {
        location.to_string()
    } else {
        format!("{ACCOUNT}{location}")
    };
    let resp = client
        .get(&url)
        .header("User-Agent", UA_OTP)
        .send()
        .map_err(|e| format!("OTP 完成链路失败: {e}"))?;
    let final_url = resp.url().to_string();
    // 若停在确认页，跟随 confirmUrl
    if let Ok(u) = reqwest::Url::parse(&final_url) {
        if let Some(cu) = u.query_pairs().find(|(k, _)| k == "confirmUrl").map(|(_, v)| v.to_string()) {
            let _ = client.get(cu).header("User-Agent", UA_OTP).send();
        }
    }
    // 重做 serviceLogin
    url = format!("{ACCOUNT}/pass/serviceLogin?sid=xiaomiio&_json=true");
    let resp = client
        .get(&url)
        .header("Cookie", format!("sdkVersion=3.9; deviceId={device_id}"))
        .header("User-Agent", UA_LOGIN)
        .send()
        .map_err(|e| format!("OTP 后重做 serviceLogin 失败: {e}"))?;
    let v = parse_json(&resp.text().map_err(|e| e.to_string())?)?;
    if v.get("ssecurity").is_none() {
        return Err(format!("OTP 验证后登录未完成: {v}"));
    }
    Ok(v)
}

// ---------------- 会话与设备 API ----------------

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Session {
    pub username: String,
    pub password: String,
    pub region: String,
    pub device_id: String,
    pub user_id: String,
    pub pass_token: String,
    pub ssecurity: String,
    pub service_token: String,
}

impl Session {
    pub fn base(&self) -> String {
        if self.region == "cn" || self.region.is_empty() {
            "https://api.io.mi.com/app".to_string()
        } else {
            format!("https://{}.api.io.mi.com/app", self.region)
        }
    }

    /// 签名并发起一次 MIoT 云请求，返回 result 字段
    pub fn api(&self, uri: &str, data: &str) -> Result<Value, String> {
        let client = reqwest::blocking::Client::builder()
            .timeout(std::time::Duration::from_secs(20))
            .build()
            .map_err(|e| e.to_string())?;
        let nonce = gen_nonce();
        let snonce = sign_nonce(&self.ssecurity, &nonce)?;
        let msg = format!("{uri}&{snonce}&{nonce}&data={data}");
        let signature = hmac_sha256_b64(&b64dec(&snonce)?, &msg);
        let url = format!("{}{}", self.base(), uri);
        let resp = client
            .post(&url)
            .header("User-Agent", UA_MIIO)
            .header("x-xiaomi-protocal-flag-cli", "PROTOCAL-HTTP2")
            .header("Cookie", format!("userId={}; serviceToken={}", self.user_id, self.service_token))
            .form(&[
                ("_nonce", nonce),
                ("data", data.to_string()),
                ("signature", signature),
            ])
            .send()
            .map_err(|e| format!("{uri} 请求失败: {e}"))?;
        let text = resp.text().map_err(|e| e.to_string())?;
        let v: Value = parse_json(&text)?;
        let code = v.get("code").and_then(|c| c.as_i64()).unwrap_or(-1);
        if code != 0 {
            return Err(format!(
                "{uri} 返回 code={code} message={}",
                v.get("message").and_then(|m| m.as_str()).unwrap_or("?")
            ));
        }
        Ok(v.get("result").cloned().unwrap_or(Value::Null))
    }

    pub fn device_list(&self) -> Result<Vec<Value>, String> {
        let r = self.api("/home/device_list", r#"{"getVirtualModel":false,"getHuamiDevices":0}"#)?;
        Ok(r.get("list").and_then(|l| l.as_array()).cloned().unwrap_or_default())
    }

    pub fn home_list(&self) -> Result<Vec<Value>, String> {
        let r = self.api("/homeroom/gethome", "{}")?;
        if let Some(arr) = r.as_array() {
            return Ok(arr.clone());
        }
        Ok(r.get("homelist").and_then(|l| l.as_array()).cloned().unwrap_or_default())
    }

    /// 旧版 miio 命名属性读写（power / brightness 等）
    pub fn legacy_rpc(&self, did: &str, method: &str, params: Value) -> Result<Value, String> {
        let data = json!({"id":1,"method":method,"accessKey":"IOS00026747c5acafc2","params":params});
        self.api(&format!("/home/rpc/{did}"), &data.to_string())
    }

    pub fn miot_get(&self, did: &str, siid: u32, piid: u32) -> Result<Value, String> {
        let data = json!({"params":[{"did":did,"siid":siid,"piid":piid}]});
        let r = self.api("/miotspec/prop/get", &data.to_string())?;
        Ok(r.as_array().and_then(|a| a.first()).cloned().unwrap_or(Value::Null))
    }

    pub fn miot_set(&self, did: &str, siid: u32, piid: u32, value: Value) -> Result<Value, String> {
        let data = json!({"params":[{"did":did,"siid":siid,"piid":piid,"value":value}]});
        let r = self.api("/miotspec/prop/set", &data.to_string())?;
        Ok(r.as_array().and_then(|a| a.first()).cloned().unwrap_or(Value::Null))
    }
}

/// 兼容字符串/数字两种 JSON 类型取字段
pub fn jstr_pub(v: &Value, key: &str) -> Option<String> {
    jstr(v, key)
}

fn jstr(v: &Value, key: &str) -> Option<String> {
    let x = v.get(key)?;
    if let Some(s) = x.as_str() {
        return Some(s.to_string());
    }
    if let Some(n) = x.as_i64() {
        return Some(n.to_string());
    }
    if let Some(n) = x.as_u64() {
        return Some(n.to_string());
    }
    None
}

/// 从登录 JSON（serviceLoginAuth2 / OTP 后 serviceLogin / 扫码长轮询）构造 Session（不含 serviceToken）
pub fn session_from_login(
    username: &str,
    password: &str,
    region: &str,
    device_id: &str,
    v: &Value,
) -> Result<Session, String> {
    Ok(Session {
        username: username.to_string(),
        password: password.to_string(),
        region: region.to_string(),
        device_id: device_id.to_string(),
        user_id: jstr(v, "userId").ok_or("登录响应缺少 userId")?,
        pass_token: jstr(v, "passToken").unwrap_or_default(),
        ssecurity: jstr(v, "ssecurity").ok_or("登录响应缺少 ssecurity")?,
        service_token: String::new(),
    })
}