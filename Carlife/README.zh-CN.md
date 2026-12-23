# CarPlay 转 CarLife（P2L）

[CatPlay](../README.zh-CN.md) · [English](README.md) · 简体中文 · [平台指南](platform/README.zh-CN.md)

P2L 让 iPhone 通过无线 CarPlay 连接支持百度有线 CarLife 的车机。对手机来说，转接盒是 CarPlay 接收端；对车机来说，它是 CarLife 移动设备。

目前支持的板型为 **LY2872**（全志 V851S、RTL8733BS、64 MiB 内存、16 MiB SPI NOR、MFi v2）和 **LY8952**（全志 V851S、AIC8800D80、64 MiB 内存、16 MiB SPI NOR、MFi v3）。上游 V851S3 NAND 固件适用于不同硬件，互不通用。要构建可启动的系统，请参阅[平台指南](platform/README.zh-CN.md)。Yocto 的 `p2l-carlife-image` 包含应用，基础镜像 `p2l-base-image` 不含应用。FEL 内存救援使用单独的 `p2l-recovery-image`。

使用远程 MFi 服务时，请同步升级客户端和服务端。本分支通过命令 `0x03` 查询硬件协议版本，上游 `v0.40.0`（`bcbc40e`）的服务端会拒绝该命令。直接使用本地 I²C MFi 芯片无需远程服务。

## 构建应用

请在 Linux 上准备支持 Rust 2024 Edition 的新版工具链、C/C++ 工具链和 `pkg-config`，并安装目标平台的 **D-Bus** 和 **libusb 1.0** 开发库。

合并上游 `v0.40.0` 并将 P2L 的 Opus 切换为 `catplay_opus` 后，无论是 `output-carlife` 还是 `output-carplay`，都不再需要系统级的 `libopus`、`x264`、`libjpeg-turbo`、`libyuv` 或 `OpenSSL`：
- 界面图像解码、YUV 转换和连接画面 H.264 帧内编码均使用纯 Rust 实现（`catplay_jpeg`、`catplay_yuv`、`catplay_intra`），HomeKit 加密（`catplay_hap`）同样为纯 Rust。
- P2L 的 Opus 使用纯 Rust `catplay_opus`，AAC 使用随包编译的 `fdk-aac`（依赖 C/C++ 工具链）。
- 默认 CarPlay 构建使用纯 Rust AAC/Opus、`alac` 以及随包编译的 `jemalloc`。
- [Dockerfile.ci](../Dockerfile.ci) 保留了上游更完整的 CI 构建环境，可供参考或运行可选 C 后端测试。

在仓库根目录执行以下命令，构建带连接画面的 P2L 应用：

```sh
cargo build --locked -p catplay_c2a --no-default-features --features output-carlife,ui
```

如需原有的 CarPlay 发送端，使用默认构建命令：

```sh
cargo build --locked -p catplay_c2a
```

[默认功能](../c2a/catplay_c2a/Cargo.toml)包含 `output-carplay`、`ui` 和 `jemalloc`。`output-carplay` 和 `output-carlife` 同时启用或都不启用时，[构建脚本](../c2a/catplay_c2a/build.rs)会报错，运行时无法切换输出。交叉编译时请提供目标架构的 D-Bus 和 libusb 库；如需从源码静态编译这两个依赖，可将构建选项改为 `output-carlife,ui,static-native`。[Yocto 配方](platform/yocto/meta-p2l/recipes-apps/catplay-p2l/catplay-p2l_git.bb)采用常规 P2L 构建选项。

## 转接盒如何工作

[CatPlay 无线接收端](../catplay_carplay_rx_gadget/)沿用上游的蓝牙、MFi、HomeKit、iAP2、AirPlay 和 RTP 实现来连接 iPhone。[P2L](app/src/prod_gadget.rs) 启动该接收端和 [OpenLife 会话](app/src/carlife_output/)，不启动 CarPlay USB 发送端。每部手机都有一个[控制适配器](app/src/proxy_rpc/tx_adapter.rs)，负责建立连接、切换模式和结束会话；音视频流建立后直接传输，无需经过控制队列。

P2L 将无线 CarPlay 会话与车机生命周期严格绑定：车机完成 CarLife 握手和显示协商前，不会向手机开放无线 CarPlay 接入；车机断开后，P2L 会主动关闭当前 CarPlay RTSP 会话、注销待确认的蓝牙配对请求，并清理残留的媒体、元数据和输入状态，确保下次重新连接时状态干净。

| 传输方向 | 处理方式 |
| --- | --- |
| 视频传给车机 | P2L 向手机声明 1280 × 720 分辨率并直接透传 H.264 视频流，无需转码。[视频适配器](app/src/proxy_rpc/avc.rs)会按需为关键帧补齐缺少的 SPS/PPS。转接盒本地连接画面由 CatPlay 的界面渲染器和纯 Rust H.264 帧内编码器（`catplay_intra`）生成。 |
| 音频传给车机 | CatPlay 只解码一次 AAC（`fdk-aac`）或 Opus（`catplay_opus`），并将 RTP 丢包补偿限制在实际时间戳间隔内。[carlife-audio](carlife-audio/) 将 PCM 转换为 CarLife 帧：CH3 媒体使用 48 kHz 立体声 4096 字节定长包，CH4 语音 / CH5 VR 使用 20 ms 单声道包，普通导航的 CH4 PCM 则在每次重采样后立即发送。超过 10,240 字节的载荷才拆包，各采样率上限相同。短包不攒包、不补零，PTS 按累计输出采样数计算。[音频调度模块](app/src/audio/audio_arbiter.rs)协调通话（将 CarPlay 通话状态同步到 OpenLife `PhoneState` 以便语音/VR 通道恢复）、Siri、提示音和麦克风采集。 |
| 车机输入传回手机 | OpenLife 处理 CarLife 协议、车型适配和输入过滤。[输入模块](app/src/proxy_rpc/car_to_iphone.rs)将触摸、媒体按键和旋钮操作转换为 CarPlay HID 报告。麦克风音频通过音频适配器回传。 |

系统服务负责初始化无线芯片，管理 BlueZ、D-Bus、Wi-Fi 热点、DHCP、ADB 和 USB gadget。选择 USB 传输时，应用打开 `/dev/usb_accessory`，等待进入 Android Open Accessory（AOA）模式。OpenLife 负责会话协商和协议心跳；车机会话建立且视频初始化提供显示参数后，盒子就可以邀请 iPhone 连接，无需等待 `VIDEO_START`。

在 **LY2872** 和 **LY8952** 上，板载 SPI 状态指示灯（`/dev/p2l-led`，使用 DMA 减少启动时的 SPI 传输间断）会直观显示当前阶段：
- **紫色渐亮后常亮**：已上电，等待车机接入。
- **冰蓝色呼吸（3 秒一轮）**：车机已就绪，等待 iPhone 连接。
- **平滑熄灭**：正在进行 CarPlay 投屏。
- **低亮琥珀色**：系统重启中。

## 配置转接盒

1. **设置网络和硬件。** 系统在生成热点配置时一并生成 `/etc/catplay/catplay.conf`。工作目录中有效的 `c2a.toml` 优先。做 RAM 测试时，可将 [LY2872 示例](config/c2a.ly2872.toml)复制为 `c2a.toml`，替换占位密码，并确保网卡、SSID 和信道与实际热点一致。LY2872 和 LY8952 均使用 `hci0`、`wlan0`，MFi 芯片位于 I²C 总线 3、地址 `0x10`。
2. **选择存储位置。** P2L 默认在 CatPlay 初始配置的 `persist_dir` 下查找 `carlife.toml`。也可以通过 `CARLIFE_CONFIG` 指定其他文件路径。文件不存在时，P2L 会自动创建。系统镜像使用 `/persist/p2l`。RAM 示例使用 `/tmp/p2l`，重启后应用参数和配对缓存会丢失。
3. **调整 CarLife 参数。** 音频延迟、缓冲区、车机蓝牙地址和传输方式见[配置示例](device-config/config.example.toml)。配置接口返回 `requires_restart` 为真时，请重启主程序。

| 配置项 | 作用 |
| --- | --- |
| `carlife_transport` | 默认为 `"usb"`。与电脑端通过 TCP 联调时，选择 `"tcp_listen"`。应用在 `carlife_tcp_bind`（默认 `127.0.0.1`）上监听七个通道端口，传输时不使用 AOA 外层封装。 |
| `telephony_mode` | 默认 `"auto"`（实车未验证）按车机配置自动选择模式，当前通用与本田 `20772104` 配置均为 `"downlink_only"`。已有显式值保留：`"downlink_only"` 只在 CH4 播放通话声音；`"duplex_ch3_ch5"` 和 `"duplex_ch4_ch5"` 分别在 CH3 和 CH4 播放，并均从 CH5 采集麦克风音频；`"duplex_ch5"` 在 CH5 VR 播放，并同时从 CH5 MIC 收音（实车未验证）；`"muted"` 关闭通话音频。保存通话模式后在下次通话生效，通话中保持固定；Siri 与其他设置仍需重启主程序生效。网页控制台会显示实际生效的通话模式及其自动/手动来源。 |
| `siri_reply_channel` | 默认 `"auto"` 跟随车型，通用配置使用 CH4 TTS 半双工。识别到本田渠道号 `20772104` 后，自动切换到 CH5 VR 半双工。已保存的手动选择保持不变。`"ch5"` 先用 CH5 MIC 收音，再用 CH5 VR 回复。`"ch4"` 先用 CH5 MIC 收音，再用 CH4 TTS 回复。`"ch5_duplex"` 在 CH5 VR 回复时可继续 CH5 MIC 收音，需手机请求录音且车机支持（实车未验证）。 |
| `playback.max_video_fps` | 每秒 15–30 帧，默认 30 帧。 |

### 网页控制台

连接转接盒的 Wi-Fi 后，打开 `http://192.168.50.2/`（也可通过 USB ADB 执行 `adb -s <设备序列号> forward tcp:8080 tcp:80` 后访问 `http://127.0.0.1:8080/`）。[系统 Web 服务](system-web/)提供页面，并通过 [Unix 套接字](device-web/) `/run/p2l/carlife-web.sock` 将 CarLife API 请求转发给主程序。

- `/system/` 通过 `p2l-app` 控制主程序启停，提供软件重启与恢复操作，并管理设备标识与热点：
  - **设备名称**（默认 `LynxAir-XXXX`，1–32 个可打印 ASCII 字符，不能全为空格）：Wi-Fi、蓝牙和连接画面共用，保存后在系统下次启动时生效。
  - **Wi-Fi 热点密码**（8–63 个可打印 ASCII 字符，不能全为空格，页面不回显已保存密码）：保存后不影响当前连接，下次开机生效。恢复 CarLife 默认参数会保留热点密码，恢复出厂设置会还原固件默认密码。
- `/carlife/` 提供会话状态、参数设置、握手样本导出和硬件测试。主程序从系统生成的 CatPlay 配置中读取实际网络参数；`network_requires_system_apply` 为真时，说明保存的参数与系统配置有差异，单独重启主程序不会改变热点设置。
- `/system/diagnostics/` 提供日志和诊断包下载。主程序停止后仍可使用。请在断电前导出内存中的日志。

协议追踪由独立的 `openlife-trace` 提供，MD 会话不依赖它。在 `/system/diagnostics/` 开始详细采集后，**请在停止或到期前下载诊断包**。打开包内的 `carlife-diagnostics.json`，可在 `log.text` 查看中文摘要，在 `protocol.text` 查看限长的十六进制控制报文载荷。停止或到期后会清空这两项缓存。采集不保存音视频流。

车机握手样本在 `/carlife/` 单独下载。两种下载都可能包含未脱敏的设备标识、认证数据或位置，请勿公开分享。

在 `/carlife/` 的「真实硬件测试」中，停车后暂停音乐、调低音量。测试时持续讲话，听 3 秒的 1 kHz 提示音。「CH3 媒体」同时用 CH3 播放、CH5 收音。包数、字节数和 RMS 只反映麦克风输入，扬声器是否出声请以试听为准。该测试尚未实车验证。

## 测试

在仓库根目录执行以下命令。锁定版本的依赖都已缓存后，可以在 Cargo 命令中加上 `--offline`。

要单独检查普通导航分包和 RTP 丢包补偿，可运行以下测试。

```sh
cargo test --locked -p lycarplay_carlife_audio --test writer navi_
cargo test --locked -p catplay_carplay --lib concealment_stops_at_the_next_rtp_timestamp
```

以下命令测试音频、配置、Web 服务、RCS 和 MFi：

```sh
cargo test --locked -p lycarplay_carlife_audio -p lycarplay_config \
  -p lycarplay_web -p catplay_system_web -p catplay_rcs --lib --tests
cargo test --locked -p catplay_mfi --features local --lib
```

以下命令测试 Linux 应用和共用的接收端代码。应用测试会在 `/tmp` 下保存临时会话数据，要求该目录位于 tmpfs 上。使用 Docker 时可给 `docker run` 加上 `--tmpfs /tmp:exec,mode=1777`。

```sh
cargo test --locked -p catplay_carlife_app --lib --tests
cargo test --locked -p catplay_carplay --lib --test rcs_stream_desc
cargo test --locked -p catplay_iap2_client --lib
cargo test --locked -p catplay_hap --lib storage_file
cargo test --locked -p catplay_bonjour --lib raw::mdns_announcer::tests
```

[电脑端模拟车机测试](tools/carlife-host/README.md)和网页控制台测试分别使用 Python 3 和 Node.js。以下命令不会打开 USB 设备：

```sh
python3 -m unittest discover -s Carlife/tools/carlife-host/tests -v
node --test Carlife/system-web/tests/frontend/console.test.cjs
```

队列计数和 USB 写入成功只能说明数据在转接盒内的传输进度。画面、声音、Siri、通话、抬头显示和长时间运行表现仍需在目标手机与车机上确认。本 fork 尚未在实机上验证原有的 CarPlay 输出。

## 来源与署名

- [本 fork](https://github.com/kuailezhiyuan/catplay) 基于上游 [CatPlay `v0.40.0`（`bcbc40e`）](https://github.com/catplay-labs/catplay/commit/bcbc40e1d76dd493d4c9472a28f20911f4b95c46)。[应用依赖清单](app/Cargo.toml)将 [OpenLife 固定在 `235f91c`](https://github.com/kuailezhiyuan/openlife-rs/commit/235f91c268b4d914ab12bc5a04d814166cf2cadc)，用于 CarLife 会话、车型适配、协议追踪、USB 和 TCP 传输。
- 早期引入及改编的代码见[署名说明](provenance/NOTICE)、[历史来源版本](provenance/source-revisions.json)和[协议参考资料](provenance/protocol-upstreams.json)。
- [RCS 和 CSM 署名说明](carplay-rcs/NOTICE.md)列出了 DiPlay 和 xcertplay 的贡献。[连接画面字体说明](app/assets/NOTICE)记录了 Noto Sans CJK SC 子集的来源和[许可证](app/assets/OFL.txt)。

Based on LIVI by Lasse Heitgres (https://github.com/f-io/LIVI)
