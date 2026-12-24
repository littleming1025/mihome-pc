//! camrelay —— 摄像头流转发器（部署在家里常开的机器上）
//!
//! 用法：camrelay.exe [目标IP] [端口]
//! 默认：camrelay.exe 192.168.31.155 32108
//!
//! 在 0.0.0.0:端口 同时监听 UDP 与 TCP，1:1 转发到目标摄像头的同端口。
//! 远端机器（mac app）连本机的 tailscale IP:端口，即可穿透回家 LAN 拉流。
//! UDP 按客户端地址保持固定出口 socket（稳定 NAT 映射，cs2 握手/媒体流不断）。

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;

fn main() {
    let target = std::env::args().nth(1).unwrap_or_else(|| "192.168.31.155".into());
    let port: u16 = std::env::args()
        .nth(2)
        .and_then(|s| s.parse().ok())
        .unwrap_or(32108);
    println!("camrelay: 0.0.0.0:{port} -> {target}:{port} (UDP+TCP)");

    // ---- TCP 转发 ----
    let tl = TcpListener::bind(("0.0.0.0", port)).expect("TCP bind 失败");
    let t_tcp = target.clone();
    thread::spawn(move || {
        for cs in tl.incoming() {
            let Ok(mut cs) = cs else { continue };
            let t = t_tcp.clone();
            thread::spawn(move || {
                let Ok(mut up) = TcpStream::connect(format!("{t}:{port}")) else {
                    return;
                };
                let _ = cs.set_read_timeout(None);
                let mut csw = match cs.try_clone() {
                    Ok(c) => c,
                    Err(_) => return,
                };
                // 上行：客户端 -> 摄像头
                let up_w = up.try_clone().expect("up try_clone 失败");
                thread::spawn(move || {
                    let mut upw = up_w;
                    let mut b = vec![0u8; 65536];
                    loop {
                        match cs.read(&mut b) {
                            Ok(0) | Err(_) => break,
                            Ok(n) => {
                                if upw.write_all(&b[..n]).is_err() {
                                    break;
                                }
                            }
                        }
                    }
                });
                // 下行：摄像头 -> 客户端
                let mut b = vec![0u8; 65536];
                loop {
                    match up.read(&mut b) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            if csw.write_all(&b[..n]).is_err() {
                                break;
                            }
                        }
                    }
                }
            });
        }
    });

    // ---- UDP 转发：每客户端固定出口 ----
    let us = UdpSocket::bind(("0.0.0.0", port)).expect("UDP bind 失败");
    let clients: Arc<Mutex<HashMap<String, (SocketAddr, UdpSocket)>>> =
        Arc::new(Mutex::new(HashMap::new()));
    let (tx, rx) = mpsc::channel::<(String, Vec<u8>)>();

    // 回传线程：把摄像头回包发回对应客户端
    {
        let us = us.try_clone().expect("us try_clone 失败");
        let clients = clients.clone();
        thread::spawn(move || {
            while let Ok((key, data)) = rx.recv() {
                let addr = clients.lock().unwrap().get(&key).map(|(a, _)| *a);
                if let Some(a) = addr {
                    let _ = us.send_to(&data, a);
                }
            }
        });
    }

    let mut buf = [0u8; 2048];
    loop {
        let Ok((n, from)) = us.recv_from(&mut buf) else {
            continue;
        };
        let key = from.to_string();
        let mut map = clients.lock().unwrap();
        let out = if let Some((_, s)) = map.get(&key) {
            s.try_clone().expect("出口 socket try_clone 失败")
        } else {
            // 新客户端：建固定出口 socket 连摄像头，并起回读线程
            let Ok(out) = UdpSocket::bind("0.0.0.0:0") else {
                continue;
            };
            if out.connect(format!("{target}:{port}")).is_err() {
                continue;
            }
            let Ok(out2) = out.try_clone() else {
                continue;
            };
            let tx2 = tx.clone();
            let key2 = key.clone();
            thread::spawn(move || {
                let mut b = vec![0u8; 2048];
                loop {
                    match out2.recv(&mut b) {
                        Ok(n) => {
                            if tx2.send((key2.clone(), b[..n].to_vec())).is_err() {
                                break;
                            }
                        }
                        Err(_) => break,
                    }
                }
            });
            map.insert(key.clone(), (from, out.try_clone().expect("出口 socket try_clone 失败")));
            out
        };
        let _ = out.send(&buf[..n]);
    }
}