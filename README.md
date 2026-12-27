# OPLUS 互联

面向 OPPO / OnePlus / realme 设备的 Linux（Wayland）与 macOS 14+ 原生桌面客户端。应用以单进程二进制运行，内嵌协议守护服务，无需额外安装独立后台。

## 功能支持

| 功能 | Linux（Wayland） | macOS 14+ |
| --- | --- | --- |
| 局域网发现、配对与断线重连 | 支持 | 支持 |
| 剪贴板双向同步（手机 / 平板） | 支持（`ext-data-control` / `wlr-data-control`） | 支持 |
| 双向文件互传（支持 PC → 设备发送文件夹、剪贴板图片与拖放） | 支持 | 支持 |
| 通知镜像（手机 / 平板） | 支持（D-Bus 桌面通知） | 支持（`.app` 环境下 `UNUserNotificationCenter`） |
| 键鼠共享（仅平板） | 支持（`xdg-desktop-portal` InputCapture + EIS） | 支持（`CGEventTap`） |
| 手机投屏（H.264/H.265、音频、键鼠反控） | 支持 | 支持 |
| 平板屏幕共享（桌面推流与触控反控） | 虚拟扩展屏、主屏镜像 | 主屏镜像（虚拟扩展屏暂未支持） |

## 构建与运行

### Linux（仅支持 Wayland）

```bash
makepkg -si                                                       # Arch Linux
nix run .#                                                        # Nix（同时提供 nixosModules.default）
cargo run --release --manifest-path oplus-connect-gui/Cargo.toml  # 从源码运行
```

- **依赖**：仅支持 Wayland 会话（不支持 X11）。构建与运行需 `ffmpeg`（`libavcodec`、`libavutil`、`libswscale`）、`libpipewire`、`opus`、`wayland`、`libxkbcommon`、`vulkan-icd-loader`（Vulkan 图形驱动）、`iproute2` 与 `xdg-desktop-portal`；VA-API 驱动为可选项，缺失时自动回退软件编解码。
- **网络**：启用防火墙时需放行局域网设备的入站回连（端口清单见 `nix/nixos-module.nix`）。
- **屏幕共享说明**：
  - 媒体传输使用内置纯 Rust `str0m` WebRTC 栈，编解码走 FFmpeg（优先 VA-API），屏幕采集与音频播放直连原生 PipeWire。
  - 虚拟扩展屏优先请求合成器按平板比例调整采集尺寸，不支持时回退原生尺寸并补黑边（KWin 6.8.0 以下可能受合成器采集帧率限制）。
  - 触控反控依赖 RemoteDesktop portal 输入授权；虚拟扩展屏坐标映射需 portal 提供输出映射标识且合成器支持带输出名称的 `xdg-output` 协议。
  - 帧率、初始码率与动态码率均可在设置中调整，下次启动屏幕共享生效。

### macOS 14+

```bash
# 从源码运行
cargo run --release --manifest-path oplus-connect-gui/Cargo.toml

# 打包为标准 .app（输出至 dist/OPLUS Connect.app）
./scripts/package-macos.sh
open "dist/OPLUS Connect.app"
```

- **媒体栈**：内置 `str0m` WebRTC 配合系统原生 `VideoToolbox`、`AudioToolbox` 与 `ScreenCaptureKit`，无需第三方媒体库。
- **系统权限**（建议通过 `.app` 运行以保持权限与通知正常生效）：
  - **本地网络**：设备发现、协议信令与媒体传输。
  - **通知**：在 `.app` 环境下转发手机与平板通知。
  - **辅助功能**（系统设置 → 隐私与安全性 → 辅助功能）：键鼠共享与平板触控反控。
  - **录屏与系统录音**（系统设置 → 隐私与安全性 → 录屏与系统录音）：平板屏幕镜像。

## 环境变量

| 环境变量 | 默认值 | 说明 |
| --- | --- | --- |
| `OPLUS_CONNECT_RUNTIME_DIR` | 系统运行时目录 | daemon 与 GUI 共用的私有 IPC 目录；须为当前用户所有且权限 `0700` 的绝对路径 |
| `OPLUS_CONNECT_LOG` | `info` | 日志级别：`trace` / `debug` / `info` / `warn` / `error` / `off`（`debug`/`trace` 仅作用于本项目的两个 crate） |
| `OPLUS_CONNECT_KMS_IDLE_RELEASE_SECS` | `10` | 键鼠共享持续无输入达该秒数后自动释放捕获回本机，`0` 为关闭 |
| `OPLUS_AUTO_ACCEPT=1` | 未启用 | 跳过 GUI 审批自动接受连接，仅建议用于无头调试 |
| `OPLUS_EXPAND_CAST_PIN_CAPTURE=0` | 请求调整 | 禁止 Linux 虚拟扩展屏请求按平板比例调整采集尺寸 |
| `OPLUS_EXPAND_CAST_BITRATE=<kbps>` | 跟随设置 | 固定屏幕共享码率并关闭自适应，范围 `500`–`50000` kbps |
| `OPLUS_VAAPI_DEVICE` | 自动探测 | 指定 Linux VA-API DRM 渲染节点（如 `/dev/dri/renderD128`） |
| `OPLUS_EXPAND_CAST_STATS` | 未启用 | 设置任意值后每 5 秒打印一次屏幕共享统计，用于排障 |
| `OPLUS_PROTOCOL_LOG_DIR` | 未启用 | 将原始协议日志写入指定目录（权限 `0600`，拒绝符号链接）；含解密后的剪贴板与通知内容 |
| `OPLUS_PC_NOTICE_CLIPBOARD=0\|1` | `0` | 覆盖 `pcAbility.Notice_ClipBoard` 能力位 |
| `OPLUS_PC_NOTICE_CROSS_DEVICE=0\|1` | `0` | 覆盖 `pcAbility.Notice_CrossDevice` 能力位（不影响独立的 `Notice_CrossDevice` 消息） |
| `OPLUS_PC_CAST_UNLOCK_MODE=auto\|every` | `every` | 覆盖 `Synergy_CastUnlock_Mode`（`auto` 仅用于回退对照） |
| `OPLUS_CLIPBOARD_READ_TIMEOUT_MS` | `500` | 慢速剪贴板读取告警阈值（仅告警不丢弃），范围 `100`–`30000` ms |
| `OPLUS_DOWNLOAD_DIR` | `~/Downloads/OPlusConnect` | 接收文件的保存目录（GUI 设置页可覆盖；无头模式用此变量） |
| `OPLUS_FILE_PORT` | `46890` | PC → 设备文件传输 TLS 监听端口（端口被占用时回退随机端口） |

## 项目结构

```text
oplus-connect-daemon/   # 发现、认证、会话、剪贴板与通知协议后端
oplus-connect-gui/      # GPUI Kit 桌面客户端及原生媒体后端（含 native/linux/）
docs/                   # 跨端协议规范与实现说明
macos/                  # macOS .app 元数据（Info.plist）
scripts/                # 打包脚本（含 macOS .app 构建）
PKGBUILD                # Arch Linux 软件包构建脚本
flake.nix               # Nix flake 与开发环境
nix/                    # NixOS 模块
oplus-connect.desktop   # Linux 桌面入口
LICENSE                 # MIT 许可证
```

## 开发与测试

CI 在 Arch Linux 容器中运行格式检查、双 crate 测试并构建 pacman 软件包，同时执行 Nix flake 格式、模块与构建检查。

```bash
cargo test --manifest-path oplus-connect-gui/Cargo.toml
cargo test --manifest-path oplus-connect-daemon/Cargo.toml
```

协议细节与线缆格式见 [docs/oplus-connect-protocol.md](docs/oplus-connect-protocol.md)。

## 键盘与文件发送

- **手机投屏**：画面聚焦时，`Tab` 发给手机。按 `F6` 切换到本地工具栏，用 `Tab` / `Shift+Tab` 移动焦点，按 `Esc` 或 `F6` 返回手机画面。
- **剪贴板与通知**：用方向键上下移动，按 `Enter` 复制当前记录，按 `Delete` 或 `Backspace` 删除。
- **多设备发送**：把文件拖到设备卡片可直接指定接收方。拖到其他区域时，若有多台设备，请在弹窗中选择。接收设备断开后不会自动改发到另一台。
- **剪贴板图片**：先核对预览，再选择接收设备，即使只连接了一台也需要确认。多页图片需翻到最后一页才能发送。读取或预览时按 `Esc` 可取消。复制其他内容不会改变已预览的图片。
- **接收目录**：设置中可查看当前实际接收文件的目录。更改目录后，以服务确认的路径为准。
- **投屏失败**：点按设备旁的警告图标，或用 `Tab` 移到图标后按 `Enter`，查看失败原因。

## 许可证

[MIT](LICENSE)
