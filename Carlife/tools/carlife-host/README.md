# Mac CarLife HU

[hu.py](hu.py) is the desktop USB CarLife 2.0 head-unit simulator for the
CarPlay → box PCM → CarLife → USB AOA path. It uses real CarLife binary framing
throughout (it does not speak the `tcp_listen` TCP mode) and carries control
commands only on its local Unix socket.

The device-owning operator prepares the system USB gadget and chooses any
hardware command. This host never runs ADB, manages the device network, or opens
a physical microphone.

## Dependencies and offline checks

Minimum runtime is Python 3.9+ and `libusb-1.0` (auto-searched in standard
Homebrew and Linux library paths, or passed via `--libusb`). Live playback in
`run` (without `--no-player`) also needs `ffplay` from FFmpeg for video and, by
default (`--audio-backend portaudio`), `sounddevice==0.5.6` from
[requirements.txt](requirements.txt). No dependency installer or USB operation
runs implicitly.

```sh
python3 Carlife/tools/carlife-host/hu.py prepare-only
python3 -m unittest discover -s Carlife/tools/carlife-host/tests -v
```

Both commands work without opening USB or installing `sounddevice`. Tests use
fake `libusb` descriptors, memory streams, Unix sockets, `socketpair`, a fake
PortAudio driver, and a generated H.264 fixture. If `ffmpeg` is installed, the
optional check decodes that fixture to `framemd5`; it opens no player, screen,
microphone, or audio device.

## Global options and USB baseline

Global options must be placed **before** the subcommand:

- `--baseline-id VID:PID`: exact baseline USB ID for `enumerate` and
  `request-aoa` (default `1d6b:0104`; accessory mode is `18d1:2d01`). No
  previous VID/PID is scanned as an automatic fallback.
- `--libusb PATH`: explicit `libusb-1.0` library path (not loaded by
  `prepare-only`, `make-fixture`, `command`, or tests).
- `--log PATH`: write JSONL events to a new file (events also print on stdout).

`prepare-only` prints the selected baseline and local tool paths without
initializing USB. `enumerate`, `request-aoa`, and `run` are explicit hardware
commands.

```sh
python3 Carlife/tools/carlife-host/hu.py --baseline-id 2717:ff40 enumerate --serial DEVICE_SERIAL
python3 Carlife/tools/carlife-host/hu.py --baseline-id 2717:ff40 request-aoa --serial DEVICE_SERIAL
```

## Subcommands and defaults

- `enumerate [--serial SERIAL]`: reads active descriptors for the selected
  baseline and `18d1:2d01`; never claims interfaces.
- `request-aoa [--serial SERIAL] [--wait 10]`: sends AOA control requests
  51/52/53 to the selected baseline device and waits `(0, 120]` seconds (default
  `10`) for `18d1:2d01` to reappear.
- `run`: opens `18d1:2d01` only and claims only its `ff/ff/00` bulk interface
  (never ADB):
  - Session & video: `--serial SERIAL`, `--duration 60` (`(0, 86400]` s),
    `--handshake-timeout 15` (`(0, 120]` s), `--width 1280`, `--height 720`,
    `--fps 30` (`1..4096`, `1..4096`, `1..120`).
  - Media sinks & capture: `--audio-backend {portaudio,ffplay}` (default
    `portaudio`; PortAudio keeps the audio stream open across normal CarLife
    STOP while `ffplay` closes per segment), `--ffplay ffplay`, `--no-player`
    (receive/capture without opening `ffplay` or PortAudio), `--capture-dir DIR`
    (new directory for raw `ch2-*.h264` and `ch{3,4,5}-*.pcm` files).
  - Microphone fixture: `--fixture WAV` (uncompressed 16 kHz mono signed PCM16
    LE WAV, at most 8 MiB), `--fixture-loop`, `--mic-policy {disabled,md}`
    (default `disabled`; `md` requires `--fixture` and paces 20 ms / 640-byte
    CH5 packets only while gated by MD record/VR status and HU mic role).
  - Control & automated touch: `--control-socket /tmp/carlife-hu.sock` (must not
    already exist), `--swipe-interval 0` (`0` disables; `>= 0.6` s sends
    alternating protobuf and packed swipes).
- `make-fixture --output PATH [--text "..."] [--voice VOICE] [--tone-seconds S]`:
  creates a 16 kHz mono PCM16 WAV using macOS `say` + `afconvert` (default text
  `"Navigate to the nearest gas station."`), or an offline 440 Hz test tone
  when `--tone-seconds` (`(0, 60]` s) is set.
- `command [--socket /tmp/carlife-hu.sock] <action>`: sends one JSON command
  over the local Unix socket without initializing USB:
  - `status`, `stop`, `voice [--end]`, `key CODE` (`0..65535`)
  - `touch --action N --points '[[id,x,y], ...]' [--packed]` (1–2 points for
    protobuf, 1–10 for packed)
  - `swipe [--start 100 360] [--end 1180 360] [--duration 0.5] [--steps 30] [--packed]`

Start a headless capture with the adapter in accessory mode. Choose a new
capture directory for each run.

```sh
python3 Carlife/tools/carlife-host/hu.py run --serial DEVICE_SERIAL \
  --duration 30 --no-player --capture-dir /tmp/carlife-cap
```

While the capture is running, use a second terminal for live control.

```sh
python3 Carlife/tools/carlife-host/hu.py command status
python3 Carlife/tools/carlife-host/hu.py command voice
python3 Carlife/tools/carlife-host/hu.py command stop
```

## Protocol notes and modules

During HU 2.0 handshake, the simulator reports CUID `20772104` and subscribes to
turn-by-turn navigation (`0`) and media metadata (`2`). Audio channels default
to 48 kHz stereo 16-bit on CH3 and 16 kHz mono 16-bit on CH4/CH5 until MD INIT
signals an explicit format. CH3 counts non-4096-byte packets
(`audio.ch3.non4096_packets`); CH4 and CH5 accept any whole-sample-frame PCM
packet size (including variable-length CH4 navigation PCM packets) and record
per-size `audio.ch<N>.packet_size_<bytes>` counters.

Modules under `carlife_host/`:

- [cli.py](carlife_host/cli.py): argument parsing, pre-USB validation, fixture creation, and subcommand dispatch.
- [usb.py](carlife_host/usb.py): lazy `ctypes` `libusb` boundary, descriptor selection, AOA, and bulk I/O.
- [protocol.py](carlife_host/protocol.py): one-message outer framing, protobuf fields, control decoding, and touch encoders.
- [session.py](carlife_host/session.py): HU 2.0 handshake, MD-gated fixture injection, and counters.
- [media.py](carlife_host/media.py): bounded `ffplay`/PortAudio child sinks, optional raw capture, and WAV input.
- [pcm_sink.py](carlife_host/pcm_sink.py): desktop PortAudio (`sounddevice`) PCM output process.
- [control.py](carlife_host/control.py): bounded local Unix-socket command queue with execution responses.
