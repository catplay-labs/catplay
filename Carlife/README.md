# CarPlay to CarLife (P2L)

[CatPlay](../README.md) · English · [简体中文](README.zh-CN.md) · [Platform guide](platform/README.md)

P2L connects an iPhone running wireless CarPlay to a head unit that accepts wired Baidu CarLife. The adapter acts as a CarPlay receiver for the phone and a CarLife mobile device for the car.

The supported boards are **LY2872** (Allwinner V851S, RTL8733BS, 64 MiB RAM, 16 MiB SPI NOR, MFi v2) and **LY8952** (Allwinner V851S, AIC8800D80, 64 MiB RAM, 16 MiB SPI NOR, MFi v3). The upstream V851S3 NAND firmware targets different hardware and is not interchangeable. For a bootable system, follow the [platform guide](platform/README.md). The Yocto target `p2l-carlife-image` includes the application, while `p2l-base-image` omits it. FEL recovery boots a separate `p2l-recovery-image` in RAM.

If you use a remote MFi server, upgrade it alongside the client. This fork queries the hardware protocol version with command `0x03`, which the server at upstream `v0.40.0` (`bcbc40e`) rejects. A local I²C MFi chip needs no remote server.

## Build the application

Use Linux, a current Rust toolchain with edition 2024 support, a C/C++ toolchain, and `pkg-config`. Install the target development libraries for **D-Bus** and **libusb 1.0**.

Since upstream `v0.40.0` and P2L's switch to `catplay_opus`, neither `output-carlife` nor `output-carplay` requires system `libopus`, `x264`, `libjpeg-turbo`, `libyuv`, or `OpenSSL`:
- UI image decoding, YUV conversion, and connection-screen H.264 intra encoding run in pure Rust (`catplay_jpeg`, `catplay_yuv`, `catplay_intra`), as does HomeKit cryptography (`catplay_hap`).
- P2L uses pure-Rust `catplay_opus` for Opus and bundled `fdk-aac` (compiled with the C/C++ toolchain) for AAC.
- The default CarPlay build uses pure-Rust AAC/Opus, `alac`, and bundled `jemalloc`.
- [Dockerfile.ci](../Dockerfile.ci) retains upstream's broader CI environment for reference and optional C-backend tests.

Run this command from the repository root to build P2L with the connection screen:

```sh
cargo build --locked -p catplay_c2a --no-default-features --features output-carlife,ui
```

To build the original CarPlay transmitter, use the default command:

```sh
cargo build --locked -p catplay_c2a
```

The [default features](../c2a/catplay_c2a/Cargo.toml) include `output-carplay`, `ui`, and `jemalloc`. The [build script](../c2a/catplay_c2a/build.rs) requires exactly one of `output-carplay` or `output-carlife`; there is no runtime switch. For cross-compilation, provide target-architecture libraries for D-Bus and libusb, or add `static-native` (`output-carlife,ui,static-native`) to build bundled D-Bus and libusb from source. The [Yocto recipe](platform/yocto/meta-p2l/recipes-apps/catplay-p2l/catplay-p2l_git.bb) uses the regular P2L features.

## How the bridge works

[CatPlay's wireless receiver](../catplay_carplay_rx_gadget/) handles the iPhone connection using upstream Bluetooth, MFi, HomeKit, iAP2, AirPlay, and RTP code. [P2L](app/src/prod_gadget.rs) starts that receiver and an [OpenLife session](app/src/carlife_output/) instead of the CarPlay USB transmitter. Each phone has a [control adapter](app/src/proxy_rpc/tx_adapter.rs) for setup, mode changes, and teardown. Once opened, media streams bypass the control queue.

P2L keeps the wireless CarPlay side aligned with the head-unit lifecycle: wireless CarPlay invites stay blocked until the CarLife head unit completes handshake and display negotiation. When the head unit disconnects, P2L closes the current CarPlay RTSP session, unregisters pending Bluetooth pairing requests, and clears stale media, metadata, and input state so the next connection starts cleanly.

| Path | Processing |
| --- | --- |
| Video to the car | P2L advertises 1280 × 720 and forwards the phone's H.264 stream without transcoding. The [video adapter](app/src/proxy_rpc/avc.rs) prepends missing SPS/PPS headers to keyframes when needed. CatPlay's UI renderer and pure-Rust H.264 intra encoder (`catplay_intra`) generate the local connection screen. |
| Audio to the car | CatPlay decodes AAC (`fdk-aac`) or Opus (`catplay_opus`) once, with RTP packet-loss concealment bounded to the actual timestamp gap. [carlife-audio](carlife-audio/) converts and frames PCM for CarLife: 48 kHz stereo 4096-byte packets on CH3 media, 20 ms mono packets on CH4 voice / CH5 VR, and variable-length CH4 packets for ordinary navigation prompts. Each resampled block goes out immediately. Only payloads over 10,240 bytes are split at any sample rate. Short packets need no padding. PTS advances with the cumulative output sample count. The [audio arbiter](app/src/audio/audio_arbiter.rs) coordinates calls (forwarding CarPlay phone-call state to OpenLife `PhoneState` for voice/VR recovery), Siri, prompts, and microphone capture. |
| Input from the car | OpenLife handles the CarLife protocol, vehicle profiles, and input filtering. The [input bridge](app/src/proxy_rpc/car_to_iphone.rs) maps touch, media keys, and rotary controls to CarPlay HID reports. Microphone audio travels back through the audio adapter. |

System services initialize the radio and manage BlueZ, D-Bus, the Wi-Fi access point, DHCP, ADB, and the USB gadget. With USB selected, the app opens `/dev/usb_accessory` and waits for Android Open Accessory (AOA) mode. OpenLife handles session negotiation and protocol keepalives; once a session is connected and video initialization supplies the display parameters, P2L can invite the iPhone before `VIDEO_START`.

On **LY2872** and **LY8952**, the onboard SPI status LED (`/dev/p2l-led`, driven with DMA-backed SPI transfers to keep animations smooth under boot CPU load) reflects connection state:
- **Purple fades in and stays on**: powered on and waiting for the CarLife head unit.
- **Ice blue pulses every three seconds**: head unit ready, waiting for an iPhone to connect.
- **Fades off**: CarPlay projection active.
- **Dim amber**: system rebooting.

## Configure the adapter

1. **Set the active network and hardware.** The system generates `/etc/catplay/catplay.conf` alongside the access point configuration. A valid `c2a.toml` in the working directory takes precedence. For a RAM test, copy the [LY2872 example](config/c2a.ly2872.toml) as `c2a.toml`, replace the placeholder password, and match the system's interface, SSID, and channel. Both LY2872 and LY8952 use `hci0`, `wlan0`, and an MFi chip on I²C bus 3 at `0x10`.
2. **Choose where to store settings.** P2L looks for `carlife.toml` under the initial CatPlay `persist_dir`. Set `CARLIFE_CONFIG` to use a different file path. P2L creates the file if it is missing. The system image uses `/persist/p2l`. The RAM example uses `/tmp/p2l`, so its application settings and pairing cache disappear at reboot.
3. **Tune CarLife.** See the [example settings](device-config/config.example.toml) for audio latency, buffers, the head unit's Bluetooth address, and transport. Restart the application when the configuration API returns `requires_restart: true`.

| Setting | Behavior |
| --- | --- |
| `carlife_transport` | `"usb"` by default. For a desktop TCP peer, select `"tcp_listen"`. Seven channel ports listen on `carlife_tcp_bind` (default `127.0.0.1`) without the AOA outer frame. |
| `telephony_mode` | `"auto"` (default, unverified on a vehicle) selects the mode from the head-unit profile (currently `"downlink_only"` for both generic and Honda `20772104`). Explicit modes remain: `"downlink_only"` plays calls on CH4; `"duplex_ch3_ch5"` and `"duplex_ch4_ch5"` play calls on CH3 or CH4 and capture the microphone on CH5; `"duplex_ch5"` plays on CH5 VR while capturing on CH5 MIC (unverified on a vehicle); `"muted"` disables call audio. Saving `telephony_mode` takes effect on the next call and stays fixed during an active call; Siri and other settings still require a restart. The web console shows the effective telephony mode and its automatic/manual source. |
| `siri_reply_channel` | `"auto"` (default) follows the head-unit profile. The generic profile uses half-duplex CH4 TTS. When the head unit reports Honda channel `20772104`, the profile switches to half-duplex CH5 VR. Saved manual selections are preserved. `"ch5"` captures on CH5 MIC first, then replies on CH5 VR. `"ch4"` captures on CH5 MIC first, then replies on CH4 TTS. `"ch5_duplex"` keeps CH5 MIC capture active during CH5 VR replies when the phone requests recording and the head unit supports it (unverified on a vehicle). |
| `playback.max_video_fps` | 15–30 frames per second, default 30. |

### Web console

Join the adapter's Wi-Fi and open `http://192.168.50.2/` (or over USB ADB, run `adb -s <serial> forward tcp:8080 tcp:80` and open `http://127.0.0.1:8080/`). The [system web service](system-web/) serves the pages and forwards CarLife API requests to [the application's Unix socket](device-web/) at `/run/p2l/carlife-web.sock`.

- `/system/` controls the application through `p2l-app`, manages software reboot and resets, and configures system identity:
  - **Device name** (default `LynxAir-XXXX`, 1–32 printable ASCII characters, not all spaces): shared across Wi-Fi, Bluetooth, and the connection screen; applied at the next system boot.
  - **Wi-Fi hotspot password** (8–63 printable ASCII characters, not all spaces; never displayed back on the page): leaves the current connection active and takes effect at the next system boot. Resetting CarLife settings preserves the hotspot password; factory reset restores the firmware default password.
- `/carlife/` shows session status, settings, handshake sample export, and hardware tests. The active Wi-Fi configuration comes from CatPlay's system snapshot. If `network_requires_system_apply` is true, saved values differ from that snapshot; restarting the application alone leaves the access point unchanged.
- `/system/diagnostics/` provides logs and diagnostic downloads even when the application is stopped. Collect RAM logs before powering off.

The optional `openlife-trace` library handles protocol tracing independently of the MD session. Start detailed collection at `/system/diagnostics/` and **download the bundle before stopping**. In `carlife-diagnostics.json`, `log.text` contains Chinese summaries and `protocol.text` contains size-limited control payloads in hex. Stopping or reaching the time limit clears both buffers. Audio and video streams are not saved.

Download the handshake sample separately at `/carlife/`. Both downloads can contain unredacted identifiers, authentication data, or location. Keep them private.

Park, pause music, and lower the volume before using the hardware tests on `/carlife/`. Speak continuously while listening for the 3-second 1 kHz tone. **CH3 media** pairs CH3 playback with CH5 capture. Packet counts, bytes, and RMS describe microphone input only. Listen to verify speaker output. This test has not yet been verified in a vehicle.

## Tests

Run these commands from the repository root. Add `--offline` to Cargo commands once the locked dependencies are cached.

Run these focused tests for navigation packet sizing and RTP loss concealment.

```sh
cargo test --locked -p lycarplay_carlife_audio --test writer navi_
cargo test --locked -p catplay_carplay --lib concealment_stops_at_the_next_rtp_timestamp
```

These commands test audio, settings, web services, RCS, and MFi:

```sh
cargo test --locked -p lycarplay_carlife_audio -p lycarplay_config \
  -p lycarplay_web -p catplay_system_web -p catplay_rcs --lib --tests
cargo test --locked -p catplay_mfi --features local --lib
```

The Linux application tests store temporary session data under `/tmp` and require tmpfs there. For Docker, add `--tmpfs /tmp:exec,mode=1777` to `docker run`. Run the application and shared receiver tests with the following commands.

```sh
cargo test --locked -p catplay_carlife_app --lib --tests
cargo test --locked -p catplay_carplay --lib --test rcs_stream_desc
cargo test --locked -p catplay_iap2_client --lib
cargo test --locked -p catplay_hap --lib storage_file
cargo test --locked -p catplay_bonjour --lib raw::mdns_announcer::tests
```

The [desktop head-unit tests](tools/carlife-host/README.md) and web console tests use Python 3 and Node.js. They do not open USB devices:

```sh
python3 -m unittest discover -s Carlife/tools/carlife-host/tests -v
node --test Carlife/system-web/tests/frontend/console.test.cjs
```

Queue counts and successful USB writes show how far data traveled through the adapter. Check video, audible playback, Siri, calls, head-up display, and sustained operation on the intended phone and head unit. This fork has not verified the original CarPlay output on hardware.

## Sources and notices

- [CatPlay `v0.40.0` (`bcbc40e`)](https://github.com/catplay-labs/catplay/commit/bcbc40e1d76dd493d4c9472a28f20911f4b95c46) is the upstream base of [this fork](https://github.com/kuailezhiyuan/catplay). The [application manifest](app/Cargo.toml) pins [OpenLife `235f91c`](https://github.com/kuailezhiyuan/openlife-rs/commit/235f91c268b4d914ab12bc5a04d814166cf2cadc) for CarLife sessions, profiles, tracing, USB, and TCP.
- [Notices](provenance/NOTICE), [historical source revisions](provenance/source-revisions.json), and [protocol references](provenance/protocol-upstreams.json) document earlier imports and adaptations.
- [RCS and CSM credits](carplay-rcs/NOTICE.md) cover DiPlay and xcertplay. The [connection font notice](app/assets/NOTICE) identifies the Noto Sans CJK SC subset and its [license](app/assets/OFL.txt).

Based on LIVI by Lasse Heitgres (https://github.com/f-io/LIVI)
