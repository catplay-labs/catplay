# Mac CarLife HU

`hu.py` is the permanent desktop test driver for the CarPlay → box PCM →
CarLife → USB path. Python standard library + Homebrew libusb are sufficient;
FFmpeg supplies the video player; PortAudio is the default live PCM sink. Audio uses the real CarLife
binary framing throughout. The Unix socket carries control commands only.

The device-owning session prepares the system USB gadget and chooses any
hardware commands. This host does not run ADB or manage the device network.

```sh
python3 Carlife/tools/carlife-host/hu.py prepare-only
python3 -m unittest discover -s Carlife/tools/carlife-host/tests -v
```

Both commands work without opening USB. Tests use fake libusb descriptors,
memory streams, Unix sockets and `socketpair`, with a generated H.264 fixture.
The optional FFmpeg check decodes that fixture to `framemd5`; it opens no player,
screen, microphone or audio device.

Modules:

- `usb.py`: lazy ctypes boundary, descriptor selection, AOA and bulk I/O.
- `protocol.py`: one-message outer framing, protobuf fields and touch encoders.
- `session.py`: HU 2.0 handshake, MD-gated fixture injection and counters.
- `media.py`: separate bounded ffplay sinks, optional raw capture and WAV input.
- `control.py`: bounded local command queue, with execution responses.

No dependency installer or device operation runs implicitly. `enumerate`,
`request-aoa` and `run` are explicit hardware commands for the device-owning
operator. The implementation task was verified offline only.

The official-system baseline is `1d6b:0104`; accessory mode is `18d1:2d01`.
An alternate device baseline must be selected explicitly before the subcommand:

```sh
python3 Carlife/tools/carlife-host/hu.py --baseline-id 2717:ff40 enumerate --serial DEVICE_SERIAL
python3 Carlife/tools/carlife-host/hu.py --baseline-id 2717:ff40 request-aoa --serial DEVICE_SERIAL
```

`prepare-only` prints the selected baseline without initializing USB. `run`
continues to open only accessory mode and claims only its `ff/ff/00` interface.
No previous VID/PID is scanned as an automatic fallback.
