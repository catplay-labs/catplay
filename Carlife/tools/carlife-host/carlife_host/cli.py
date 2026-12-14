import argparse
from contextlib import ExitStack
import json
import math
from pathlib import Path
import shutil
import struct
import subprocess
import tempfile
import wave

from .control import ControlServer, send_command
from .media import EventLog, read_fixture
from .protocol import Message, pb
from .session import HUSession, run_session
from .usb import DEFAULT_ID, LibUSB, USBError, library_path, wait_for_accessory


def usb_id(text):
    parts = text.split(":")
    if len(parts) != 2 or any(len(part) != 4 or any(c not in "0123456789abcdefABCDEF" for c in part) for part in parts):
        raise argparse.ArgumentTypeError("baseline USB ID must be four hexadecimal VID:PID digits, e.g. 1d6b:0104")
    return tuple(int(part, 16) for part in parts)


def parser():
    root = argparse.ArgumentParser(description="CarLife 2.0 USB head-unit simulator; ADB belongs to the operator")
    root.add_argument("--baseline-id", type=usb_id, default=DEFAULT_ID, help="exact baseline VID:PID for enumerate/AOA (default 1d6b:0104)")
    root.add_argument("--libusb", help="libusb library path (not loaded by prepare-only/tests)")
    root.add_argument("--log", help="new JSONL file; events also print on stdout")
    commands = root.add_subparsers(dest="operation", required=True)
    commands.add_parser("prepare-only", help="print local dependencies and golden frame; never initialize USB")
    listing = commands.add_parser("enumerate", help="read target VID/PID descriptors; never claim interfaces")
    listing.add_argument("--serial")
    aoa = commands.add_parser("request-aoa", help="send AOA 51/52/53; wait for 18d1:2d01 without a claim")
    aoa.add_argument("--serial")
    aoa.add_argument("--wait", type=float, default=10)
    run = commands.add_parser("run", help="open existing 18d1:2d01 and claim only ff/ff/00")
    run.add_argument("--serial")
    run.add_argument("--duration", type=float, default=60)
    run.add_argument("--handshake-timeout", type=float, default=15)
    run.add_argument("--width", type=int, default=1280)
    run.add_argument("--height", type=int, default=720)
    run.add_argument("--fps", type=int, default=30)
    run.add_argument("--fixture", help="WAV PCM16 16 kHz mono; never opens a microphone")
    run.add_argument("--fixture-loop", action="store_true")
    run.add_argument("--mic-policy", choices=("md", "disabled"), default="disabled")
    run.add_argument("--swipe-interval", type=float, default=0, help="seconds; 0 disables automated alternating touch encodings")
    run.add_argument("--control-socket", default="/tmp/carlife-hu.sock")
    run.add_argument("--capture-dir", help="new directory for raw Annex-B/PCM files; optional synchronous disk I/O")
    run.add_argument("--no-player", action="store_true", help="receive/capture without ffplay")
    run.add_argument("--ffplay", default="ffplay")
    run.add_argument("--audio-backend", choices=("portaudio", "ffplay"), default="portaudio",
                     help="PortAudio PCM output (default); ffplay is retained for comparison")
    fixture = commands.add_parser("make-fixture", help="create 16 kHz mono speech with macOS say, or an offline test tone")
    fixture.add_argument("--output", required=True)
    fixture.add_argument("--text", default="Navigate to the nearest gas station.")
    fixture.add_argument("--voice", help="installed macOS say voice")
    fixture.add_argument("--tone-seconds", type=float, help="generate a test tone instead of speech; not a recognition test")
    control = commands.add_parser("command", help="send one local control command; no USB initialization")
    control.add_argument("--socket", default="/tmp/carlife-hu.sock")
    actions = control.add_subparsers(dest="action", required=True)
    actions.add_parser("status")
    actions.add_parser("stop")
    voice = actions.add_parser("voice")
    voice.add_argument("--end", action="store_true")
    key = actions.add_parser("key")
    key.add_argument("code", type=int)
    tap = actions.add_parser("touch")
    tap.add_argument("--action", type=int, required=True, dest="touch_action")
    tap.add_argument("--points", required=True, help='JSON [[id,x,y], ...], max 2 protobuf or 10 packed')
    tap.add_argument("--packed", action="store_true")
    swipe = actions.add_parser("swipe")
    swipe.add_argument("--start", nargs=2, type=int, default=[100, 360])
    swipe.add_argument("--end", nargs=2, type=int, default=[1180, 360])
    swipe.add_argument("--duration", type=float, default=0.5)
    swipe.add_argument("--steps", type=int, default=30)
    swipe.add_argument("--packed", action="store_true")
    return root


def create_fixture(args):
    output = Path(args.output)
    if output.exists():
        raise FileExistsError(output)
    if args.tone_seconds is not None:
        if not 0 < args.tone_seconds <= 60:
            raise ValueError("tone duration must be (0,60] seconds")
        with wave.open(str(output), "wb") as target:
            target.setparams((1, 2, 16000, 0, "NONE", "not compressed"))
            samples = b"".join(struct.pack("<h", round(4000 * math.sin(2 * math.pi * 440 * at / 16000)))
                               for at in range(round(args.tone_seconds * 16000)))
            target.writeframes(samples)
        return "test_tone"
    if not Path("/usr/bin/say").is_file() or not Path("/usr/bin/afconvert").is_file():
        raise RuntimeError("speech fixture requires macOS say and afconvert; supply a PCM16 WAV on other platforms")
    with tempfile.TemporaryDirectory(prefix="carlife-speech-") as temp:
        aiff = str(Path(temp) / "speech.aiff")
        command = ["/usr/bin/say", "-o", aiff]
        if args.voice:
            command += ["-v", args.voice]
        subprocess.run(command + [args.text], check=True)
        subprocess.run(["/usr/bin/afconvert", "-f", "WAVE", "-d", "LEI16@16000", "-c", "1", aiff, str(output)], check=True)
    read_fixture(output)
    return "synthetic_speech"


def control_command(args):
    command = {"command": args.action}
    if args.action == "voice":
        command["active"] = not args.end
    elif args.action == "key":
        command["code"] = args.code
    elif args.action == "touch":
        command.update(action=args.touch_action, points=json.loads(args.points), packed=args.packed)
    elif args.action == "swipe":
        command.update(start=args.start, end=args.end, duration=args.duration, steps=args.steps, packed=args.packed)
    return send_command(args.socket, command)


def main(argv=None):
    args = parser().parse_args(argv)
    log = EventLog(args.log)
    try:
        if args.operation == "prepare-only":
            log.event("prepared_only", usb_initialized=False, libusb_path=library_path(args.libusb),
                      ffplay=shutil.which("ffplay"), ffmpeg=shutil.which("ffmpeg"),
                      say=shutil.which("say"), afconvert=shutil.which("afconvert"),
                      python_minimum="3.9", golden_hu_version=Message(1, 0x18001, pb((1, 2), (2, 0))).wire().hex(),
                      usb_default=":".join(f"{value:04x}" for value in args.baseline_id), usb_accessory="18d1:2d01", claim_signature="ff/ff/00")
        elif args.operation == "make-fixture":
            kind = create_fixture(args)
            log.event("fixture_created", path=str(Path(args.output).resolve()), kind=kind,
                      pcm_bytes=len(read_fixture(args.output)), rate=16000, channels=1, bits=16)
        elif args.operation == "command":
            log.event("command_result", response=control_command(args))
        else:
            # Validate dependencies and user files before touching USB.
            fixture = b""
            ffplay = None
            if args.operation == "run":
                if not (0 < args.duration <= 86400 and 0 < args.handshake_timeout <= 120 and
                        1 <= args.width <= 4096 and 1 <= args.height <= 4096 and 1 <= args.fps <= 120 and
                        (args.swipe_interval == 0 or args.swipe_interval >= 0.6)):
                    raise ValueError("invalid duration/handshake/video settings or swipe interval below 0.6 seconds")
                if args.fixture:
                    fixture = read_fixture(args.fixture)
                if args.mic_policy == "md" and not fixture:
                    raise ValueError("--mic-policy md requires --fixture")
                if not args.no_player:
                    ffplay = shutil.which(args.ffplay)
                    if ffplay is None:
                        raise FileNotFoundError("ffplay missing; install FFmpeg or pass --no-player")
                    if args.audio_backend == "portaudio":
                        from .pcm_sink import validate_driver
                        validate_driver()
                if Path(args.control_socket).exists():
                    raise FileExistsError(f"control socket already exists: {args.control_socket}")
                if args.capture_dir and Path(args.capture_dir).exists():
                    raise FileExistsError(f"capture directory already exists: {args.capture_dir}")
            if args.operation == "request-aoa" and not 0 < args.wait <= 120:
                raise ValueError("AOA wait must be (0,120] seconds")
            with ExitStack() as cleanup:
                backend = LibUSB(log, args.libusb)
                cleanup.callback(backend.close)
                if args.operation == "enumerate":
                    log.event("usb_descriptors", devices=backend.enumerate(args.serial, args.baseline_id), claimed=False)
                elif args.operation == "request-aoa":
                    device = backend.open_selected((args.baseline_id,), args.serial)
                    try:
                        try:
                            device.request_aoa(args.baseline_id)
                        except USBError as exc:
                            if exc.code != -4 or exc.operation != "AOA control request 53 index 0":
                                raise
                            log.error("AOA control disconnected; verifying accessory re-enumeration", exc)
                    finally:
                        device.close()
                    wait_for_accessory(backend, args.serial, args.wait, args.baseline_id)
                else:
                    from .usb import ACCESSORY_ID
                    device = backend.open_selected((ACCESSORY_ID,), args.serial)
                    cleanup.callback(device.close)
                    device.claim_accessory()
                    control = ControlServer(args.control_socket, log)
                    cleanup.callback(control.close)
                    session = HUSession(device, log, fixture=fixture, mic_policy=args.mic_policy,
                                        fixture_loop=args.fixture_loop, ffplay=ffplay, capture_dir=args.capture_dir,
                                        width=args.width, height=args.height, fps=args.fps,
                                        audio_backend=args.audio_backend)
                    log.event("run_started", device=device.info, duration_s=args.duration, fixture_bytes=len(fixture),
                              physical_microphone=False, adb_heartbeat="external operator responsibility")
                    run_session(session, args.duration, control=control, swipe_interval=args.swipe_interval,
                                handshake_timeout=args.handshake_timeout)
        return 0
    except KeyboardInterrupt as exc:
        log.error("HU interrupted by operator", exc)
        return 130
    except Exception as exc:
        log.error(f"HU {args.operation}", exc)
        return 1
    finally:
        log.close()
