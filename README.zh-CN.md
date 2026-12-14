<img src="./c2a/catplay_c2a/assets/logo_hires.png" alt="CatPlay" width="300">

# CatPlay

[English](README.md) · 简体中文

[CatPlay](https://github.com/catplay-labs/catplay) 用 Rust 实现了 CarPlay 的发送端和接收端，支持 USB 有线连接和 Wi-Fi、蓝牙无线连接。它自行实现了 AirPlay、HomeKit、MFi 和 iAP2，可在嵌入式 Linux 上运行，无需 CarPlay SDK。

上游作者使用 Carlinkit 转接盒时经常遇到稳定性问题，因此开发了 CatPlay。项目自带的 **Carplay2Air** 能让 iPhone 以无线方式连接只支持有线 CarPlay 的车机。CatPlay 运行在带 Apple MFi 芯片的转接盒上，配套固件基于 Yocto 定制。

## 根据车机选择输出协议

[本 fork](https://github.com/kuailezhiyuan/catplay) 基于 [CatPlay `f348f3d`](https://github.com/catplay-labs/catplay/commit/f348f3d1ef6976896cff1c09c80de96c2dcc1cbb)。两个版本都从 iPhone 接收无线 CarPlay，构建时根据车机 USB 接口支持的协议选择输出。

| 车机支持的协议 | 构建选项 | 适用范围 |
| --- | --- | --- |
| 有线 CarPlay | `output-carplay`（默认） | 沿用 CatPlay 原有发送端。本 fork 尚未在实机上验证这条路径。 |
| 百度有线 CarLife | `output-carlife`（P2L） | 在 LY2872 上将 CarPlay 转为 CarLife。兼容性取决于具体车机。 |

在 Linux 上安装[构建依赖](Carlife/README.zh-CN.md#构建应用)，然后在仓库根目录**任选一条**命令执行。

```sh
# 有线 CarPlay
cargo build --locked -p catplay_c2a

# 有线 CarLife（P2L）
cargo build --locked -p catplay_c2a --no-default-features --features output-carlife,ui
```

两条命令都生成 `target/debug/catplay_c2a`，后一次构建会覆盖前一次的结果。每次编译只能选择一种输出协议。这个可执行文件还需要配套系统才能在转接盒上运行。

- [CarLife 应用指南](Carlife/README.zh-CN.md)介绍音视频处理、配置、网页控制台和测试。
- [LY2872 平台指南](Carlife/platform/README.zh-CN.md)介绍采用全志 V851S、RTL8733BS、64 MiB 内存和 16 MiB NOR 的板型。选择镜像前请先核对硬件。LY8952 目前仅支持离线开发。

## 上游固件与兼容性

以下表格和限制来自[上游 `f348f3d` 的 README](https://github.com/catplay-labs/catplay/blob/f348f3d1ef6976896cff1c09c80de96c2dcc1cbb/README.md)，仅描述 **CarPlay 输出**。下载链接指向上游发布的固件。LY2872 的 P2L 镜像请参阅上方的平台指南。

### 转接盒固件

上游主要适配搭载君正 X1600EN 和 AIC8800D80 的 Carlinkit Mini Ultra。同名产品可能采用不同主板，请根据对应指南核对 SoC、无线芯片和厂商标识。

| 状态 | 商品名 | SoC | 无线芯片 | 厂商标识 | 固件包 | 指南 |
| --- | --- | --- | --- | --- | --- | --- |
| ✅ 稳定 | Carlinkit Mini Ultra 1<br>Wooboobox M5<br>Wooboobox M6<br>Wooboobox M11 | Ingenic X1600 | AIC8800D80 | AX1800M | [x1600-aic8800d80.7z](https://github.com/catplay-labs/catplay/releases/latest/download/x1600-aic8800d80.7z) | [Carlinkit Mini Ultra.md](https://github.com/catplay-labs/catplay-firmware/blob/master/docs/Carlinkit%20Mini%20Ultra.md) |
| ✅ 稳定 | Carlinkit Mini Ultra 1<br>Wooboobox B12<br>EKIY EC03 | Allwinner V821B | RTL8733BS | ly5190<br>ly5166<br>ly5101 | [v821b-rtl8733bs.7z](https://github.com/catplay-labs/catplay/releases/latest/download/v821b-rtl8733bs.7z) | [V821.md](https://github.com/catplay-labs/catplay-firmware/blob/master/docs/V821.md) |
| ✅ 测试 | Wooboobox T2 | Allwinner V851S | AIC8800D80 | V851S3 | [v851s3-aic8800d80.7z](https://github.com/catplay-labs/catplay/releases/latest/download/v851s3-aic8800d80.7z) | [V851S.md](https://github.com/catplay-labs/catplay-firmware/blob/master/docs/V851S.md) |
| ✅ 测试 | Carlinkit Mini Ultra 6 | Allwinner V553 | AIC8800D80 | V553 | [v553-aic8800d80.7z](https://github.com/catplay-labs/catplay/releases/latest/download/v553-aic8800d80.7z) | [V851S.md](https://github.com/catplay-labs/catplay-firmware/blob/master/docs/V851S.md) |
| ✅ 测试 | Carlinkit Mini Ultra 3<br>Carlinkit CCPA-C2Air | Allwinner V821B | AIC8800D80 | - | [v821b-aic8800d80.7z](https://github.com/catplay-labs/catplay/releases/latest/download/v821b-aic8800d80.7z) | [V821.md](https://github.com/catplay-labs/catplay-firmware/blob/master/docs/V821.md) |
| ✅ 测试 | Carlinkit Mini Ultra 1 | Anyka AN3918AV130 | AIC8800D80 | AK3918AN | [ak3918av130-aic8800d80.7z](https://github.com/catplay-labs/catplay/releases/latest/download/ak3918av130-aic8800d80.7z) | [Anyka.md](https://github.com/catplay-labs/catplay-firmware/blob/master/docs/Anyka.md) |
| ⏳ 计划移植 | Carlinkit 3.0/4.0/5.0 | IMX6ULL | - | - | - | - |
| ⏳ 计划移植 | Carlinkit CCPA-C2Air | Axera AX520 | AIC8800D80 | - | - | - |

### 车型与车机

部分车机可能无法识别转接盒。下表为上游记录的兼容性结果。

| 车型 | 车机 | 操作系统 | 兼容 | 已知问题 | CarPlay SDK |
| --- | --- | --- | --- | --- | --- |
| Mercedes W213 | NTG5.5 | Windows Embedded (?) | 是 | 无 | 280.33.12.1 |
| Mercedes 2018-2020 | MBUX 1 NTG 6.0 | Linux 3.18 | 是\* | 无 | 320.17.3 |
| SEAT Leon 5F (2019) | TechniSat MIB2/MST2 | QNX | 是 | 无 | 210.81 |
| Audi/Porsche 约 2020 年 | HARMAN MIB2/MHI2 | QNX | 是 | 无 | 210.81 |
| Mazda 3 | Desay SV | 未知 | 是 | 无 | 320.17.6 |
| Peugeot 208 II (2023) | Continental NAC W4 | Linux | 是\* | 无 | 未知 |
| Peugeot 2018-2019 | Continental NAC W3 | Linux | 是\* | 无 | 未知 |
| Hyundai Solaris | Hyundai Mobis (Telechips TCC802x) | Linux | 是 | 无 | 320.17.3 |

\* 可能仅适用于君正平台。

### iOS 与已知限制

- 上游只测试过 iOS 26 及以上版本。暂不支持 CarPlay Ultra。
- GPS 和「正在播放」信息的同步功能尚不完整。
- 反复插拔转接盒可能导致 iOS 忽略所有 CarPlay 连接邀请。遇到这种情况，请在 iPhone 上手动断开转接盒的 Wi-Fi。打开该网络的「自动加入」也可能触发同一问题，建议保持关闭。

## 致谢

CatPlay 和 Carplay2Air 由 [catplay-labs 及贡献者](https://github.com/catplay-labs/catplay)开发。P2L 使用 [OpenLife `1dbe6a2`](https://github.com/kuailezhiyuan/openlife-rs/commit/1dbe6a2d36ae51b300a1896abe36e8ae891b4285)。各组件的来源和许可证见[来源与署名](Carlife/README.zh-CN.md#来源与署名)。

Based on LIVI by Lasse Heitgres (https://github.com/f-io/LIVI)
