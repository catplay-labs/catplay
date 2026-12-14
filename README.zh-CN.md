<img src="./c2a/catplay_c2a/assets/logo_hires.png" alt="CatPlay" width="300">

[English](README.md) · 简体中文

# CatPlay（CarLife / LY2872 分支）

[CatPlay](https://github.com/catplay-labs/catplay) 用 Rust 实现了 CarPlay 的发送端与接收端，支持 USB 有线及 Wi-Fi/蓝牙无线连接，自行实现了 AirPlay、HomeKit、MFi 和 iAP2 协议栈，无需依赖闭源 CarPlay SDK。其自带的 **Carplay2Air** 应用配合定制 Yocto 固件，运行在带 Apple MFi 芯片的平价转接盒上，用于将有线 CarPlay 车机升级为无线 CarPlay。

本分支基于上游 [CatPlay `f348f3d`](https://github.com/catplay-labs/catplay/commit/f348f3d1ef6976896cff1c09c80de96c2dcc1cbb)，保留了编译期选择输出协议的能力（`output-carplay` / `output-carlife` 互斥，当前仅实机验证了 CarLife 路径），并重点完成了两项工作：
1. 适配 **LY2872** 公版主板（全志 V851S + RTL8733BS + 64 MiB 内存 + 16 MiB SPI NOR），提供 Yocto 固件构建层与内置网页控制台（设备管理、参数配置与诊断日志导出）。
2. 结合 Rust CarLife 协议库 **[OpenLife (`openlife-rs`)](https://github.com/kuailezhiyuan/openlife-rs)**，在 `Carlife/app` 中实现了 **CarPlay 转 CarLife（P2L）**（见 [CarLife 应用指南](Carlife/README.zh-CN.md)），让仅支持有线 CarLife 的车机也能使用无线 CarPlay。

## 为什么重写这套固件？

市面上几十到百元级的互联盒子，底层大多是同一批公版硬件（单线 USB 供电+数据、自带 Wi-Fi/蓝牙与 MFi 芯片），硬件底子其实够用，但**原厂闭源固件体验非常糟糕**：

* **性能低下，发热严重**：单核小内存环境下，原厂程序架构臃肿、资源占用高，长时间运行机身发烫，进而引发卡顿、音画掉帧。
* **稳定性差**：冷启动握手失败、车机休眠唤醒后假死断连、导航播报时音频卡顿等问题频发。
* **功能残缺且无法排查**：公版固件为凑合兼容所有车型做了大量妥协，遇到通话挂断后音乐不恢复、方控按键异常、仪表 HUD 导航不更新等问题，由于完全闭源，既查不出原因也没法按车机特性做定制。

这个项目的思路很直接：**保留廉价现成的公版硬件，彻底替换低效的原厂软件栈**。整条链路由 Rust 编写且完全开源：
* **无线 CarPlay 侧（CatPlay）**：沿用 CatPlay 无线接收端接管蓝牙、MFi、HomeKit、iAP2、AirPlay 与 RTP 会话。
* **P2L 桥接层（`Carlife/app`）**：向 iPhone 声明 1280×720 分辨率并直接透传 H.264 视频流不做二次重编码（同时按需为关键帧补齐 SPS/PPS，仅本地连接画面使用 `x264` 渲染）；音频单次解码 AAC/Opus 后转换为 CarLife PCM 帧并统一仲裁通话、Siri、提示音与麦克风；将车机触控、媒体按键与旋钮转换为 CarPlay HID 报告，并桥接导航指引（HUD）与媒体元数据。
* **有线 CarLife 侧（OpenLife）**：接管 CarLife 协议会话、传输与车型差异化适配。

## 关于 OpenLife

[OpenLife (`openlife-rs`)](https://github.com/kuailezhiyuan/openlife-rs) 是一个非官方开源的 Rust CarLife 协议库（与百度无关联，衍生自 [`0x5e/cp2cl`](https://github.com/0x5e/cp2cl)，采用 `GPL-3.0-or-later` 协议），本身不耦合 CarPlay 逻辑，采用多 crate 分层设计（`openlife-proto` / `openlife-md` / `openlife-profiles` / `openlife-usb` / `openlife-tcp`，并预留 `openlife-hu`）：

* **多后端传输**：支持 Linux FunctionFS、Linux `/dev/usb_accessory`（USB AOA）、7 端口 TCP（方便电脑端模拟车机联调）及通用双工字节流；本分支的 P2L 应用使用 `/dev/usb_accessory` 与 TCP 两种模式。
* **完整 MD 协议栈**：处理 CarLife 握手与鉴权（v2 MD5 challenge 与可选 RSA 签名）、协议心跳，以及控制信令、视频、媒体（MEDIA）、导航播报（TTS）、麦克风（VR）、触控/按键输入、订阅与车辆数据通道。
* **可解耦的车型配置（`openlife-profiles`）**：按车机上报的渠道号选择独立配置，将固定分辨率、暂停保活、前台恢复、帧大小与视频队列/IDR 恢复策略、媒体缓冲过期、重复触控过滤、Siri 半双工切换、仪表 HUD 节流与道路名格式等车机怪癖与核心状态机解耦，便于按具体车型精细调校。

## 已验证环境与快速开始

本分支目前仅在以下实机与实车环境中完成验证，暂未测试其他主板或车型（`LY8952` 目前仅提供离线开发支持）：

* **转接盒主板**：`LY2872`（全志 V851S / RTL8733BS / 64 MiB RAM / 16 MiB SPI NOR / 带 Apple MFi 芯片）
* **测试车型**：东风本田十一代思域（搭载 **Honda CONNECT 3.0** 智导互联系统）
  * **车机规格**：9 英寸中控屏 + 10.2 英寸液晶仪表，原厂仅支持有线百度 CarLife（USB AOA）
  * **CarLife 渠道号**：`20772104`（`openlife-profiles` 已内置对应配置）
  * *注：其他搭载同代 Honda CONNECT 3.0 系统的本田车型理论上行为相近，但尚未实车验证。*
* **固件构建**：基于 Yocto 构建，请按 [LY2872 平台指南](Carlife/platform/README.zh-CN.md) 自行编译刷入；应用配置、网页控制台（`http://192.168.50.2/`）与本地测试见 [CarLife 应用指南](Carlife/README.zh-CN.md)。

> **注意**：同名转接盒可能混用不同主板，且 `LY2872`（SPI NOR + RTL8733BS）与上游 `V851S3`（NAND + AIC8800D80）虽然主控同为 V851S 但固件不通用，刷机前务必核对硬件标识。如需其他主板或原生有线 CarPlay 车机的预编译固件，请直接查看[上游仓库](https://github.com/catplay-labs/catplay)。

## 已知限制

* **iOS 与模式**：上游仅在 iOS 26 及以上版本测试；暂不支持 CarPlay Ultra。
* **信息同步**：车机 GPS 尚未回传至 iPhone；导航指引（HUD）与「正在播放」元数据已通过 `carplay-rcs` / `catplay_csm` 实现基础桥接，但完整度仍受限于 CarPlay 与车机端差异。
* **频繁插拔重连**：反复插拔盒子可能导致 iOS 忽略连接请求，此时需在 iPhone 上手动断开盒子 Wi-Fi 并关闭「自动加入」。
* **本田车机 HUD**：使用 CarLife 输出时，导航结束后仪表 HUD 可能会等最后一句语音播报完毕才消失。

## 致谢

* CatPlay 与 Carplay2Air 由 [catplay-labs 及贡献者](https://github.com/catplay-labs/catplay) 开发（本分支基于 `f348f3d`）。
* P2L 依赖的 [OpenLife](https://github.com/kuailezhiyuan/openlife-rs)（当前锁定 `1dbe6a2`）衍生自 [`0x5e/cp2cl`](https://github.com/0x5e/cp2cl)。
* 各组件来源与许可证详见 [来源与署名](Carlife/README.zh-CN.md#来源与署名)。
* Based on [LIVI](https://github.com/f-io/LIVI) by Lasse Heitgres.
