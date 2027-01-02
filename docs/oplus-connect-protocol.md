# OPLUS 互联跨端协议与实现规范

本文记录 OPPO / OnePlus / realme 跨端互联协议的已确认线缆格式、安全边界与当前实现状态。

> **硬约束**：禁止任何 ADB 兜底（如 `scrcpy`、`adb push/pull`、`adb shell` 读写剪贴板）。所有互联功能均走原生私有协议。

---

## 1. 总体架构与端口

```text
SDP 发现 (UDP 10150/10151, TCP HTTP QUERY)
  -> SCP 握手与 UKEY2 密钥交换 (TCP 10150/10152/10155)
  -> 加密 SyncSecure (交换 16B KSC)
  -> Panta 数据通道 (TCP 46999 / custom_data 端口)
     -> EPI offer / answer
     -> 0x10 / 0x11 / 0x12 KSC 认证
     -> 0x0008 profile & agent 注册 / 0x0010 多通道
     -> 0x0004 OAF session 建立
     -> DBRouter 数据总线 (AES-128-GCM)
        -> 剪贴板 / 通知 / 投屏信令 / 键鼠信令 / 扩展屏信令
```

| 角色 / 端口 | 说明 |
| --- | --- |
| 手机 / 平板 | 发现查询端、数据通道客户端；SCP 支持手机拨入或 PC 对已配对设备反向拨号 `10152` |
| PC 控制端口 | TCP `10150`、`10152`、`10155`（同时应答 TCP HTTP SDP QUERY） |
| PC 数据端口 | 监听 `46888`、`46999`、`47888`、`47999`、`48888`、`48999`，典型由 SCP `custom_data` 通告 |
| 发现端口 | UDP `10150`（组播 `239.255.255.250` 接收 QUERY）、UDP `10151`（PC 发送 ANNOUNCE 的固定源端口） |
| 手机反向探测端口 | TCP `10153`（PC 收到 business interaction 后探测 WLAN 可达性） |
| 扩展屏 ODMF | TCP `7239`（PC 监听，平板连接） |
| 文件共享（OPPO Share） | TCP `46890`（`OPLUS_FILE_PORT` 可配置，冲突回退随机端口；PC 监听自签名 TLS） |
| 手机投屏 / KMS | PC 动态绑定局域网端口，通过 Panta topic 通告给对端 |

**连接生命周期**：`SyncSecure` 与 business interaction 完成后，手机会主动关闭 SCP 控制连接，业务继续运行在 Panta 数据通道上。设备在线状态严格以数据通道为准；仅在最后一条数据通道关闭时移除设备并广播断线事件。

---

## 2. SDP 发现

- **UDP 发现（被动与主动）**：
  - 手机向 `239.255.255.250:10150` 发送 `QUERY`（`NS: scp.device`），PC **必须**以 UDP `10151` 为源端口向查询源回复 `ANNOUNCE`。
  - PC 亦可按各私有网卡分别设 `IP_MULTICAST_IF` 向 `239.255.255.250:10150` 及子网定向广播发送携带完整身份头（`DSP`/`CSP`/`DMS`/`PDID`/`AD`/`DT`/`DN`/`VIRTUAL_IP`）的 `QUERY * HTTP/1.1`（缺少身份头的精简 `QUERY` 会被手机忽略）。对端向查询源端口单播回复 `ANNOUNCE`，解析时须取 UDP 包源 IP（手机的 `VIRTUAL_IP` 可能为虚拟网卡地址）。
- **TCP HTTP QUERY**：部分设备会直接连接 PC 的 `CSP` 端口发送 `QUERY * HTTP/1.1`（`MAN: "sdp/1"`、`NS: scp.device`），PC 须在同一 TCP 连接上回复 `ANNOUNCE * HTTP/1.1`，否则手机超时断开。
- **ANNOUNCE 关键字段**：`MAN: "sdp/1"`、`NS: scp.device`、`DSP: 10151`、`CSP: <SCP 端口>`、`DMS: 0`、`PDID: <12 位十六进制>`、`AD: <短账号摘要>`、`DT: 6`（PC）/ `8`（手机）/ `10`（平板）、`DN: <主机名>`、`VIRTUAL_IP: <地址>`。
- **PDID 与连接**：手机按 `PDID` 缓存已配对设备；生产环境须使用本机持久 `PDID` 与 `KSC`。支持手机发现后拨入，或 PC 在主动发现拿到对端 `PDID`、局域网 IP 与 `CSP`（典型 `10152`）后主动拨打对端 SCP 端口发起连接或重连（需对端用户确认，拒绝时返回错误码 `2516`），数据通道仍由对端回连 PC。

---

## 3. SCP 传输层与配对认证

### 3.1 帧格式

SCP over TCP 固定 12 字节头 + `payload`（按完整字节流重组）：

```text
raw0(1) | raw1(1) | payload_len(u16 BE) | flags(u16 BE) | reserved(u16 BE) | tail(4) | payload
 0x40     0x30+                                                              7b 08 <varint 2349>
```

`raw1` 低 4 位为标志掩码：`0x01` = business、`0x04` = response、`0x08` = encrypted（因此常见值为 `0x30`/`0x34`/`0x38`/`0x39`/`0x3c`/`0x3d`）。`payload_len` 不含 12 字节头。

### 3.2 `ScpWrapData` 与握手流程

`payload` 为 `ScpWrapData { int32 msg_type = 1; bytes data = 2; }`：

| `msg_type` | 含义 | 说明 |
| ---: | --- | --- |
| `0` | `Hello` | `sequence_no`、`service_name` (`active_connection`)、`namespace` (`com.heytap.accessory`)、`channel` |
| `1` | `Sync` | `device_name`、`key_type`（回复保持对端值，为 `0` 时省略编码）、`custom_data`、`device_type`、`model_id`、`link_type`（`1` = `WLAN`，`2` = `CLOUD`） |
| `2` | `SyncSecure` | 加密交换 `device_id`、`ksc` (16 B)、`ksc_alias` (6 B) |
| `3` / `4` | `Ukey2Init` / `Ukey2Finished` | 外层 UKEY2 封装（与内层 UKEY2 枚举 `ClientInit=2`/`ServerInit=3`/`ClientFinished=4` 独立） |
| `7` / `65535` | `Disconnect` / Error | 断开原因或协议错误 |

- **UKEY2 与 SCP 通道密钥**：PC 主动发起时 `next_protocol` 须为 `AES_256_CBC-HMAC_SHA256`。通道密钥派生：
  ```text
  prk = HKDF-SHA256(ikm = SHA-256(ecdh_shared), salt = "UKEY2 v1 next", info = raw(ClientInit) || raw(ServerInit))
  key = HKDF-SHA256(ikm = prk, salt = SHA-256("D2D"), info = "client", len = 32)
  ```
  SCP 密文采用 AES-256-GCM（无 AAD，末尾 16 B tag），nonce 取 `ClientFinished` 字段 2 前 12 字节。
- **KSC 提交约束**：仅在 UKEY2 完成且加密 `SyncSecure` 解密校验通过后写入 16 B 业务 KSC；明文或未完成握手的 `SyncSecure` 一律拒绝。
- **Business interaction**：`SyncSecure` 之后，对端通过同一 SCP 加密业务通道发送 `interact hello` / `reconnect interact hello`，PC 回复加密 `accept` 后对端再建立或激活 Panta 数据通道。

---

## 4. Panta 数据通道（EPI、认证与 OAF Session）

所有数据通道帧均使用 `u16 BE body_len + body` framing（长度不含自身 2 字节）。

### 4.1 EPI Offer / Answer

PC 先发 offer（`body[0] = 0x01`，109 B），对端回 answer（`body[0] = 0x02`，通常 104 B）：

```text
msgType(1) + version/const(2) + endpointId(36) + flags(1, 0x20) + tlvCount(1, 0x0d) + TLVs
```

- `endpointId`（`OAFP_M...`）在服务进程内生成一次并复用（`OnceLock`）。
- 关键 TLV：`apdu`(1=`0x00100000`)、`ssdu`(2=`0xfffb`)、`max_session`(3=`0x03fe`)、`sl_timeout`(4=`0x2710`)、`tl_window`(5=`0x000a`)、`product`(6)、`manufacturer`(7)、`friendlyName`(8)、`device_category`(10：`0x06`=PC、`0x0a`=平板)、`compression`(11=`0x02`)、`profile_count`(12)、`multichannel`(13=`0x01`)、`opaque`(14)。
- Answer 末尾可能存在 2 字节附加数据，按 `tlvCount` 解析后忽略即可。
- **分流注意**：加密业务帧的 2 字节 transport 头首字节可能恰好为 `0x02`（例如 session `140` 编码为 `02 30`）；收到已确认 session 的业务帧时须按完整 transport 头和加密标志优先分流，不能仅凭首字节判定为 EPI。

### 4.2 `0x10` / `0x11` / `0x12` KSC 认证

认证帧长度必须精确匹配，不适用 EPI 的宽松长度检查：

| 帧 | 方向 | 长度 | 字段 |
| --- | --- | ---: | --- |
| `0x10` request | 对端 → PC | 38 B | `msgType(1), platform(1), client_rc2(8), client_fc u64 BE(8), client_mac(8), device_id(6), alias(6)` |
| `0x11` response | PC → 对端 | 27 B | `msgType(1), platform(1), reserved(1), server_rc2 ASCII digits(8), server_time u64 BE(8), server_mac(8)` |
| `0x12` confirm | 对端 → PC | 11 B | `msgType(1), platform(1), reserved(1), confirm_mac(8)` |

MAC 为 `HMAC-SHA512(KSC, ...)` 前 8 字节，其中 u64 字段在输入 HMAC 前须转为**小端**：

```text
request_mac  = HMAC-SHA512(KSC, client_rc2 || LE64(client_fc))[:8]
response_mac = HMAC-SHA512(KSC, client_rc2 || server_rc2 || LE64(server_time))[:8]
confirm_mac  = HMAC-SHA512(KSC, server_rc2 || LE64(client_fc))[:8]
```

`device_id` 在 SCP `SyncSecure` 中为大写 hex，而在 `0x10` 帧中解析为小写 hex，会话表须统一大小写比较。

### 4.3 Profile、Agent 与 OAF Session

- **`0x0008 sub=0x01`**：通告 profile 列表（`system:streamtransfer`、`system:filetransfer`、`app:unite.oplus.onet`、`app:oshare.win.agent`）。
- **`0x0008 sub=0x02`**：注册 agent handle（2 B）。本端 handle 须与后续 `0x0004` 中的 `initiatorId` 自洽；对端 unite 与 oshare handle 必须从对端 `0x0008 sub=02` 动态解析。
- **`0x0010`**：多通道端口协商（`type(1) + status(1) + "port;"`），不分配 transport session。
- **`0x0004`（OAF Session）**：
  - `sub=0x01` 请求：`00 04 01 | acceptorId(u16 BE) | initiatorId(u16 BE) | profile("...;") | infoCount(u16 BE) | [sessionId(u16 BE), channelId(u16 BE, 104), qos(3B)]`
  - `sub=0x02` 确认：`00 04 02 | acceptorId(u16 BE) | initiatorId(u16 BE) | profile("...;") | status(u8, 0=接受) | count(u16 BE) | sessionId[]`
  - `sub=0x05`（bind）与 `sub=0x06`（认证数据）不携带 session 列表。

### 4.4 动态 / 静态参数边界

| 参数 | 生命周期与规则 |
| --- | --- |
| `PDID` / 设备 6B ID | 持久身份（禁止硬编码测试值） |
| EPI `endpointId` | 本端进程内生成一次并复用 |
| OAF `sessionId` | **每连接随机分配 `32..1023`**（`0..31` 保留，低于 `32` 会被手机以 `status=3` 拒绝），禁止硬编码历史值；被拒时最多重试 3 次；确认后为双向通道，接收端须同时接受本端已确认与对端通告的所有 session |
| Agent handle | 本端可固定且自洽，对端必须从 `0x0008 sub=02` 学习 |
| `rc2`/`fc`/`server_time`/DBR `sequence` | 每次认证或每帧独立生成 |

---

## 5. 数据总线（DBRouter）与业务加密

### 5.1 Transport 头与 DBR 帧布局

```text
wire[0] = ((sid >> 6) & 0x0f) | (hasControlHeader << 4) | (version << 5)
wire[1] = ((sid & 0x3f) << 2) | control
```

明文 DBR 帧结构（2 B transport + 59 B DBR 头 = 前 61 字节，后接明文 JSON）：

| 偏移 | 长度 | 字段 |
| ---: | ---: | --- |
| 0 | 2 | OAF transport 头（10-bit `sessionId`） |
| 2 | 1 | DBR flags（明文数据总线为 `0x00`） |
| 3 | 6 | 发送设备 ID |
| 9 | 8 | **DBR delivery sequence（u64 BE）**：接收端用于重放去重，每帧必须严格单调递增，复用会导致后续帧被静默丢弃 |
| 17 | 6 | 发送设备 ID |
| 23 | 6 | 对端设备 ID |
| 29 | 32 | route block（`route[0]` 常规为 `0x52` / `0x2a`） |
| 61 | n | 明文 JSON |

### 5.2 加密业务帧与 DBS Envelope

加密业务帧布局为 `transport(2 B) + flags(1 B, 含 0x04 加密位) + enc_seq(8 B, frame[3..11]) + AES-128-GCM 密文与 16 B tag (frame[11..])`，解密后得到内层 DBR 负载与 JSON：

```text
digest = HMAC-SHA512(KSC, client_rc2 || server_rc2 || frame[3..11])
key = digest[0..16]   (AES-128-GCM)
iv  = digest[16..28]  (12 B)
aad = digest[28..48]  (20 B)
```

DBS 外层 JSON envelope 包含 `dbs_msg_topic`（`dbs_topic_name`、`dbs_topic_tag`）、`dbs_msg_type`（`msg_normal_topic_data`）、`dbs_msg_encrypt` 与 `dbs_msg_payload`（内层 JSON 字符串）。定位 JSON 边界时应校验完整外层对象，避免被二进制前缀中的 `{` 字节误导。

---

## 6. 业务协议与实现状态

### 6.1 剪贴板（`Oplus_MacConnect`）

- 握手包含能力协商与 `clipboard_state_first_time`（版本 `1200` / `1000`），PC 发送 `clipboard_data`（版本字符串 `"1000"`），接收端解析 `data.text.content`。
- `pcAbility` 的 `Notice_ClipBoard`（默认 `0`）、`Notice_CrossDevice`（默认 `0`）与 `Synergy_CastUnlock_Mode`（默认 `every`）可通过环境变量覆盖用于对照调试；关闭剪贴板开关时拦截轮询、即时回应与注入发送。
- **平台后端**：Linux 通过 `wl-clipboard-rs` 直连 Wayland `ext-data-control` / `wlr-data-control`（仅 Wayland，无 X11 回退；非阻塞 `poll` 读取限 2 s / 4 MiB 上限，单线程写入服务）；macOS 与 Windows 使用 `arboard`。

### 6.2 通知镜像

- Topic：`Oplus_HeySynergy_PcConnect_SyncNotification_Publisher`（订阅）与 `Subscriber`（PC 按 `Delete` → `Add` → `Error` 顺序发送三条启动消息激活手机推送）。
- 解析 `HeySynergy_Notification_Add`（`contractedChild.contractedTitle`/`contractedContent`、`headerView.smallIconByteStr` base64 PNG）与 `HeySynergy_Notification_Delete`。
- 通知工作线程在 3 秒窗口内按 `notification.key` 合并最新快照并尾部补发，Delete 同步取消待更新快照。
- **平台后端**：Linux 使用 `notify-rust`（D-Bus），macOS 使用 `UNUserNotificationCenter`（需 `.app` 环境），Windows 预留 `winrt-toast-reborn`。通知点击/回复回传暂未实现。

### 6.3 手机投屏（`Oplus_Cast` + ODMF + WebRTC）

#### 信令与认证
- Panta 追加 `Oplus_Cast` 后依次发送 `rsp_odmf_key`（动态监听地址/端口/临时 P-256 公钥）、`pc_devicetype_supportodmf`（`audioPath`: `0`=PC 播放、`1`=保留手机播放）、`send_image_quality`、`send_is_front_scene`。
- **ODMF TCP 认证**：`u16 BE length + body`。PC 先发 `OdmfAuthRequest`，手机回 `OdmfAuthResponse.auth_info`；校验采用 P-256 ECDH **原始 32 字节共享秘密**直接作 AES-256-GCM 密钥（无 SHA-256/HKDF），校验 GCM tag 及预通告身份 ID 后在 `AuthSuccess` 中加密下发 32 B 传输密钥。
- **后续加密帧**：`0x01 + 13B AAD(ASCII 毫秒时间戳) + 12B IV + AES-256-GCM 密文 + 16B tag`。`PairRequest` 加密，`PairSuccess` 明文并回显 `remote_transportbus_id`；心跳按来包加密状态回复加密或明文 `pong`；认证后拒绝明文 SDP/ICE。
- **双 Peer 角色分离**：手机分别建立视频总线与音频总线两条连接。服务端按 `local_transportbus_id`（优先取加密 `PairRequest` 内值）区分角色：13 位且以 `0000` 开头为 `Audio`，其余为 `Video`，经 `SessionStatus.peer_roles` 传给 GUI。音频 peer 独立运行并在退出时隔离回收，不中断视频与反控会话；关闭音频开关时音频总线仅排空控制帧。
- **时间同步**：`TimeSyncServer` UDP 回包字段须为 `{"client_request_time":…,"server_response_time":…}`。

#### 私有 UDS 接口（POST JSON）

| 路径 | 请求字段 | 行为 |
| --- | --- | --- |
| `/cast/start` | `device_id`、`audio_enabled`（默认 `true`） | 绑定动态端口、通告 `audioPath` 并完成 Panta 启动 |
| `/cast/status` | `device_id` | 返回 `local_addr`、`status.{state,connection_ids,peer_roles,last_error}` 与 `lock` 状态 |
| `/cast/stop` | `device_id` | 关闭监听与连接，发 `screen_cast_disconnect` 并撤销 topic |
| `/cast/send` | `device_id`、`connection_id`、`payload` | 封装为 `cmd=send` 并加密写入 |
| `/cast/receive` | `device_id`、`connection_id`、`max`（1..32） | 非阻塞批量拉取 `signaling` / `control` 消息 |
| `/cast/configure` | `device_id`、`connection_id`、`width`、`fps` | 发送 `SET_PARAMETER`（`height=0` 保持比例，允许旋转） |

#### 媒体栈与反控
- **WebRTC 与 SDP 约束**：Linux 与 macOS 共用纯 Rust `str0m`（单线程驱动、单次变更排空不变量）。视频 peer 仅协商视频（H.264 PT 100 `profile-level-id=42e01f` 或 H.265 PT 35 `tx-mode=SRST`）与 `OdmfDataChannel`；音频 peer 仅协商 Opus PT 111（`minptime=10;sr=48000;stereo=1;useinbandfec=0`）。外发 offer 端口归一化为 `9`，保持引擎原始 `a=mid`，offer 必须排在 ICE candidate 之前，candidate 内层 JSON 须携带 `id`（实际 mid）与 `label`（索引）。
- **媒体启动协商**：收到视频 peer 的文本 `{"COMMAND":"interaction"}` 后，PC 在自己创建的 `OdmfDataChannel` 上回复文本 `SET_PARAMETER`（1080×2376 @ 60 fps，`foldRotatesWithContent:false`、`rotatesWithContent:true`）。这一步独立于 TCP `/cast/configure`。
- **解码与播放**：
  - **Linux**：FFmpeg `libavcodec`（优先 VA-API 硬解，失败回退单切片软件解码）+ `libswscale` 缩放至 BGRA（长边上限 1560）+ `libopus` 解码经原生 PipeWire `pw_stream` 播放（上限 150 ms 环形缓冲）。
  - **macOS 14+**：`VideoToolbox` 硬件解码与缩放 + `AudioToolbox` 原生 Opus 播放。
  - 丢包或不连续帧触发节流 RTCP PLI（最小间隔 500 ms）。
- **UIBC 反控（DataChannel）**：以 `81 03 01 07` 开头（类别：`0`=按键、`2`=触摸、`3`=滚轮），末尾含大端 `displayId u32`，发送时追加 8 B 毫秒时间戳（线上总长：触摸 42 B、按键 28 B、滚轮 39 B）。锁屏状态 `SyncLockStatus`（`Lock_Status:"1"`）路由至显示 `996` 并支持 `keyCode=338` 唤醒。中文 IME 提交与右键暂未实现。

### 6.4 键鼠共享（`Oplus_KeyMouseLink` + KMS TCP）

- 仅对平板（EPI category `10`）开放；桌面端通过 Wayland InputCapture + EIS（Linux）或 `CGEventTap`（macOS）捕获输入。
- **帧格式**：24 字节大端头（magic `ab 12`、version `01`、event type 1B、加密标志 2B、wire body 长度 4B、48-bit sequence 6B、毫秒时间戳 8B）+ 密文（`key = SHA-256(pwd)[:16]`，AES-128-GCM，无 AAD，12B nonce + 密文 + 16B tag；帧头未经 GCM 认证）。心跳 type 4/5 为明文 `sequence=0`。
- **私有 UDS 接口**：`/kms/start`（`device_id`、`width`、`height`、`direction` 1=Left/2=Right）、`/kms/status`、`/kms/receive`（消费跨回快照）、`/kms/input`（`move`/`key`/`button`/`scroll`/`enter`，`platform=2`，Windows VK）、`/kms/release`、`/kms/stop`。
- **边缘穿越**：仅启用左右边缘（平板驱动在上下边缘缺少迟滞易反弹震荡）；持续无输入达 `OPLUS_CONNECT_KMS_IDLE_RELEASE_SECS` 秒自动释放回本机。

### 6.5 平板屏幕共享（`Oplus_ExpandCast` + ODMF 7239 + WebRTC）

- **Panta 协商**：PC 先绑定 TCP `7239`，发送 `pc_general_track`（`extMode`: `1`=扩展 / `2`=镜像）与 `pc_device_info`（`mode: 1`、`connection_type: 16`）；收到平板 `android_device_info`（物理分辨率）后回发 `pc_auth_ready`（P-256 ECDH 公钥）。
- **推流与反控**：
  - 统一使用 `str0m` WebRTC（H.264 PT 100 + SCTP DataChannel），外发 offer 将 `a=mid` 映射为平板 ODMF 预期的 `0`/`1`，收到 answer 后映射回内部 mid。
  - **Linux**：`libpipewire` 直连 ScreenCast Portal（三缓冲槽位交换，编码读取期间不持锁；优先请求按平板比例调整虚拟屏尺寸，失败回退合成器尺寸并补黑边）→ FFmpeg（优先 `h264_vaapi`，失败回退 `libx264` / `libopenh264`）实时编码，基于 `MediaEgressStats` 丢包率自适应码率（VA-API 通过复用 `hw_frames_ctx` 重建上下文并强发 IDR 生效）。
  - **macOS 14+**：`ScreenCaptureKit` 采集主屏 + `VideoToolbox` 硬件编码（当前仅镜像模式）。
  - 平板单指触控经 DataChannel 反传 30 B ODMF 载荷（带 8 B SCTP 外层前缀时总长 38 B，type `0x10`）；Linux 通过 RemoteDesktop portal 注入并按 `mapping_id` 跟踪 Wayland 输出逻辑尺寸，macOS 通过 `CGEvent`（辅助功能权限）注入。

### 6.6 文件共享（`app:oshare.win.agent`）

- **Panta 通道建立**：从对端 `0x0008 sub=02` 选择 `app:oshare.win.agent` 的 provider handle（`role & 3 == 0`），响应 `sub=05` 认证，打开双通道 `[104, 110]`（QoS `(5,1)/(4,1)`，列式 `0x0004 sub=01` 编码）。业务帧采用 TL-mode-2 可靠传输（回发 `BLOCK_ACK`，64 位滑窗防重放，AES-128-GCM 加密，手机上行负载支持 gzip 压缩）。
- **手机 → PC（`file_share/receive.rs`）**：监听 `init.connected` 下发的客户端证书/私钥与 `websocket.request { method: "serverstart", ip, port }`，通过 mTLS（`rustls` + 首次证书 SHA-256 pinning）连接对端 WebSocket 控制通道（`<kind>:<id>:<taskName>?<json>`）并经 HTTPS 下载至 GUI 设置的目录（`POST /file/download_dir`），未设置时用 `OPLUS_DOWNLOAD_DIR`（默认 `~/Downloads/OPlusConnect`），文件名经路径穿越与双向控制符清理并自动去重。
- **PC → 手机（`file_share/send.rs`）**：在 TCP `46890`（`OPLUS_FILE_PORT` 可配，冲突自动回退）监听自签名 P-256 TLS WebSocket + HTTPS 服务，仅允许已认证对端 IP 访问；普通文件以 stored ZIP 下发，文件夹以 `folder-stream` 下发，等待对端连接超时 60 s 自动失败。
- **私有 UDS 接口**：`POST /file/send` 必须指定 `device_id`，并且只能提交 `paths`（普通文件或目录）或 `staged_images`（剪贴板图片）其中一项。守护服务在入队前接管暂存图片，不接受 `cleanup_after_send: true`。若发送结果未确认，先查传输记录，避免重复发送。
- **接收目录**：`POST /file/download_dir` 接受 `download_dir` 绝对路径或 `null`（恢复默认）。如果服务已应用后接入的更新，迟到的旧请求返回 `409`，不会覆盖新目录。`GET /file/transfers` 返回 `ready`、`ready_device_ids`、当前生效的 `download_dir` 和 `transfers`。
- **传输记录**：`transfers` 先列出全部进行中的任务，再按结束顺序从新到旧列出最近 50 条终态记录。入站 `id` 每次接收时独立分配，`remote_task_id` 保留对端的 `taskId`；不同设备或重试可以复用同一远端编号。`POST /file/cancel` 的 `task_id` 使用出站记录的 `id`。同一任务的快照与 `file_transfer_update` 事件共用递增的 `revision`，不能用不同任务的版本号判断先后。

---

## 7. 明确未知项

- OAF session 分配器的官方 PRNG 细节、`status=1` 完整错误枚举与保留 session `0..31` 全部语义。
- DBR 8 字节 `sequence` 的官方初始 seed 语义（实测从接近 UNIX 秒起步并严格单调递增即可互通）。
- EPI answer 末尾 2 字节附加字段的校验算法，以及官方服务进程重启后 `endpointId` / agent handle 的稳定性。
- 手机投屏中文 IME 文本提交协议、原生右键事件及通知点击/回复回传协议。
