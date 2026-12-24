# 米家 PC（mihome-pc）

用 Rust + egui/eframe 重写的米家（Mi Home）桌面客户端，macOS 与 Windows 双平台原生运行，UI 贴近米家手机 App（白卡片、圆角、蓝色 accent）。

## 功能

- 扫码 / 账号密码登录（小米云 MIoT 私有协议，直连 api.io.mi.com）
- 设备列表：房间分组、开关状态、型号
- 三档控制规则按 miot-spec 规格书逐型号实装（枚举档 / 布尔档 / 调光等）
- 详情页 5s 轮询实时数据：功率、电压、电量
- 插座电量单位按实测校准：chuangmi.plug.212a01 = 累计电量（0.01 度/格），cuco.plug.v3 = 今日电量（整数度）
- **摄像头实时画面**：详情页点「打开实时画面」弹出独立窗口看实时流。走小米 miss/cs2 私有协议（X25519 共享密钥 + ChaCha20 加密 + UDP/TCP 握手），H.265 流经捆绑的 ffmpeg 解码为 1280x720 RGB 显示。需与摄像头在同一局域网（直连设备 localip，非云端中转）。

## 平台

| 平台 | 架构 | 产物 |
| --- | --- | --- |
| macOS | x86_64（Intel，13.7.6 实测） | `米家.app`（bundle.sh 装入 /Applications） |
| Windows | x86_64 | `米家.exe`（单文件，无运行时依赖） |

## 构建

### macOS

```sh
cargo build --release
zsh bundle.sh   # 生成 build/米家.app 并拷贝到 /Applications
```

### Windows 原生

安装 Rust（MSVC 工具链）后直接：

```sh
cargo build --release
```

### macOS 交叉编译 Windows exe

用 zig 充当 mingw 工具链 + niXman mingw-w64 导入库，一键脚本：

```sh
sh scripts/setup-win-cross.sh   # 下载 zig 0.17.1 与 mingw 16.2.0 ucrt，生成 ~/mingwshim 链接 shim
sh scripts/build-win.sh         # 产出 dist/米家.exe 与 dist/米家-windows-x86_64.zip
```

交叉链接要点（shim 已处理，手动配置时注意）：

- rustc 的 windows-gnu 链接线自带 `-lmsvcrt -lmingw32 …` 与 `-nodefaultlibs`，和 zig 自带 ucrt 冲突（duplicate `_exit`），shim 全部剥掉；
- 链接线带任何显式 `-l` 时 zig 会跳过默认 DLL 自动导入集，因此 shim 显式补全 kernel32/user32/gdi32/ole32/uiautomationcore/imm32/opengl32 等系统导入库；
- `_Unwind_*` 由 niXman 的 libgcc（`-lgcc_eh`）提供。

## 目录

```
src/main.rs      UI 与设备逻辑（egui）
src/cloud.rs     小米云签名链（nonce/snonce/hmac_sha256）与 MIoT API
src/camera.rs    摄像头 miss/cs2 拉流（X25519/ChaCha20/UDP 握手）+ ffmpeg 解码管道
src/bin/camrelay.rs  流转发器（部署在家里常开机器，经 tailscale 远程拉流）
bundle.sh        macOS .app 打包（含 ffmpeg 进 Resources）
scripts/         Windows 交叉工具链安装与构建
dist/ffmpeg/     双平台静态 ffmpeg（H.265 解码）
```

## 摄像头实时画面

- 协议：小米 miss（Mi Secure Streaming），cs2 变体。云 API `/v2/device/miss_get_vendor` 取设备公钥与签名 → X25519 求共享密钥 → UDP 32108 握手（0x30→0x41→0x42/0x43，0x43 转 TCP）→ 0x100 认证 → 0x1001 编码命令拉流。
- 解码：H.265 Annex-B 流喂 `ffmpeg -f hevc -i pipe:0 -vf scale=1280:720 -f rawvideo -pix_fmt rgb24 pipe:1`，帧回传 egui 纹理。
- ffmpeg 查找顺序：exe 同目录 → macOS `.app` 的 `Contents/Resources/ffmpeg` → PATH。Windows 发行包需 `米家.exe` 与 `ffmpeg.exe` 同目录。
- 限制：仅支持 cs2 vendor（tutk/agora/mtp 暂不支持）；双摄设备只取主摄通道；需与摄像头同 LAN。

### 远程看画面：tailscale 中继（camrelay）

摄像头只在内网响应，出门在外（不同网络）时官方 App 走云中转/P2P 打洞，本客户端默认直连 localip 会失败。解决办法：家里放一台常开机器（Windows/Linux/mac 均可），装 tailscale 与远端组网，在上面跑 `camrelay` 做 1:1 转发：

```
camrelay.exe [摄像头IP] [端口]        # 默认 192.168.31.155 32108
```

- 在 `0.0.0.0:端口` 同时监听 UDP 与 TCP，1:1 转发到摄像头同端口；UDP 按客户端保持固定出口 socket，cs2 握手/媒体流不断。
- 客户端（米家 app）详情页「中转」栏填家里机器的 tailscale IP（如 100.101.100.101）。**自动优先局域网直连**（4s 探活），不通才切中继；留空则仅局域网直连。
- Windows 机器需防火墙放行对应端口（UDP+TCP 32108）。
- 多摄像头/异网段：另起实例换端口，如 `camrelay.exe 192.168.0.104 32109`。

## 登录配置

凭据存 `~/.mijia_config.json`（0600）。运行日志在 `/tmp/mijia_runtime.log`（Windows 为 `%TEMP%\mijia_runtime.log`）。