<img src="./c2a/catplay_c2a/assets/logo_hires.png" alt="CatPlay" width="300">

# CatPlay

English · [简体中文](README.zh-CN.md)

[CatPlay](https://github.com/catplay-labs/catplay) implements both sides of CarPlay in Rust. It can transmit or receive over USB or Wi-Fi and Bluetooth. Its AirPlay, HomeKit, MFi and iAP2 implementations work with embedded Linux without a CarPlay SDK.

The upstream author started CatPlay after experiencing frequent problems with a Carlinkit adapter. The project's **Carplay2Air** application lets an iPhone use wireless CarPlay with a car that only offers wired CarPlay. CatPlay runs on adapters with an Apple MFi chip and uses custom Yocto-based firmware.

## Choose the output for your car

[This fork](https://github.com/kuailezhiyuan/catplay) builds on [CatPlay `f348f3d`](https://github.com/catplay-labs/catplay/commit/f348f3d1ef6976896cff1c09c80de96c2dcc1cbb). Both builds receive wireless CarPlay from the iPhone. The USB protocol your head unit accepts determines which build you need.

| Head unit | Build | Scope |
| --- | --- | --- |
| Wired CarPlay | `output-carplay` (default) | Original CatPlay transmitter. This fork has not tested it on hardware. |
| Wired Baidu CarLife | `output-carlife` (P2L) | CarPlay to CarLife on LY2872. Compatibility depends on the head unit. |

On Linux, install the [native build dependencies](Carlife/README.md#build-the-application), then run **one** command from the repository root.

```sh
# Wired CarPlay
cargo build --locked -p catplay_c2a

# Wired CarLife (P2L)
cargo build --locked -p catplay_c2a --no-default-features --features output-carlife,ui
```

Both builds write to `target/debug/catplay_c2a`. Building the other version replaces the previous binary. Select exactly one output at compile time. Running on the adapter also requires matching system firmware.

- [CarLife application guide](Carlife/README.md) covers the media path, configuration, web console and tests.
- [LY2872 platform guide](Carlife/platform/README.md) covers the Allwinner V851S board with RTL8733BS, 64 MiB RAM and 16 MiB NOR. Check the board before choosing an image. LY8952 support is limited to offline development.

## Upstream firmware and compatibility

The tables and limitations below come from the [upstream README at `f348f3d`](https://github.com/catplay-labs/catplay/blob/f348f3d1ef6976896cff1c09c80de96c2dcc1cbb/README.md). They describe **CarPlay output**. The download links point to upstream releases. For LY2872 P2L, use the platform guide above.

### Adapter firmware

Upstream's main port targets the Carlinkit Mini Ultra with Ingenic X1600EN and AIC8800D80. Several boards share a product name. Match the SoC, radio and vendor ID against the relevant guide.

| Status | Product name | SoC | Radio | Vendor ID | Bundle | Guide |
| --- | --- | --- | --- | --- | --- | --- |
| ✅ Stable | Carlinkit Mini Ultra 1<br>Wooboobox M5<br>Wooboobox M6<br>Wooboobox M11 | Ingenic X1600 | AIC8800D80 | AX1800M | [x1600-aic8800d80.7z](https://github.com/catplay-labs/catplay/releases/latest/download/x1600-aic8800d80.7z) | [Carlinkit Mini Ultra.md](https://github.com/catplay-labs/catplay-firmware/blob/master/docs/Carlinkit%20Mini%20Ultra.md) |
| ✅ Stable | Carlinkit Mini Ultra 1<br>Wooboobox B12<br>EKIY EC03 | Allwinner V821B | RTL8733BS | ly5190<br>ly5166<br>ly5101 | [v821b-rtl8733bs.7z](https://github.com/catplay-labs/catplay/releases/latest/download/v821b-rtl8733bs.7z) | [V821.md](https://github.com/catplay-labs/catplay-firmware/blob/master/docs/V821.md) |
| ✅ Beta | Wooboobox T2 | Allwinner V851S | AIC8800D80 | V851S3 | [v851s3-aic8800d80.7z](https://github.com/catplay-labs/catplay/releases/latest/download/v851s3-aic8800d80.7z) | [V851S.md](https://github.com/catplay-labs/catplay-firmware/blob/master/docs/V851S.md) |
| ✅ Beta | Carlinkit Mini Ultra 6 | Allwinner V553 | AIC8800D80 | V553 | [v553-aic8800d80.7z](https://github.com/catplay-labs/catplay/releases/latest/download/v553-aic8800d80.7z) | [V851S.md](https://github.com/catplay-labs/catplay-firmware/blob/master/docs/V851S.md) |
| ✅ Beta | Carlinkit Mini Ultra 3<br>Carlinkit CCPA-C2Air | Allwinner V821B | AIC8800D80 | - | [v821b-aic8800d80.7z](https://github.com/catplay-labs/catplay/releases/latest/download/v821b-aic8800d80.7z) | [V821.md](https://github.com/catplay-labs/catplay-firmware/blob/master/docs/V821.md) |
| ✅ Beta | Carlinkit Mini Ultra 1 | Anyka AN3918AV130 | AIC8800D80 | AK3918AN | [ak3918av130-aic8800d80.7z](https://github.com/catplay-labs/catplay/releases/latest/download/ak3918av130-aic8800d80.7z) | [Anyka.md](https://github.com/catplay-labs/catplay-firmware/blob/master/docs/Anyka.md) |
| ⏳ Port in queue | Carlinkit 3.0/4.0/5.0 | IMX6ULL | - | - | - | - |
| ⏳ Port in queue | Carlinkit CCPA-C2Air | Axera AX520 | AIC8800D80 | - | - | - |

### Cars and head units

Some head units may fail to detect the adapter. Upstream reports the following results.

| Car | HU | OS | Compatible | Issues | CarPlay SDK |
| --- | --- | --- | --- | --- | --- |
| Mercedes W213 | NTG5.5 | Windows Embedded (?) | Yes | None | 280.33.12.1 |
| Mercedes 2018-2020 | MBUX 1 NTG 6.0 | Linux 3.18 | Yes\* | None | 320.17.3 |
| SEAT Leon 5F (2019) | TechniSat MIB2/MST2 | QNX | Yes | None | 210.81 |
| Audi/Porsche ~2020 era | HARMAN MIB2/MHI2 | QNX | Yes | None | 210.81 |
| Mazda 3 | Desay SV | Unknown | Yes | None | 320.17.6 |
| Peugeot 208 II (2023) | Continental NAC W4 | Linux | Yes\* | None | Unknown |
| Peugeot 2018-2019 | Continental NAC W3 | Linux | Yes\* | None | Unknown |
| Hyundai Solaris | Hyundai Mobis (Telechips TCC802x) | Linux | Yes | None | 320.17.3 |

\* Compatibility may be limited to the Ingenic port.

### iOS and known limitations

- Upstream tested iOS 26 and later only. CarPlay Ultra is unsupported.
- GPS and Now Playing synchronization are incomplete.
- Repeatedly unplugging and reconnecting the adapter can cause iOS to ignore all CarPlay invitations. Manually disconnect the adapter's Wi-Fi network on the iPhone to recover. Leave Auto-Join off for that network, as it can trigger the same issue.

## Credits

CatPlay and Carplay2Air are the work of [catplay-labs and contributors](https://github.com/catplay-labs/catplay). P2L uses [OpenLife `1dbe6a2`](https://github.com/kuailezhiyuan/openlife-rs/commit/1dbe6a2d36ae51b300a1896abe36e8ae891b4285). See [sources and notices](Carlife/README.md#sources-and-notices) for component credits and licenses.

Based on LIVI by Lasse Heitgres (https://github.com/f-io/LIVI)
