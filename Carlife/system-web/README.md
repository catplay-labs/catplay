# LynxAir 系统控制台

系统服务 `p2l-system-web`（监听 `0.0.0.0:80`）提供全部页面（`/` 与 `/system/`、`/carlife/`、`/system/diagnostics/`）、系统操作及诊断包。CarLife 仅通过 `/run/p2l/carlife-web.sock` 保留已有业务数据和专项动作接口；停止或挂起主程序后，系统页面和日志下载仍可使用。

连接设备热点后访问 `http://192.168.50.2/`。通过 USB 调试时，可运行 `adb -s <设备序列号> forward tcp:8080 tcp:80`，再打开 `http://127.0.0.1:8080/`。Linux hostname 不代表另外提供了同名 DNS 服务。

## 名称、热点密码与固定标识

默认显示名为 `LynxAir-XXXX`，通常取工厂 Wi-Fi MAC 后四位大写十六进制；若无线驱动上报 `88:00:33:77:xx:xx`（例如 LY8952 的 AIC8800D80 驱动在未烧录固定地址时随机生成末两字节），`p2l-device` 会改为按芯片 SID 派生固定本地单播 Wi-Fi 地址（`02:...`）并取其后四位作为默认名，同时在诊断中保留驱动上报的原始 MAC。Web 只设置一个名称，Wi-Fi、蓝牙和连接画面共用；允许 1–32 个可打印 ASCII 字符，不能全为空格。保存后仅下次开机应用，单独重启主程序或 Wi-Fi 不会提前改名。

在「系统管理」的「Wi-Fi 热点密码」中输入两次新密码并保存。密码需要 8–63 个可打印 ASCII 字符，不能全为空格。系统和 CarLife 接口均不回显已保存的密码。当前连接不受影响，下次启动设备后请用新密码连接热点。恢复 CarLife 默认参数会保留热点密码，恢复出厂设置会还原固件默认密码。

ADB 序列号为 `LynxAir-<完整大写 SID>`，hostname 为 `lynxair-<完整小写 SID>`，与用户显示名无关。SSH 主机密钥和 D-Bus machine-id 保存在 `/persist/system`，正常重启和固件更新继续复用。恢复镜像没有 persist 时只提供明确标注的临时 SSH 身份；固定 ADB/hostname 不依赖无线或主程序。

## CarLife 配置与硬件测试

`/carlife/` 展示手机→盒子与盒子→车机状态、音视频及麦克风计数（收发与队列计数不代表车机实际播放或显示），并提供 CarLife 参数编辑与硬件测试：

- **Siri 音频（`siri_reply_channel`）**：默认 `auto`（跟随车型配置；通用配置使用 CH4 TTS 半双工，识别到本田 `20772104` 后使用 CH5 VR 半双工），可选 `ch5`（CH5 VR 半双工）、`ch4`（CH5 → CH4 TTS 半双工）或 `ch5_duplex`（CH5 VR 全双工）。页面同时显示已保存值与当前生效值，修改后需重启主程序生效。
- **通话音频（`telephony_mode`）**：默认 `auto`（跟随车机配置；当前通用与本田 `20772104` 均使用 `downlink_only`），可选 `duplex_ch5`（CH5 VR 全双工）、`duplex_ch3_ch5`（CH3 MEDIA + CH5 MIC）、`duplex_ch4_ch5`（CH4 TTS + CH5 MIC）、`downlink_only`（CH4 TTS 仅下行）或 `muted`（静音）。保存后**从下次通话生效**，无需重启主程序；页面分别显示本次通话生效模式（含自动/手动来源）与下次通话配置。
- **高级参数与传输**（完整示例见 [config.example.toml](../device-config/config.example.toml)）：
  - 本田蓝牙 / `bluetoothIDs` 覆盖 MAC（`oem_bt_mac`，留空时自动发送盒子本机蓝牙适配器地址，仅需手动覆盖时填写）、录音启动后麦克风延迟（`mic_after_tips_ms`，默认 `0` ms，0–10000）、CH4 TTS 采样率（`ch4_sample_rate`，默认 `16000` Hz，可选 `8000`/`16000`/`24000`/`32000`/`44100`/`48000`）、传输模式（`carlife_transport`，默认 `usb`；可选 `tcp_listen`，监听 `carlife_tcp_bind`，默认 `127.0.0.1`）。
  - 低延迟调节（`playback.*`）：`media_start_ms` 默认 `0`（0–600 ms）；`nav_start_ms` 与 `speech_start_ms` 默认 `32` ms（上限为 `voice_buffer_ms`）；`telephony_start_ms` 默认 `32` ms（`duplex_ch3_ch5` 时上限 `600` ms，其余上限 `voice_buffer_ms`）；`voice_buffer_ms` 默认 `80`（20–80 ms）；`mic_buffer_ms` 默认 `160`（128–320 ms）；`max_video_fps` 默认 `30`（15–30）。各音频角色上报延迟 `audio_latencies_ms.*.{input,output}` 默认均为 `0`（0–2000 ms）。
  - 除 `telephony_mode` 外，其余 CarLife 参数保存后需到「系统管理」重启主程序生效。配对目录只读展示；提交配置时省略密码会保留现有热点密码。
- **真实硬件测试与独立导出**（需已连接 CarLife，请停车并调低音量，每次仅运行一项）：
  - `CH4 / CH5 双向测试`（3 秒 1 kHz CH4 测试音 + 5 秒 CH5 收音观察）与 `CH3 媒体` 测试（先暂停音乐；3 秒 1 kHz CH3 测试音并统计 CH5 收音包数、字节数、RMS 与末包时间，支持「停止测试」）。统计仅反映写出包数与麦克风输入，扬声器是否出声需在车内确认。
  - `发送 HUD 测试` 与 `录制 5 秒 CH5 WAV`（独立下载，不进入系统诊断包）。
  - `下载车机样本 JSON`（`hu-sample.json`）：导出当前 CarLife 连接的双向握手原文（内存保留，最多 192 条、96 KiB 载荷，重连、重启或断电后清空），不放入系统诊断包；内容未脱敏，可能包含设备标识和认证数据，请妥善保管。

## 诊断采集与恢复

系统管理页（`/system/`）控制主程序启停、软件重启和恢复设置；日志诊断页（`/system/diagnostics/`）控制临时采集、标记问题时间点、查看最近关键错误并下载系统诊断包。请求成功、操作已受理和实际完成分别显示。

普通采集默认 30 分钟到期；详细采集必须手动开启，默认 5 分钟到期。详细采集开启时，主程序通过 `openlife-trace` 在内存中记录中文协议摘要、限长十六进制原始控制报文载荷以及结构化时间线（`carlife-timeline.json`，记录导航、语音、音频起止与控制事件，不保存音视频流）。**详细采集停止或到期后会清空 `carlife-diagnostics.json` 中的详细日志和协议缓存，请先下载诊断包，再停止采集。**

系统诊断包（`lynxair-system-diagnostics.tar.gz`，单来源上限 128 KiB、总输入 1 MiB、压缩输出 2 MiB）包含实时 `carlife-diagnostics.json`、详细采集时的 `carlife-timeline.json`、最后成功缓存的 `carlife-status.json`、固定日志来源（`app.log(.1)` 及 `dbus`/`bluetooth`/`wifi`/`ssh`/`web`/`adb`/`usb-console`/`radio` 系统日志）、内核日志、`history/app-{last,previous}-exit.json` 异常退出摘要、`session.json`（含时间点标记）和 `manifest.json`（逐项说明可用、缺失或截断）。点击下载时会先限时请求实时业务状态；主程序不可用仍继续下载系统来源。系统凭据和配对文件会被排除或脱敏，但诊断包中的 CarLife 控制报文与 OpenLife 日志保留未脱敏内容，可能含设备标识、认证数据或位置，请勿公开分享。

恢复主程序参数会先安全停止进程，仅删除 CarLife 参数文件再启动，保留配对、名称、热点密码和日志。恢复出厂设置需要确认，标记落盘后软件重启，在系统服务启动前清除用户参数、配对、连接缓存、显示名、热点密码和诊断记录。保留当前固件、固定标识、SSH/machine-id、工厂 MAC、校准及原始认证材料；不格式化 persist。

页面可见时才轮询，隐藏或离开立即取消请求、等待和定时器。后台空闲只阻塞等待连接，不轮询主程序或采样 `/proc`。普通系统输出由独立进程所有者限额轮转；应用不可达时关闭详细诊断失败会明确记录，不宣称已关闭。异常退出摘要只由 `p2l-app` 在实际进程回收事件中生成。Web 状态查询和下载均只读这些记录，不根据非零退出码重复判断崩溃，也不因此写 Flash。手动停止、重启和停止超时后的强制结束不作为意外崩溃。

## 构建与验证

保留可读 assets，使用现有离线 esbuild **0.28.1** 生成部署文件（前端接口与布局校验见 [FRONTEND.md](FRONTEND.md)）：

```sh
node Carlife/system-web/tests/frontend/pack-assets.cjs /path/to/esbuild "$PWD/Carlife/system-web/assets" "$PWD/Carlife/platform/build/web-assets"
```

配方将源文件与输出逐项匹配 SHA256，只安装五个压缩资源文件，不安装源映射、测试材料或额外 gzip 副本。EROFS 继续使用 Zstd22/64 KiB，内核继续使用 GZIP，模块不单独压缩。离线测试位于各自独立 tests 目录，可在仓库根目录运行：

```sh
cargo test --locked -p catplay_system_web --lib --tests
node --test Carlife/system-web/tests/frontend/console.test.cjs
```
