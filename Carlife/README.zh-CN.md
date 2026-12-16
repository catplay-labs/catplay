# CarPlay 转 CarLife（P2L）

[CatPlay](../README.zh-CN.md) · [English](README.md) · 简体中文 · [LY2872 平台指南](platform/README.zh-CN.md)

P2L 让 iPhone 通过无线 CarPlay 连接支持百度有线 CarLife 的车机。对手机来说，转接盒是 CarPlay 接收端。对车机来说，它是 CarLife 移动设备。

目前支持的板型为 **LY2872**，搭载全志 V851S、RTL8733BS、64 MiB 内存、16 MiB NOR 和 MFi 芯片。上游 V851S3 固件适用于另一种硬件。[LY8952](platform/kernel/LY8952-OFFLINE.md) 目前仅支持离线开发。要构建可启动的系统，请参阅[平台指南](platform/README.zh-CN.md)。Yocto 的 `p2l-carlife-image` 包含应用，恢复镜像 `p2l-base-image` 不含应用。

使用远程 MFi 服务时，请同步升级客户端和服务端。本分支通过命令 `0x03` 查询硬件协议版本，上游 `f348f3d` 的服务端会拒绝该命令。直接使用本地 I²C 设备无需远程服务。

## 构建应用

请在 Linux 上准备支持 Rust 2024 Edition 的新版工具链、C/C++ 工具链、CMake、Clang/libclang 和 pkg-config。安装目标平台的 D-Bus、libusb 1.0、Opus、x264 和 libjpeg-turbo 3 或更高版本的开发库。默认的 CarPlay 构建还使用 OpenSSL 和 libyuv。上游构建环境可参考 [Dockerfile.ci](../Dockerfile.ci)。

在仓库根目录执行以下命令，构建带连接画面的 P2L 应用。

```sh
cargo build --locked -p catplay_c2a --no-default-features --features output-carlife,ui
```

如需原有的 CarPlay 发送端，使用默认构建命令。

```sh
cargo build --locked -p catplay_c2a
```

[默认功能](../c2a/catplay_c2a/Cargo.toml)包含 `output-carplay`、`ui` 和 `jemalloc`。`output-carplay` 和 `output-carlife` 同时启用或都不启用时，[构建脚本](../c2a/catplay_c2a/build.rs)会报错。运行时无法切换输出。交叉编译时要使用目标架构的库。如需使用依赖自带的 D-Bus 和 libusb 源码，请将构建选项改为 `output-carlife,ui,static-native`。[Yocto 配方](platform/yocto/meta-p2l/recipes-apps/catplay-p2l/catplay-p2l_git.bb)采用常规 P2L 构建选项。

## 转接盒如何工作

[CatPlay 无线接收端](../catplay_carplay_rx_gadget/)沿用原有的蓝牙、MFi、HomeKit、iAP2、AirPlay 和 RTP 实现来连接 iPhone。[P2L](app/src/prod_gadget.rs) 启动该接收端和 [OpenLife 会话](app/src/carlife_output/)，不启动 CarPlay USB 发送端。每部手机都有一个[控制适配器](app/src/proxy_rpc/tx_adapter.rs)，负责建立连接、切换模式和结束会话。音视频流建立后直接传输，无需经过控制队列。

| 传输方向 | 处理方式 |
| --- | --- |
| 视频传给车机 | P2L 向手机声明 1280 × 720 的分辨率，直接转发 H.264 视频，无需转码。[视频适配器](app/src/proxy_rpc/avc.rs)可以为关键帧补齐缺少的 SPS/PPS。转接盒本地的连接画面由 CatPlay 的界面渲染器和 x264 生成。 |
| 音频传给车机 | CatPlay 只解码一次 AAC 或 Opus。[carlife-audio](carlife-audio/) 将 PCM 转换为 CarLife 所需的格式并封装成帧。[音频调度模块](app/src/audio/audio_arbiter.rs)协调通话、Siri、提示音和麦克风采集。 |
| 车机输入传回手机 | OpenLife 处理 CarLife 协议、车型适配和输入过滤。[输入模块](app/src/proxy_rpc/car_to_iphone.rs)将触摸、媒体按键和旋钮操作转换为 CarPlay HID 报告。麦克风音频通过音频适配器回传。 |

系统服务负责初始化无线芯片，管理 BlueZ、D-Bus、Wi-Fi 热点、DHCP、ADB 和 USB gadget。选择 USB 传输时，应用打开 `/dev/usb_accessory`，等待进入 Android Open Accessory（AOA）模式。OpenLife 负责会话协商和协议心跳。判断连接是否就绪时，还要检查车机版本协商及视频初始化和启动状态。

## 配置转接盒

1. **设置网络和硬件。** 系统在生成热点配置时一并生成 `/etc/catplay/catplay.conf`。工作目录中有效的 `c2a.toml` 优先。做 RAM 测试时，可将 [LY2872 示例](config/c2a.ly2872.toml)复制为 `c2a.toml`，替换占位密码，并确保网卡、SSID 和信道与实际热点一致。示例使用 `hci0` 和 `wlan0`，MFi 芯片位于 I²C 总线 3，地址为 `0x10`。
2. **选择存储位置。** P2L 默认在 CatPlay 初始配置的 `persist_dir` 下查找 `carlife.toml`。也可以通过 `CARLIFE_CONFIG` 指定其他文件路径。文件不存在时，P2L 会自动创建。系统镜像使用 `/persist/p2l`。RAM 示例使用 `/tmp/p2l`，重启后应用参数和配对缓存会丢失。
3. **调整 CarLife 参数。** 音频延迟、缓冲区、车机蓝牙地址和传输方式见[配置示例](device-config/config.example.toml)。配置接口返回 `requires_restart` 为真时，请重启主程序。

| 配置项 | 作用 |
| --- | --- |
| `carlife_transport` | 默认为 `"usb"`。与电脑端通过 TCP 联调时，选择 `"tcp_listen"`。应用在 `carlife_tcp_bind`（默认 `127.0.0.1`）上监听七个通道端口，传输时不使用 AOA 外层封装。 |
| `telephony_mode` | 默认 `"auto"`（实车未验证）按车机配置自动选择模式，当前通用与本田 `20772104` 配置均为 `"downlink_only"`。已有显式值保留：`"downlink_only"` 只在 CH4 播放通话声音；`"duplex_ch3_ch5"` 和 `"duplex_ch4_ch5"` 分别在 CH3 和 CH4 播放，并均从 CH5 采集麦克风音频；`"duplex_ch5"` 在 CH5 VR 播放，并同时从 CH5 MIC 收音（实车未验证）；`"muted"` 关闭通话音频。保存通话模式后在下次通话生效，通话中保持固定；Siri 与其他设置仍按原要求重启生效。网页控制台会显示实际生效的通话模式及其自动/手动来源。 |
| `siri_reply_channel` | 默认 `"auto"` 跟随车型，通用和本田 `20772104` 目前均使用 CH4 TTS 半双工。已保存的手动选择保持不变。`"ch5"` 先用 CH5 MIC 收音，再用 CH5 VR 回复。`"ch4"` 先用 CH5 MIC 收音，再用 CH4 TTS 回复。`"ch5_duplex"` 在 CH5 VR 回复时可继续 CH5 MIC 收音，需手机请求录音且车机支持（实车未验证）。 |
| `playback.max_video_fps` | 每秒 15–30 帧，默认 30 帧。 |

### 网页控制台

连接转接盒的 Wi-Fi 后，打开 `http://192.168.50.2/`。[系统 Web 服务](system-web/)提供页面，并通过 [Unix 套接字](device-web/) `/run/p2l/carlife-web.sock` 将 CarLife API 请求转发给主程序。

- `/system/` 通过 `p2l-app` 控制主程序。修改设备名称后，Wi-Fi、蓝牙和连接画面会在系统下次启动时一起改名。
- `/carlife/` 提供会话状态、参数设置和硬件测试。主程序从系统生成的 CatPlay 配置中读取实际网络参数。`network_requires_system_apply` 为真时，保存的参数与系统配置有差异。单独重启主程序不会改变热点设置。
- `/system/diagnostics/` 提供日志和诊断包下载。主程序停止后仍可使用。请在断电前导出内存中的日志。

协议追踪由独立的 `openlife-trace` 提供，MD 会话不依赖它。在 `/system/diagnostics/` 开始详细采集后，**请在停止或到期前下载诊断包**。打开包内的 `carlife-diagnostics.json`，可在 `log.text` 查看中文摘要，在 `protocol.text` 查看限长的十六进制控制报文载荷。停止或到期后会清空这两项缓存。采集不保存音视频流。

车机握手样本在 `/carlife/` 单独下载。两种下载都可能包含未脱敏的设备标识、认证数据或位置，请勿公开分享。

在 `/carlife/` 的「真实硬件测试」中，停车后暂停音乐、调低音量。测试时持续讲话，听 3 秒的 1 kHz 提示音。「CH3 媒体」同时用 CH3 播放、CH5 收音。包数、字节数和 RMS 只反映麦克风输入，扬声器是否出声请以试听为准。该测试尚未实车验证。

## 测试

在仓库根目录执行以下命令。锁定版本的依赖都已缓存后，可以在 Cargo 命令中加上 `--offline`。

以下命令测试音频、配置、Web 服务、RCS 和 MFi。

```sh
cargo test --locked -p lycarplay_carlife_audio -p lycarplay_config \
  -p lycarplay_web -p catplay_system_web -p catplay_rcs --lib --tests
cargo test --locked -p catplay_mfi --features local --lib
```

以下命令测试 Linux 应用和共用的接收端代码。

```sh
cargo test --locked -p catplay_carlife_app --lib --tests
cargo test --locked -p catplay_carplay --lib --test rcs_stream_desc
cargo test --locked -p catplay_iap2_client --lib
cargo test --locked -p catplay_hap --lib storage_file
cargo test --locked -p catplay_bonjour --lib raw::mdns_announcer::tests
```

[电脑端模拟车机测试](tools/carlife-host/README.md)和网页控制台测试分别使用 Python 3 和 Node.js。以下命令不会打开 USB 设备。

```sh
python3 -m unittest discover -s Carlife/tools/carlife-host/tests -v
node --test Carlife/system-web/tests/frontend/console.test.cjs
```

队列计数和 USB 写入成功只能说明数据在转接盒内的传输进度。画面、声音、Siri、通话、抬头显示和长时间运行表现仍需在目标手机与车机上确认。本 fork 尚未在实机上验证原有的 CarPlay 输出。

## 来源与署名

- [本 fork](https://github.com/kuailezhiyuan/catplay) 基于 [CatPlay `f348f3d`](https://github.com/catplay-labs/catplay/commit/f348f3d1ef6976896cff1c09c80de96c2dcc1cbb)。[应用依赖清单](app/Cargo.toml)将 [OpenLife 固定在 `cc07843`](https://github.com/kuailezhiyuan/openlife-rs/commit/cc078439566226b841a8053471a8bc801887ddcc)，用于 CarLife 会话、车型适配、USB 和 TCP 传输。
- 早期引入及改编的代码见[署名说明](provenance/NOTICE)、[历史来源版本](provenance/source-revisions.json)和[协议参考资料](provenance/protocol-upstreams.json)。
- [RCS 和 CSM 署名说明](carplay-rcs/NOTICE.md)列出了 DiPlay 和 xcertplay 的贡献。[连接画面字体说明](app/assets/NOTICE)记录了 Noto Sans CJK SC 子集的来源和[许可证](app/assets/OFL.txt)。

Based on LIVI by Lasse Heitgres (https://github.com/f-io/LIVI)
