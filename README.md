<img src="./c2a/catplay_c2a/assets/logo_hires.png" alt="CatPlay" width="300">

English · [简体中文](README.zh-CN.md)

# CatPlay (CarLife / LY2872 Fork)

[CatPlay](https://github.com/catplay-labs/catplay) implements both the transmitter and receiver sides of CarPlay in Rust, supporting wired USB as well as wireless Wi-Fi and Bluetooth connections. It provides its own AirPlay, HomeKit, MFi, and iAP2 protocol stacks for embedded Linux without relying on a proprietary CarPlay SDK. Its bundled **Carplay2Air** application runs on low-cost adapters with an Apple MFi chip using custom Yocto-based firmware to add wireless CarPlay to cars that only support wired CarPlay.

This fork builds on upstream [CatPlay `f348f3d`](https://github.com/catplay-labs/catplay/commit/f348f3d1ef6976896cff1c09c80de96c2dcc1cbb). It keeps compile-time output selection (`output-carplay` and `output-carlife` are mutually exclusive; only the CarLife output has been verified on hardware in this fork) and focuses on two additions:
1. Porting to the **LY2872** reference board (Allwinner V851S + RTL8733BS + 64 MiB RAM + 16 MiB SPI NOR), complete with a Yocto firmware layer and a built-in web console for device management, configuration, and diagnostic log export.
2. Implementing **CarPlay-to-CarLife (P2L)** in `Carlife/app` on top of the Rust CarLife library **[OpenLife (`openlife-rs`)](https://github.com/kuailezhiyuan/openlife-rs)** (see the [CarLife application guide](Carlife/README.md)), enabling wireless CarPlay on head units that only support wired Baidu CarLife.

## Why Rewrite This Firmware?

Most budget wireless adapters share the same off-the-shelf reference hardware (single-cable USB power + data, integrated Wi-Fi/Bluetooth, and an MFi chip). The hardware itself is capable enough, but **stock proprietary firmware delivers a poor experience**:

* **Poor performance and overheating**: On a single-core, memory-constrained SoC, bloated stock software runs hot over long drives, causing UI stutter and A/V frame drops.
* **Unreliable connections**: Cold-boot handshake failures, freezes after head-unit sleep/wake cycles, and audio stuttering during navigation prompts are common.
* **Incomplete features with no way to debug**: Generic factory firmware makes heavy compromises across car models. When music fails to resume after a call, steering-wheel keys misbehave, or cluster HUD navigation stops updating, closed-source binaries leave no way to diagnose or tailor behavior for a specific head unit.

The goal here is straightforward: **keep the inexpensive commodity hardware and replace the entire stock software stack**. The full pipeline is written in Rust and completely open source:
* **Wireless CarPlay side (CatPlay)**: Reuses CatPlay's wireless receiver for Bluetooth, MFi, HomeKit, iAP2, AirPlay, and RTP.
* **P2L bridge (`Carlife/app`)**: Advertises a 1280×720 display to the iPhone and passes H.264 video straight through without re-encoding (injecting missing SPS/PPS on keyframes when needed; only the local connection screen is rendered with `x264`). Audio is decoded once from AAC/Opus into CarLife PCM frames with unified arbitration for calls, Siri, prompts, and the microphone. Touch, media keys, and rotary inputs are translated to CarPlay HID reports, while navigation guidance (HUD) and media metadata are bridged over iAP2.
* **Wired CarLife side (OpenLife)**: Handles the CarLife session, transport, and head-unit-specific quirks.

## About OpenLife

[OpenLife (`openlife-rs`)](https://github.com/kuailezhiyuan/openlife-rs) is an unofficial, open-source Rust CarLife protocol library (not affiliated with Baidu; derived from [`0x5e/cp2cl`](https://github.com/0x5e/cp2cl) and licensed under `GPL-3.0-or-later`). It is decoupled from CarPlay and structured as a multi-crate workspace (`openlife-proto`, `openlife-md`, `openlife-profiles`, `openlife-usb`, `openlife-tcp`, plus a reserved `openlife-hu`):

* **Multiple transports**: Supports Linux FunctionFS, Linux `/dev/usb_accessory` (USB AOA), 7-port TCP (useful for desktop mock head-unit testing), and arbitrary duplex byte streams. This fork's P2L app uses `/dev/usb_accessory` and TCP listen modes.
* **Full MD protocol stack**: Manages CarLife handshake and authentication (v2 MD5 challenge and optional RSA signing), keepalives, and control, video, media (`MEDIA`), navigation prompt (`TTS`), microphone (`VR`), touch/key input, subscription, and vehicle data channels.
* **Decoupled head-unit profiles (`openlife-profiles`)**: Selects per-head-unit behavior by the reported channel ID, separating quirks—such as fixed resolution, pause keepalives, foreground video recovery, frame-size limits, video queue/IDR recovery, stale media PCM expiry, duplicate touch-down filtering, Siri half-duplex handoff, and HUD throttling/road-name formatting—from the core state machine.

## Verified Environment & Quick Start

This fork has only been verified on the following hardware and vehicle so far (`LY8952` currently has offline development tooling only):

* **Adapter board**: `LY2872` (Allwinner V851S / RTL8733BS / 64 MiB RAM / 16 MiB SPI NOR / Apple MFi chip)
* **Test vehicle**: 11th-gen Dongfeng Honda Civic (**Honda CONNECT 3.0**)
  * **Head unit**: 9-inch center display + 10.2-inch digital instrument cluster; factory wired Baidu CarLife (USB AOA) only
  * **CarLife channel ID**: `20772104` (built-in profile in `openlife-profiles`)
  * *Note: Other Honda models running the same generation of Honda CONNECT 3.0 should behave similarly, though they have not been road-tested.*
* **Firmware build**: Built with Yocto—follow the [LY2872 platform guide](Carlife/platform/README.md) to build and flash an image. For application configuration, the web console (`http://192.168.50.2/`), and host tests, see the [CarLife application guide](Carlife/README.md).

> **Note**: Adapters sold under the same product name may ship with different PCBs. Although `LY2872` (SPI NOR + RTL8733BS) and upstream `V851S3` (NAND + AIC8800D80) share the V851S SoC, their firmware images are **not** interchangeable—always verify your hardware before flashing. For other boards or prebuilt wired-CarPlay firmware, refer directly to the [upstream repository](https://github.com/catplay-labs/catplay).

## Known Limitations

* **iOS & modes**: Upstream has only been tested on iOS 26 and later; CarPlay Ultra is not supported.
* **Metadata & GPS sync**: Head-unit GPS is not yet forwarded back to the iPhone. Navigation guidance (HUD) and Now Playing metadata have basic bridging via `carplay-rcs` / `catplay_csm`, though coverage remains incomplete across CarPlay and head-unit variations.
* **Frequent reconnects**: Repeatedly unplugging and replugging the adapter can cause iOS to ignore CarPlay connection prompts. If this happens, manually disconnect from the adapter's Wi-Fi network on the iPhone and disable **Auto-Join**.
* **Honda cluster HUD**: Over CarLife, the instrument-cluster HUD may remain visible after navigation ends until the final voice prompt finishes playing.

## Acknowledgments

* CatPlay and Carplay2Air are developed by [catplay-labs and contributors](https://github.com/catplay-labs/catplay) (this fork is based on `f348f3d`).
* [OpenLife](https://github.com/kuailezhiyuan/openlife-rs) (pinned at `03b2463` in P2L) is derived from [`0x5e/cp2cl`](https://github.com/0x5e/cp2cl).
* See [Sources and notices](Carlife/README.md#sources-and-notices) for component provenance and licenses.
* Based on [LIVI](https://github.com/f-io/LIVI) by Lasse Heitgres.
