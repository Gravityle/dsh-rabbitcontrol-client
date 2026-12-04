# RabbitControl 远程桌面（dsh-rabbitcontrol-client）

在 DeepSeek Harness 里打开 RabbitControl 被控端的画面，并把键盘与鼠标回传给对端。解码在浏览器侧用 WebCodecs，不需要额外播放器。

## 安装

在 DeepSeek Harness 中把下面这句话发给助手，即可安装固定版本：

```text
请用 plugin_manager 的 install_bundle 安装 https://github.com/Gravityle/dsh-rabbitcontrol-client/releases/download/v0.15.0/dsh-rabbitcontrol-client-0.15.0.tgz
```

安装后打开左侧「远程桌面」，填写自己的 rc-server 地址并登录。包内附带 Apple Silicon Mac 和 Windows x64 边车，这两种平台可将 `bridgePath` 留空。

### 边车版本与构建

本版随包边车使用 RabbitControl Core `v0.2.45`、macOS 平台库 `main@7f9febc` 和 Apple Media（由上游锁文件固定），其中 Core 与 Apple Media 使用发布标签，macOS 固定到 `main` 的具体提交（上游尚未为该提交打 tag），三者都由 `Cargo.lock` 锁定。打洞时通过 Core 公开的 `acquire_local_udp_port_for_p2p` 协调持久 UDP 探测端口，因此本版不再需要 vendored 补丁副本。个人仓库随版本提供 `rc-bridge/` Rust 源码、锁文件和 AGPL-3.0 许可证。进入该目录后，在 Apple Silicon Mac 上运行 `cargo build --locked --release --features real-capture`，在 Windows x64 上运行 `cargo build --locked --release`。发布构建使用 `--remap-path-prefix` 映射本机路径，macOS 产物另做 ad-hoc 签名。

## 入口

| 入口 | 位置 |
|---|---|
| 左侧面板列表的「远程桌面」图标 | 与「插件」「任务」并列；点开在中央区域显示面板 |
| 快捷键 `⌥⌘J`（Windows/Linux 为 `Ctrl+Alt+J`） | 切到同一面板；面板未注册成功时退回右侧标签页 |

## 使用

1. **第一次打开面板会看到「连接 rc-server」设置卡片**：填 rc-server 的 REST 地址（例如 `https://你的服务器:21118`）→ **保存地址** → 用 rc-server 账号**登录**。
   - 地址会写进插件配置（写不进时面板会说明），登录态存进凭据记录，**与「服务器状态」面板共用**；
   - 换服务器会自动清掉旧登录态，需要重新登录；账号首登被要求改密时，面板会提示先去改密。
2. 登录后点「我的设备」中的在线设备。插件按设备码发起信令连接，自动模式会尝试局域网或公网 P2P，打洞失败后回退到中继。使用独立监听的直连服务时，可在「高级与手动」中填写地址。
3. 在线设备排在前面。对端关闭「允许远程控制」时，该行显示原因并禁用连接；旧服务端省略权限时沿用 Core 的平台默认值。
4. 首次连接使用被控端可提供的最高分辨率。面板顶部显示实测 FPS，旁边的切换框显示当前解码宽高。选其他尺寸会短暂重连同一设备。点击画面右下角的全屏图标进入全屏，再点一次或按 Esc 退出。
5. 需要开机时勾选「我的设备」标题右侧的「显示离线设备」。对于同账号下已启用 Wake-on-LAN、且服务端报告支持唤醒的离线设备，可手动发送唤醒请求。设备所在局域网需要可用的在线代理。请求结果以服务端回执为准，设备重新显示在线后即可连接。
6. 点齿轮打开「高级与手动」抽屉，可查看帧率、设置手动地址和键鼠输入，或回放本地 H.264 片段。

## 配置

| 字段 | 默认 | 说明 |
|---|---|---|
| `bridgePath` | 空 | 空 = 用插件自带的边车（按平台选）；也可指定自有路径 |
| `clipPath` | 空 | 只有回放模式用 |
| `serverUrl` | 空 | rc-server 的 REST 地址；**留空（推荐）**时由面板的首次设置卡片填写并写回配置 |
| `insecureTls` | `true` | 接受自签证书 |
| `signalDeviceKey` | `dsh-rabbitcontrol-viewer`（随包配置） | 信令设备 key；停用后请联系管理员 |
| `signalTransport` | `auto` | `auto` / `p2p` / `relay` |

## 让本机变成「可被控」（不用额外脚本）

面板「高级与手动」里有一个 **「作为被控端」** 开关：勾上之后，插件自己拉起边车把本机登记到 rc-server，使用同一账号登录的其他设备即可在设备列表中选择本机。

- macOS 上默认提供**真实屏幕**（ScreenCaptureKit + VideoToolbox，插件自带的边车已带 `real-capture` 特性）；需要给 DSH 应用授予「屏幕录制」权限。
- 随包的 Windows x64 边车用于控制其他设备。要让 Windows 共享真实屏幕，上游已有独立 GUI 的源码，使用 DXGI 和 Media Foundation；本插件的 Windows 边车没有集成该采集后端。Windows 上游主分支已实现 SendInput 键鼠注入和重连进度显示，目前通过源码构建使用。[Windows 上游源码](https://github.com/TokenBoom/rabbitcontrol-win/tree/02046f9a0)
- 设备码与后端标签（如 `sck+videotoolbox`）会显示在开关下面；`hostDeviceKey` 与客户端的 `signalDeviceKey` 分开，避免互相顶掉。

## 连接与播放细节

- **断开后可以立即重连。** 两台设备均更新到 v0.14.0 后，控制端会先结束旧会话，被控端会继续等待下一次连接。「作为被控端」可以保持开启。对于每次只服务一个会话的直连程序（如 `rc-cli host`），连接失败或零帧时会在 2 秒后重试同一地址一次。
- **解码恢复。** 浏览器遇到 H.264 解码错误时会释放失效的解码器，并从可用的关键帧重新开始显示。连接的实际帧率可在画面顶部查看。
- **设备显示名自动上报**：被控端上报的 `hostname` 取**宿主机名**（macOS 用「电脑名称」，例如 `mac-mini`），不需要手工设别名；面板优先显示 `alias`，没有就显示 `hostname`。同一台机器跑多个被控端时，可以用角色的后缀区分（例如 `mac-mini · 真桌面`）。

## 本版传输更新

- 使用 Core `v0.2.28` 的传输实现：视频分片节奏、突发平滑、丢包/拥塞控制接口与中继调度，macOS 侧采用 `v0.2.26` 的采集与 VideoToolbox 编码路径。
- 自动选路并行准备中继和 P2P，双方使用实际握手选择初始路径。具备切换能力的双端可把已验证的 P2P 候选升级为会话路径；旧端仍可建立普通会话。隔离回环测试通过延迟打洞，已观察到中继持续出帧后升级到 P2P，切换期间视频逐帧校验和输入通过；真实跨网 NAT 的效果仍待验证。面板链路徽标只在实际路径确认后更新。
- 建议控制端和被控端同时更新。与旧版客户端互连时可回退到普通中继或 P2P，会受到旧端选路等待时间影响。
- 5K/6K 屏（如 5120×2880）超出 H.264 硬件编码上限 4096×4096，被控端会自动等比压到上限内（5120×2880 → 4096×2304）。此前会直接报 `VideoToolbox 编码不可用`，表现为控制端 `disconnected while waiting for Welcome`。
- HiDPI 超采样（如 2K 面板渲染 5120×2880 帧缓冲）时，按面板原生像素采集（`min(帧缓冲, 面板原生)`），不再白白多算 4 倍像素；低于原生的缩放档保持原样，不会被反向放大。平台无法判定面板原生（虚拟屏/EDID 覆写）时退回帧缓冲尺寸。
- 被控端 stderr 会追加写入临时目录下的 `dsh-rabbitcontrol-host.log`，便于排查对端问题。
- 服务端重装会导致 CA 变化。插件按服务端地址缓存 CA；若连接因证书校验失败且未出画面，会自动清除该地址的缓存，下一次连接重新取。
- 本插件尚未接入原生应用的运行期定时 P2P 重探测及完整迟滞降级策略。服务端 `v0.1.13` 及此前的双向调度优化需要单独更新服务器，本插件安装包不部署服务器。浏览器继续使用 WebCodecs 解码，Apple Media 依赖升级不代表浏览器改用了 VideoToolbox 解码。

## 前提与限制

- 对端必须是**支持信令的被控端**（`rc-bridge --serve … --signal-*`）或**地址可直达**的被控端（如 macOS 上的 `rc-cli host --listen`）。
- 跨网段且对端位于代理/NAT 之后时，打洞可能"握手成功但媒体不通"；本插件会自动改走中继，所以中继是可靠路径。
