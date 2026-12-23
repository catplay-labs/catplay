<img src="./c2a/catplay_c2a/assets/logo_hires.png" alt="CatPlay" width="300">

English · [简体中文](README.zh-CN.md)

# CatPlay (CarLife / LY2872 & LY8952 Fork)

[CatPlay](https://github.com/catplay-labs/catplay) implements both the transmitter and receiver sides of CarPlay in Rust, supporting wired USB as well as wireless Wi-Fi and Bluetooth connections. It provides its own AirPlay, HomeKit, MFi, and iAP2 protocol stacks for embedded Linux without relying on a proprietary CarPlay SDK. Its bundled **Carplay2Air** application runs on low-cost adapters with an Apple MFi chip using custom Yocto-based firmware to add wireless CarPlay to cars that only support wired CarPlay.

This fork builds on upstream [CatPlay `v0.40.0` (`bcbc40e`)](https://github.com/catplay-labs/catplay/commit/bcbc40e1d76dd493d4c9472a28f20911f4b95c46), inheriting upstream's pure-Rust HomeKit cryptography, UI rendering/H.264 intra encoding, and audio codecs. It keeps compile-time output selection (`output-carplay` and `output-carlife` are mutually exclusive; only the CarLife output has been verified on hardware in this fork) and focuses on two additions:
1. Porting to the **LY2872** (RTL8733BS) and **LY8952** (AIC8800D80) Allwinner V851S reference boards (64 MiB RAM + 16 MiB SPI NOR), complete with a Yocto firmware layer (upstream U-Boot SPL and mainline Linux), DMA-backed dual-color status LED feedback, and a built-in web console for device/hotspot management, configuration, and diagnostic log export.
2. Implementing **CarPlay-to-CarLife (P2L)** in `Carlife/app` on top of the Rust CarLife library **[OpenLife (`openlife-rs`)](https://github.com/kuailezhiyuan/openlife-rs)** (see the [CarLife application guide](Carlife/README.md)), enabling wireless CarPlay on head units that only support wired Baidu CarLife.

## Why Rewrite This Firmware?

Most budget wireless adapters share the same off-the-shelf reference hardware (single-cable USB power + data, integrated Wi-Fi/Bluetooth, and an MFi chip). The hardware itself is capable enough, but **stock proprietary firmware delivers a poor experience**:

* **Poor performance and overheating**: On a single-core, memory-constrained SoC, bloated stock software runs hot over long drives, causing UI stutter and A/V frame drops.
* **Unreliable connections**: Cold-boot handshake failures, freezes after head-unit sleep/wake cycles, and audio stuttering during navigation prompts are common.
* **Incomplete features with no way to debug**: Generic factory firmware makes heavy compromises across car models. When music fails to resume after a call, steering-wheel keys misbehave, or cluster HUD navigation stops updating, closed-source binaries leave no way to diagnose or tailor behavior for a specific head unit.

The goal here is straightforward: **keep the inexpensive commodity hardware and replace the entire stock software stack**. The bridge is written in Rust and uses the following components.
* **Wireless CarPlay side (CatPlay)**: Reuses upstream CatPlay's wireless receiver for Bluetooth, MFi, HomeKit, iAP2, AirPlay, and RTP, with fork refinements such as timestamp-bounded RTP packet-loss concealment.
* **P2L bridge (`Carlife/app`)** invites the iPhone once the head unit supplies its display parameters and ends the CarPlay session on disconnect.
  * Video passes through as 1280×720 H.264 with missing SPS/PPS added to keyframes as needed. Only the local connection screen needs encoding.
  * Audio is decoded once and sent as CarLife PCM. Navigation prompts use variable-length packets. The bridge forwards call state to OpenLife so the voice channel can recover after hangup. See the [audio and connection guide](Carlife/README.md).
  * Touch, media keys and rotary controls map to CarPlay HID input. The bridge also forwards navigation guidance and media metadata to the car.
* **Wired CarLife side (OpenLife)**: Handles the CarLife session, transport, and head-unit-specific quirks.

## About OpenLife

[OpenLife (`openlife-rs`)](https://github.com/kuailezhiyuan/openlife-rs) is an unofficial, open-source Rust CarLife protocol library (not affiliated with Baidu; derived from [`0x5e/cp2cl`](https://github.com/0x5e/cp2cl) and licensed under `GPL-3.0-or-later`). It is decoupled from CarPlay and structured as a multi-crate workspace (`openlife-proto`, `openlife-md`, `openlife-profiles`, `openlife-usb`, `openlife-tcp`, `openlife-trace`, and the separate `openlife-hu` head-unit implementation):

* **Multiple transports**: Supports Linux FunctionFS, Linux `/dev/usb_accessory` (USB AOA), 7-port TCP (useful for desktop mock head-unit testing), and arbitrary duplex byte streams. This fork's P2L app uses `/dev/usb_accessory` and TCP listen modes.
* **Mobile device (MD) protocol**: Manages CarLife handshake and authentication (v2 MD5 challenge and optional RSA signing), keepalives, and control, video, media (`MEDIA`), navigation prompt (`TTS`), microphone (`VR`), touch/key input, subscription, and vehicle data channels.
* **Decoupled head-unit profiles (`openlife-profiles`)**: Selects per-head-unit behavior by the reported channel ID, separating quirks—such as fixed resolution, pause keepalives, foreground video recovery, frame-size limits, video queue/IDR recovery, stale media PCM expiry, duplicate touch-down filtering, Siri half-duplex handoff, and HUD throttling/road-name formatting—from the core state machine.

## Supported Hardware, Verified Environment & Quick Start

This fork's Yocto firmware and recovery tools support two V851S SPI NOR reference boards, and on-vehicle testing so far covers `LY2872` on an 11th-gen Honda Civic:

* **Supported adapter boards** (both Allwinner V851S / 64 MiB RAM / 16 MiB SPI NOR / Apple MFi chip):
  * **`LY2872`**: RTL8733BS Wi-Fi/Bluetooth combo (MFi v2) — verified on hardware and road-tested.
  * **`LY8952`**: AIC8800D80 Wi-Fi/Bluetooth combo (MFi v3) — flashed and boot-tested on hardware, including USB, Wi-Fi access point and Bluetooth startup.
* **Status LED**: Both boards use the onboard SPI LED (with DMA-backed transfers for smooth animation during boot) to show connection state—steady purple while waiting for the head unit, breathing cyan-blue once the head unit is ready and waiting for an iPhone, off while projecting, and dim amber during reboot.
* **Road-tested vehicle**: 11th-gen Dongfeng Honda Civic (**Honda CONNECT 3.0**)
  * **Head unit**: 9-inch center display + 10.2-inch digital instrument cluster; factory wired Baidu CarLife (USB AOA) only
  * **CarLife channel ID**: `20772104` (built-in profile in `openlife-profiles`)
  * *Note: Other Honda models running the same generation of Honda CONNECT 3.0 should behave similarly, though they have not been road-tested.*
* **Firmware & usage**: Follow the [platform guide](Carlife/platform/README.md) to build, recover, and flash a Yocto image. For application configuration, the web console (`http://192.168.50.2/`, including device name and Wi-Fi hotspot password management), and host tests, see the [CarLife application guide](Carlife/README.md).

> **Note**: Adapters sold under the same product name may ship with different PCBs. Although `LY2872` (SPI NOR + RTL8733BS), `LY8952` (SPI NOR + AIC8800D80), and upstream `V851S3` (NAND + AIC8800D80) share the V851S SoC, their firmware images are **not** interchangeable—always verify your board and flash type before flashing. For other boards or prebuilt wired-CarPlay firmware, refer directly to the [upstream repository](https://github.com/catplay-labs/catplay).

## Known Limitations

* **iOS & modes**: Upstream has only been tested on iOS 26 and later; CarPlay Ultra is not supported.
* **Metadata & GPS sync**: Head-unit GPS is not yet forwarded back to the iPhone. Navigation guidance (HUD) and Now Playing metadata have basic bridging via `carplay-rcs` / `catplay_csm`, though coverage remains incomplete across CarPlay and head-unit variations.
* **Frequent reconnects**: Repeatedly unplugging and replugging the adapter can cause iOS to ignore CarPlay connection prompts. If this happens, manually disconnect from the adapter's Wi-Fi network on the iPhone and disable **Auto-Join**.
* **Honda cluster HUD**: Over CarLife, the instrument-cluster HUD may remain visible after navigation ends until the final voice prompt finishes playing.

## Acknowledgments

* CatPlay and Carplay2Air are developed by [catplay-labs and contributors](https://github.com/catplay-labs/catplay) (this fork is based on `v0.40.0` / `bcbc40e`).
* [OpenLife](https://github.com/kuailezhiyuan/openlife-rs) (pinned at `235f91c` in P2L) is derived from [`0x5e/cp2cl`](https://github.com/0x5e/cp2cl).
* See [Sources and notices](Carlife/README.md#sources-and-notices) for component provenance and licenses.
* Based on [LIVI](https://github.com/f-io/LIVI) by Lasse Heitgres.
