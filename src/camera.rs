//! 小米摄像头实时画面：miss/cs2 协议拉流 + ffmpeg H.265 解码
//!
//! 协议对齐 go2rtc (AlexxIT/go2rtc) pkg/xiaomi/miss：
//!  1. 云 API /v2/device/miss_get_vendor 取 {vendor, public_key, sign}
//!  2. X25519 客户端密钥对 → 与设备 public_key 求共享密钥（32B）
//!  3. cs2：UDP 32108 握手（0x30→0x41→0x42/0x43，0x43 转 TCP）
//!  4. 0x100 auth（明文 JSON）→ 0x1001 编码命令（ChaCha20 加密，前 8B 随机 nonce）
//!  5. 媒体帧：drw ch2，32B 头 + 加密 payload，header[4:8]=codecID(5=H265)
//!  6. H.265 Annex-B 流喂 ffmpeg → scale 1280x720 RGB24 → 纹理

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use chacha20::cipher::{KeyIvInit, StreamCipher};
use chacha20::ChaCha20;
use curve25519_dalek::constants::X25519_BASEPOINT;
use curve25519_dalek::montgomery::MontgomeryPoint;
use curve25519_dalek::scalar::Scalar;
use rand::RngCore;
use serde_json::{json, Value};

use crate::cloud::Session;

// ---------------- 协议常量 ----------------

const CMD_AUTH_REQ: u32 = 0x100;
const CMD_VIDEO_START: u32 = 0x102;
const CMD_ENCODED: u32 = 0x1001;

const MAGIC: u8 = 0xF1;
const MAGIC_DRW: u8 = 0xD1;
const MAGIC_TCP: u8 = 0x68;
const MSG_LAN_SEARCH: u8 = 0x30;
const MSG_PUNCH_PKT: u8 = 0x41;
const MSG_P2P_RDY_UDP: u8 = 0x42;
const MSG_P2P_RDY_TCP: u8 = 0x43;
const MSG_DRW: u8 = 0xD0;
const MSG_PING: u8 = 0xE0;
const MSG_PONG: u8 = 0xE1;
const MSG_CLOSE: u8 = 0xF0;

const CS2_PORT: u16 = 32108;
const HDR_SIZE: usize = 32;
const FRAME_W: usize = 1280;
const FRAME_H: usize = 720;
const FRAME_BYTES: usize = FRAME_W * FRAME_H * 3; // RGB24

/// 后台线程 → 主线程消息
pub enum CamMsg {
    /// RGB24 帧（1280x720）
    Frame(Vec<u8>),
    /// 状态文本（连接进度）
    Status(String),
    /// 致命错误（连接断开等）
    Err(String),
}

// ---------------- 加密 ----------------

/// 生成 X25519 密钥对：返回 (私钥 32B, 公钥 32B)
fn gen_keypair() -> ([u8; 32], [u8; 32]) {
    let mut priv_bytes = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut priv_bytes);
    let s = Scalar::from_bits(priv_bytes);
    let pub_bytes = (s * X25519_BASEPOINT).to_bytes();
    (priv_bytes, pub_bytes)
}

/// X25519 共享密钥：私钥 × 对方公钥 → 32B
fn x25519_shared(priv_bytes: &[u8; 32], pub_bytes: &[u8; 32]) -> [u8; 32] {
    let s = Scalar::from_bits(*priv_bytes);
    (s * MontgomeryPoint(*pub_bytes)).to_bytes()
}

/// ChaCha20 加密：[8B 随机 nonce][密文]，nonce12 = 00000000 + nonce8
fn enc_xor(key: &[u8; 32], src: &[u8]) -> Vec<u8> {
    let mut nonce8 = [0u8; 8];
    rand::thread_rng().fill_bytes(&mut nonce8);
    let mut out = Vec::with_capacity(8 + src.len());
    out.extend_from_slice(&nonce8);
    let mut nonce12 = [0u8; 12];
    nonce12[4..].copy_from_slice(&nonce8);
    let mut c = ChaCha20::new(key.into(), (&nonce12).into());
    let mut buf = src.to_vec();
    c.apply_keystream(&mut buf);
    out.extend_from_slice(&buf);
    out
}

fn dec_xor(key: &[u8; 32], src: &[u8]) -> Vec<u8> {
    let (nonce8, body) = src.split_at(8.min(src.len()));
    let mut nonce12 = [0u8; 12];
    nonce12[4..].copy_from_slice(nonce8);
    let mut c = ChaCha20::new(key.into(), (&nonce12).into());
    let mut buf = body.to_vec();
    c.apply_keystream(&mut buf);
    buf
}

// ---------------- cs2 连接 ----------------

enum Cs2 {
    Udp(UdpSocket),
    Tcp(TcpStream),
}

pub struct CamConn {
    cs2: Cs2,
    addr: SocketAddr,
    is_tcp: bool,
    seq0: u16,
    seq3: u16,
    /// 未拆完的累积数据（drw payload 内可能多个 [BE size][data] 块）
    pending: Vec<u8>,
    last_ping: Instant,
}

impl CamConn {
    /// UDP 握手：{F1,30,0,0} → 0x41 → 重发 → 0x42(UDP) 或 0x43(TCP，连回包地址)
    /// timeout 为握手总超时（秒）；直连与中继共用，调用方决定拨哪个地址
    fn dial(ip: &str, port: u16, timeout: u64) -> Result<CamConn, String> {
        let udp = UdpSocket::bind("0.0.0.0:0").map_err(|e| format!("UDP bind 失败: {e}"))?;
        udp.set_read_timeout(Some(Duration::from_secs(timeout)))
            .map_err(|e| e.to_string())?;
        let addr: SocketAddr = format!("{ip}:{port}")
            .parse()
            .map_err(|e| format!("地址解析失败: {e}"))?;

        let mut buf = [0u8; 1400];
        // 第一步：LAN 搜索
        udp.send_to(&[MAGIC, MSG_LAN_SEARCH, 0, 0], addr)
            .map_err(|e| format!("LAN 搜索发送失败: {e}"))?;
        let (res, addr) = Self::wait_until(&udp, addr, &mut buf, timeout, |b| b[1] == MSG_PUNCH_PKT)?;
        // 第二步：确认 P2P 就绪（重发上一步响应）
        let (res2, addr) = Self::wait_until(&udp, addr, &mut buf, timeout, |b| {
            b[1] == MSG_P2P_RDY_UDP || b[1] == MSG_P2P_RDY_TCP
        })?;

        if res2[1] == MSG_P2P_RDY_TCP {
            // TCP：连接回包地址（NAT 后的端口）
            let tcp = TcpStream::connect(addr)
                .map_err(|e| format!("TCP 连接 {addr} 失败: {e}"))?;
            tcp.set_read_timeout(Some(Duration::from_secs(30)))
                .map_err(|e| e.to_string())?;
            return Ok(CamConn {
                cs2: Cs2::Tcp(tcp),
                addr,
                is_tcp: true,
                seq0: 0,
                seq3: 0,
                pending: Vec::new(),
                last_ping: Instant::now(),
            });
        }
        // UDP：addr 已被 wait_until 更新为回包地址
        Ok(CamConn {
            cs2: Cs2::Udp(udp),
            addr,
            is_tcp: false,
            seq0: 0,
            seq3: 0,
            pending: Vec::new(),
            last_ping: Instant::now(),
        })
    }

    /// 重发 req 直到收到满足 ok 的回包（同 IP、n>=16），返回 (数据, 回包地址)
    fn wait_until(
        udp: &UdpSocket,
        addr: SocketAddr,
        buf: &mut [u8],
        timeout: u64,
        ok: impl Fn(&[u8]) -> bool,
    ) -> Result<(Vec<u8>, SocketAddr), String> {
        let start = Instant::now();
        loop {
            if start.elapsed().as_secs() > timeout {
                return Err("cs2 握手超时".into());
            }
            match udp.recv_from(buf) {
                Ok((n, from)) => {
                    if from.ip() != addr.ip() || n < 16 {
                        continue;
                    }
                    if ok(&buf[..n]) {
                        let out = buf[..n].to_vec();
                        return Ok((out, from));
                    }
                }
                Err(e) => return Err(format!("握手收包失败: {e}")),
            }
        }
    }

    /// 读一个完整消息：返回 (channel, drw payload 内容[去 8B 头])
    /// 自动处理：UDP ACK 回包、ping/pong、TCP 2B 长度前缀、drw 拆包
    fn next_msg(&mut self) -> Result<(u8, Vec<u8>), String> {
        loop {
            let mut buf = [0u8; 1400];
            let n = match self.cs2 {
                Cs2::Udp(ref mut s) => {
                    let (n, from) = s.recv_from(&mut buf).map_err(|e| format!("cs2 读超时: {e}"))?;
                    if from != self.addr {
                        continue;
                    }
                    n
                }
                Cs2::Tcp(ref mut t) => {
                    // TCP：2B BE 长度前缀 + 内容
                    let mut lenb = [0u8; 2];
                    t.read_exact(&mut lenb).map_err(|e| format!("TCP 读长度失败: {e}"))?;
                    let len = u16::from_be_bytes(lenb) as usize;
                    if len < 4 || len > 1400 {
                        continue;
                    }
                    t.read_exact(&mut buf[..len]).map_err(|e| format!("TCP 读内容失败: {e}"))?;
                    len
                }
            };
            if n < 8 {
                continue;
            }
            match buf[1] {
                MSG_DRW => {
                    // [0]=F1 [1]=D0 [2:4]=BE size [4]=D1 [5]=ch [6:8]=BE seq [8:]=payload
                    let ch = buf[5];
                    let payload = buf[8..n].to_vec();
                    // UDP 回 ACK（即使 ch 未知）
                    if !self.is_tcp {
                        if let Cs2::Udp(ref mut s) = self.cs2 {
                            let ack = [
                                MAGIC,
                                0xD1,
                                0,
                                6,
                                MAGIC_DRW,
                                ch,
                                0,
                                1,
                                buf[6],
                                buf[7],
                            ];
                            let _ = s.send_to(&ack, self.addr);
                        }
                    }
                    // keepalive：收到数据即回 ping（1s 节流）
                    if self.last_ping.elapsed().as_secs() >= 1 {
                        self.send_raw(&[MAGIC, MSG_PING, 0, 0])?;
                        self.last_ping = Instant::now();
                    }
                    // 累积拆包：[BE size][data]...
                    self.pending.extend_from_slice(&payload);
                    let mut blocks = Vec::new();
                    loop {
                        if self.pending.len() < 4 {
                            break;
                        }
                        let size = u32::from_be_bytes([
                            self.pending[0],
                            self.pending[1],
                            self.pending[2],
                            self.pending[3],
                        ]) as usize;
                        if size == 0 || size > 200000 {
                            // 损坏，丢弃 1 字节重新同步
                            self.pending.drain(..1);
                            continue;
                        }
                        if self.pending.len() < 4 + size {
                            break;
                        }
                        blocks.push(self.pending[4..4 + size].to_vec());
                        self.pending.drain(..4 + size);
                    }
                    if let Some(b) = blocks.into_iter().next() {
                        return Ok((ch, b));
                    }
                }
                MSG_PING => {
                    self.send_raw(&[MAGIC, MSG_PONG, 0, 0])?;
                }
                _ => {
                    // Pong / P2PRdy / Close / CloseAck 等：忽略
                }
            }
        }
    }

    fn send_raw(&mut self, data: &[u8]) -> Result<(), String> {
        match &mut self.cs2 {
            Cs2::Udp(ref mut s) => s
                .send_to(data, self.addr)
                .map_err(|e| format!("UDP 发送失败: {e}"))
                .map(|_| ()),
            Cs2::Tcp(ref mut t) => {
                let mut out = Vec::with_capacity(2 + data.len());
                out.extend_from_slice(&(data.len() as u16).to_be_bytes());
                out.push(MAGIC_TCP);
                out.extend_from_slice(data);
                t.write_all(&out).map_err(|e| format!("TCP 发送失败: {e}"))
            }
        }
    }

    /// 发送命令（ch0）。UDP 重传 5 次（1s 间隔），TCP 直发。
    fn write_cmd(&mut self, cmd: u32, data: &[u8]) -> Result<(), String> {
        let size = 4 + data.len(); // cmd + payload
        let mut req = Vec::with_capacity(16 + size);
        req.push(MAGIC);
        req.push(MSG_DRW);
        req.extend_from_slice(&(4 + 4 + 4 + size as u16).to_be_bytes());
        req.push(MAGIC_DRW);
        req.push(0); // ch0
        req.extend_from_slice(&self.seq0.to_be_bytes());
        self.seq0 = self.seq0.wrapping_add(1);
        req.extend_from_slice(&(4 + size as u16).to_be_bytes());
        req.extend_from_slice(&cmd.to_be_bytes());
        req.extend_from_slice(data);

        if self.is_tcp {
            self.send_raw(&req)?;
            return Ok(());
        }
        // UDP：重传直到 ACK 或超时
        for i in 0..5 {
            self.send_raw(&req)?;
            if i == 4 {
                break;
            }
            // 等 1s，期间若收到 DrwAck（buf[1]=D1 且 [2:4]=06）则停
            let mut buf = [0u8; 64];
            if let Cs2::Udp(ref mut s) = self.cs2 {
                let _ = s.set_read_timeout(Some(Duration::from_millis(1000)));
                if let Ok((n, from)) = s.recv_from(&mut buf) {
                    if from == self.addr && n >= 10 && buf[1] == 0xD1 && buf[2] == 0 && buf[3] == 6 {
                        // ACK 到达
                        let _ = s.set_read_timeout(Some(Duration::from_secs(30)));
                        return Ok(());
                    }
                }
            }
        }
        if let Cs2::Udp(ref mut s) = self.cs2 {
            let _ = s.set_read_timeout(Some(Duration::from_secs(30)));
        }
        Ok(())
    }

    /// 读取命令响应：返回 JSON 文本
    fn read_cmd_resp(&mut self) -> Result<String, String> {
        loop {
            let (ch, data) = self.next_msg()?;
            if ch == 0 && data.len() >= 4 {
                let txt = String::from_utf8_lossy(&data[4..]).to_string();
                return Ok(txt);
            }
        }
    }

    /// 编码命令（0x1001 + ChaCha20 加密 payload）
    fn write_encoded(&mut self, key: &[u8; 32], inner_cmd: u32, json_body: &str) -> Result<(), String> {
        let mut payload = Vec::with_capacity(4 + json_body.len());
        payload.extend_from_slice(&inner_cmd.to_be_bytes());
        payload.extend_from_slice(json_body.as_bytes());
        let enc = enc_xor(key, &payload);
        self.write_cmd(CMD_ENCODED, &enc)
    }

    fn close(&mut self) {
        let _ = self.send_raw(&[MAGIC, MSG_CLOSE, 0, 0]);
        match &self.cs2 {
            Cs2::Udp(_) => {}
            Cs2::Tcp(t) => {
                let _ = t.shutdown(std::net::Shutdown::Both);
            }
        }
    }
}

// ---------------- ffmpeg ----------------

/// 定位 ffmpeg：exe 同目录 → mac .app Resources → PATH
fn ffmpeg_path() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    let name = if cfg!(target_os = "windows") {
        "ffmpeg.exe"
    } else {
        "ffmpeg"
    };
    // 1. exe 同目录（Windows 便携版 / dist 目录）
    let p = dir.join(name);
    if p.exists() {
        return Some(p);
    }
    // 2. mac .app：Contents/MacOS/xxx → Contents/Resources/ffmpeg
    let res = dir.join("../Resources").join(name);
    if res.exists() {
        return Some(res);
    }
    // 3. PATH
    if let Ok(out) = std::process::Command::new("which").arg(name).output() {
        if out.status.success() {
            let p = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !p.is_empty() {
                return Some(PathBuf::from(p));
            }
        }
    }
    None
}

/// 启动 ffmpeg：H.265 Annex-B 管道输入 → 1280x720 RGB24 管道输出
fn spawn_ffmpeg(stdin_rx: Receiver<Vec<u8>>, frame_tx: Sender<CamMsg>) -> Option<JoinHandle<()>> {
    let ff = ffmpeg_path()?;
    let mut child = std::process::Command::new(&ff)
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "hevc",
            "-i",
            "pipe:0",
            "-vf",
            &format!("scale={FRAME_W}:{FRAME_H}"),
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgb24",
            "pipe:1",
        ])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .ok()?;
    let mut sin = child.stdin.take()?;
    let mut sout = child.stdout.take()?;

    // 喂流线程：收 H.265 块写 stdin
    std::thread::spawn(move || {
        while let Ok(chunk) = stdin_rx.recv() {
            if chunk.is_empty() {
                break;
            }
            if sin.write_all(&chunk).is_err() {
                break;
            }
        }
        let _ = sin.flush();
    });

    // 读帧线程：每 FRAME_BYTES 一帧发给主线程
    let handle = std::thread::spawn(move || {
        let mut buf = vec![0u8; FRAME_BYTES];
        loop {
            match sout.read_exact(&mut buf) {
                Ok(_) => {
                    if frame_tx.send(CamMsg::Frame(buf.clone())).is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
        let _ = child.wait();
    });
    Some(handle)
}

// ---------------- 会话 ----------------

pub struct CamSession {
    pub name: String,
    pub did: String,
    pub rx: Receiver<CamMsg>,
    pub stop: Sender<bool>,
    handle: Option<JoinHandle<()>>,
}

impl CamSession {
    /// 打开摄像头：云取密钥 → cs2 握手 → 拉流解码
    pub fn open(
        sess: Session,
        name: String,
        did: String,
        model: String,
        ip: String,
        relay: Option<String>,
    ) -> Result<CamSession, String> {
        let (stop_tx, stop_rx) = mpsc::channel::<bool>();
        let (frame_tx, frame_rx) = mpsc::channel::<CamMsg>();
        let name2 = name.clone();
        let did2 = did.clone();
        let h = std::thread::spawn(move || {
            let ft = frame_tx.clone();
            if let Err(e) = run(sess, name, did, model, ip, relay, ft, stop_rx) {
                let _ = frame_tx.send(CamMsg::Err(e));
            }
        });
        Ok(CamSession {
            name: name2,
            did: did2,
            rx: frame_rx,
            stop: stop_tx,
            handle: Some(h),
        })
    }

    pub fn stop(&mut self) {
        let _ = self.stop.send(true);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

/// 主流程：云取密钥 → 连接 → 拉流 → ffmpeg
fn run(
    sess: Session,
    name: String,
    did: String,
    model: String,
    ip: String,
    relay: Option<String>,
    tx: Sender<CamMsg>,
    stop_rx: Receiver<bool>,
) -> Result<(), String> {
    let _ = tx.send(CamMsg::Status(format!("正在连接 {name} ({ip})…")));

    // 1. 云取 vendor 密钥
    let (client_priv, client_public) = gen_keypair();
    let app_pubkey: String = client_public
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let params = json!({
        "app_pubkey": app_pubkey,
        "did": did,
        "support_vendors": "TUTK_CS2_MTP",
    });
    let v = sess.api("/v2/device/miss_get_vendor", &params.to_string())?;
    // go2rtc 响应结构：{vendor:{vendor:<id>, vendor_params:{p2p_id}}, public_key, sign}
    let vendor_id = v
        .get("vendor")
        .and_then(|x| x.get("vendor"))
        .and_then(|x| x.as_i64())
        .unwrap_or(-1);
    let device_public_hex = v
        .get("public_key")
        .and_then(|x| x.as_str())
        .ok_or("miss_get_vendor 缺少 public_key")?
        .to_string();
    let sign = v
        .get("sign")
        .and_then(|x| x.as_str())
        .ok_or("miss_get_vendor 缺少 sign")?
        .to_string();
    let device_public = hex_to_arr(&device_public_hex)?;
    let key = x25519_shared(&client_priv, &device_public);

    if vendor_id != 4 {
        // 1=tutk(legacy) 3=agora 6=mtp，暂只支持 cs2
        return Err(format!("该设备走 vendor={vendor_id}（暂只支持 cs2）"));
    }

    // 2. cs2 握手：优先局域网直连（短超时探活），不通才走中继
    let mut conn = if let Some(relay) = relay.as_deref() {
        if ip.is_empty() {
            // 设备无 localip，只能走中继
            CamConn::dial(relay, CS2_PORT, 15)?
        } else {
            match CamConn::dial(&ip, CS2_PORT, 4) {
                Ok(c) => {
                    let _ = tx.send(CamMsg::Status("局域网直连成功".into()));
                    c
                }
                Err(_) => {
                    let _ = tx.send(CamMsg::Status(format!(
                        "局域网不可达，切换中继 {relay}…"
                    )));
                    CamConn::dial(relay, CS2_PORT, 15)?
                }
            }
        }
    } else {
        CamConn::dial(&ip, CS2_PORT, 15)?
    };
    let _ = tx.send(CamMsg::Status("握手完成，认证中…".into()));

    // 3. auth（明文）
    let client_public_hex: String = client_public
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let auth_json = format!(
        r#"{{"public_key":"{client_public_hex}","sign":"{sign}","uuid":"","support_encrypt":0}}"#
    );
    conn.write_cmd(CMD_AUTH_REQ, auth_json.as_bytes())?;
    let resp = conn.read_cmd_resp()?;
    if !resp.contains("\"result\":\"success\"") {
        return Err(format!("认证失败: {resp}"));
    }
    let _ = tx.send(CamMsg::Status("认证成功，启动视频流…".into()));

    // 4. 启动 ffmpeg：帧直接走 tx（外部通道）
    let (feed_tx, feed_rx) = mpsc::channel::<Vec<u8>>();
    let ff = spawn_ffmpeg(feed_rx, tx.clone()).ok_or("找不到 ffmpeg（请确认 exe 同目录有 ffmpeg）")?;

    // 5. 启动视频（quality=2 hd，音频关）
    let start_body = r#"{"videoquality":2,"enableaudio":0}"#;
    conn.write_encoded(&key, CMD_VIDEO_START, start_body)?;

    // 6. 主循环：读媒体帧 → 解密 → 喂 ffmpeg
    let mut last_log = Instant::now();
    let mut frames = 0u64;
    loop {
        // 停止信号
        if stop_rx.try_recv().is_ok() {
            conn.close();
            let _ = feed_tx.send(Vec::new()); // 结束喂流线程
            break;
        }
        let (ch, data) = match conn.next_msg() {
            Ok(x) => x,
            Err(e) => {
                conn.close();
                let _ = feed_tx.send(Vec::new());
                return Err(format!("连接断开: {e}"));
            }
        };
        if ch != 2 || data.len() < HDR_SIZE {
            continue;
        }
        let hdr = &data[..HDR_SIZE];
        let codec = u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]);
        if codec != 5 {
            continue; // 非 H265（音频等）
        }
        let payload = dec_xor(&key, &data[HDR_SIZE..]);
        if payload.is_empty() {
            continue;
        }
        // H.265 Annex-B：确保以 00 00 00 01 开头（ffmpeg 能自适应，但保险起见）
        let mut chunk = payload;
        if chunk.len() < 4 || chunk[..4] != [0, 0, 0, 1] {
            let mut pre = vec![0, 0, 0, 1];
            pre.append(&mut chunk);
            chunk = pre;
        }
        if feed_tx.send(chunk).is_err() {
            break;
        }
        frames += 1;
        if last_log.elapsed().as_secs() >= 5 {
            let _ = tx.send(CamMsg::Status(format!("视频流运行中（{frames} 帧）")));
            last_log = Instant::now();
        }
    }

    // 7. 结束：等 ffmpeg 退出
    let _ = ff.join();
    let _ = tx.send(CamMsg::Status("流已结束".into()));
    Ok(())
}

fn hex_to_arr(h: &str) -> Result<[u8; 32], String> {
    let b = (0..32)
        .map(|i| u8::from_str_radix(&h[i * 2..i * 2 + 2], 16))
        .collect::<Result<Vec<u8>, _>>()
        .map_err(|e| format!("hex 解析失败: {e}"))?;
    let mut arr = [0u8; 32];
    arr.copy_from_slice(&b);
    Ok(arr)
}