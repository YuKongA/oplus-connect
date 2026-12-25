# OPLUS 互联

面向 OPPO / OnePlus / realme 设备的 Linux 与 macOS 14+ 原生桌面客户端。应用以单进程二进制运行，内嵌设备协议守护服务，无需额外安装或管理独立后台。

## 功能概览

| 功能 | Linux | macOS 14+ |
| --- | --- | --- |
| 局域网发现、配对与断线重连 | 支持 | 支持 |
| 剪贴板双向同步（手机 / 平板） | 支持 | 支持 |
| 通知镜像（手机 / 平板） | 支持（D-Bus 桌面通知） | 支持（`.app` 环境下 `UNUserNotificationCenter`） |
| 键鼠共享（仅平板） | 支持（`xdg-desktop-portal` InputCapture + EIS） | 支持（`CGEventTap`） |
| 手机投屏（画面、音频与键鼠反控） | 支持 | 支持 |
| 平板屏幕共享（桌面推流与触控反控） | 虚拟扩展屏、主屏镜像 | 主屏镜像（虚拟扩展屏暂未支持） |

## 媒体与屏幕共享说明

Linux 与 macOS 共用内置的纯 Rust `str0m` WebRTC 传输栈，并分别对接各平台的原生媒体能力：

- **Linux**：手机投屏解码与平板屏幕共享编码均由 FFmpeg 承担，优先使用 VA-API 硬件加速，在硬件不可用时自动回退软件编解码；屏幕采集与投屏音频播放直接接入原生 PipeWire（`libpipewire`）与 `libopus`。
  - 虚拟扩展屏会优先请求合成器按平板比例调整采集分辨率；不支持该能力的合成器会自动回退至原生分辨率并添加黑边（KWin 6.8.0 以下版本可能受限于合成器采集帧率）。
  - 平板触控反控依赖 `xdg-desktop-portal` 的 RemoteDesktop 输入授权；虚拟扩展屏的坐标映射需要 portal 提供输出映射标识，且合成器支持带输出名称的 `xdg-output` 协议。
- **macOS 14+**：直接调用系统原生 `VideoToolbox`（硬件编解码）、`AudioToolbox`（Opus 音频播放）与 `ScreenCaptureKit`（屏幕采集），无需安装第三方媒体运行时库。当前仅支持主屏镜像与触控反控，暂不支持虚拟扩展屏。
- **公共行为**：桌面静止期间会低频重传最近帧以维持链路活跃；帧率、初始码率及自适应码率开关均可在设置中配置，数值输入时即时校验，并在下次启动屏幕共享时生效。

## 构建与运行

### Linux

```bash
makepkg -si                                                       # Arch Linux
nix run .#                                                        # Nix（同时提供 nixosModules.default）
cargo run --release --manifest-path oplus-connect-gui/Cargo.toml  # 从源码构建运行
```

运行与构建需具备 `ffmpeg`（`libavcodec` / `libavutil` / `libswscale`）、`libpipewire`、`opus` 与 `xdg-desktop-portal`；VA-API 驱动为可选项，缺失时自动回退软件编解码。若系统启用了防火墙，需放行局域网设备的入站回连。

### macOS 14+

```bash
# 从源码直接运行
cargo run --release --manifest-path oplus-connect-gui/Cargo.toml

# 打包为标准 macOS 应用（输出至 dist/OPLUS Connect.app）
./scripts/package-macos.sh
open "dist/OPLUS Connect.app"
```

建议通过打包后的 `.app` 运行，以确保系统权限持久化及通知转发正常生效。运行期间涉及以下系统权限：

- **本地网络**：用于局域网设备发现、协议信令与音视频传输。
- **通知**：在 `.app` 环境下通过 `UNUserNotificationCenter` 转发手机与平板通知。
- **辅助功能**（系统设置 → 隐私与安全性 → 辅助功能）：键鼠共享（`CGEventTap`）与平板触控反控所需。
- **录屏与系统录音**（系统设置 → 隐私与安全性 → 录屏与系统录音）：平板屏幕镜像（`ScreenCaptureKit`）所需。

## 环境变量

| 环境变量 | 默认值 | 说明 |
| --- | --- | --- |
| `OPLUS_CONNECT_RUNTIME_DIR` | 系统运行时目录 | 指定 daemon 与 GUI 共用的私有 IPC 目录；须为当前用户所有且权限为 `0700` 的绝对路径 |
| `OPLUS_CONNECT_LOG` | `info` | 日志输出级别，可选 `trace` / `debug` / `info` / `warn` / `error` / `off` |
| `OPLUS_CONNECT_KMS_IDLE_RELEASE_SECS` | `10` | 键鼠共享持续无输入达到该秒数后自动释放捕获回本机；设为 `0` 关闭 |
| `OPLUS_AUTO_ACCEPT=1` | 未启用 | 跳过 GUI 弹窗自动接受连接，仅建议用于无头调试环境 |
| `OPLUS_EXPAND_CAST_PIN_CAPTURE=0` | 请求调整 | 禁止 Linux 虚拟扩展屏请求按平板比例调整采集尺寸；默认请求，失败时自动回退 |
| `OPLUS_EXPAND_CAST_BITRATE=<kbps>` | 跟随界面设置 | 强制固定屏幕共享码率并关闭自适应码率，有效范围 `500`–`50000` kbps |
| `OPLUS_VAAPI_DEVICE` | 自动探测 | 指定 Linux VA-API DRM 渲染节点路径（如 `/dev/dri/renderD128`） |
| `OPLUS_EXPAND_CAST_STATS` | 未启用 | 设置任意值后，每 5 秒输出一次屏幕共享编解码与丢包统计，用于链路排障 |
| `OPLUS_PROTOCOL_LOG_DIR` | 未启用 | 将原始协议抓包写入指定目录（权限 `0600`，拒绝符号链接）；内容包含解密后的剪贴板与通知正文 |
| `OPLUS_PC_NOTICE_CLIPBOARD=0\|1` | `0` | 控制 `pcAbility.Notice_ClipBoard` 能力位，默认值与官方 Windows 客户端一致 |
| `OPLUS_PC_NOTICE_CROSS_DEVICE=0\|1` | `0` | 控制 `pcAbility.Notice_CrossDevice` 能力位；不影响独立的 `Notice_CrossDevice` 消息 |
| `OPLUS_PC_CAST_UNLOCK_MODE=auto\|every` | `every` | 控制 `Synergy_CastUnlock_Mode`；`auto` 为早期 Linux 取值，仅用于回退对照 |
| `OPLUS_CLIPBOARD_READ_TIMEOUT_MS` | `500` | 慢速剪贴板读取的告警阈值（仅记录告警，不丢弃结果），有效范围 `100`–`30000` ms |

## 项目结构

```text
oplus-connect-daemon/   # 设备发现、安全认证、连接状态、剪贴板与通知协议后端
oplus-connect-gui/      # GPUI Kit 桌面客户端及原生媒体编解码/采集后端
docs/                   # 跨端协议逆向记录与实现状态文档
macos/                  # macOS .app 应用元数据（Info.plist）
scripts/                # 打包脚本（含 macOS .app 构建）
PKGBUILD                # Arch Linux 软件包构建脚本
flake.nix               # Nix flake 打包与开发环境定义
nix/                    # NixOS 模块
oplus-connect.desktop   # Linux 桌面入口文件
LICENSE                 # MIT 许可证
```

## 开发与测试

GitHub Actions 在 Arch Linux 容器中执行代码格式检查、后端与 GUI 单元测试并构建 pacman 软件包，同时执行 Nix flake 格式、模块与构建检查。

```bash
# 运行 GUI 与媒体层测试
cargo test --manifest-path oplus-connect-gui/Cargo.toml

# 运行协议后端测试
cargo test --manifest-path oplus-connect-daemon/Cargo.toml
```

跨端协议细节、抓包依据与实现约束见 [docs/oplus-connect-protocol.md](docs/oplus-connect-protocol.md)。

## 许可证

本项目基于 [MIT 许可证](LICENSE) 发布。
