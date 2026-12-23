# 米家 PC（mihome-pc）

用 Rust + egui/eframe 重写的米家（Mi Home）桌面客户端，macOS 与 Windows 双平台原生运行，UI 贴近米家手机 App（白卡片、圆角、蓝色 accent）。

## 功能

- 扫码 / 账号密码登录（小米云 MIoT 私有协议，直连 api.io.mi.com）
- 设备列表：房间分组、开关状态、型号
- 三档控制规则按 miot-spec 规格书逐型号实装（枚举档 / 布尔档 / 调光等）
- 详情页 5s 轮询实时数据：功率、电压、电量
- 插座电量单位按实测校准：chuangmi.plug.212a01 = 累计电量（0.01 度/格），cuco.plug.v3 = 今日电量（整数度）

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
bundle.sh        macOS .app 打包
scripts/         Windows 交叉工具链安装与构建
```

## 登录配置

凭据存 `~/.mijia_config.json`（0600）。运行日志在 `/tmp/mijia_runtime.log`（Windows 为 `%TEMP%\mijia_runtime.log`）。