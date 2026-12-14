"""No test initializes libusb, opens a device, uses ADB or contacts a box."""
import ctypes as C
from dataclasses import asdict
import io
import json
from pathlib import Path
import select
import shutil
import socket
import struct
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from unittest.mock import patch
import wave

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from carlife_host.cli import main, parser, usb_id
from carlife_host.control import ControlServer, send_command
from carlife_host.media import AudioFormat, Counters, EventLog, FixtureMic, MediaOutputs, Player, read_fixture
from carlife_host.protocol import (Message, ProtocolError, USBDecoder, annexb_types, decode_control,
                                   decode_subscription, parse_pb, pb, subscription, touch)
from carlife_host.session import HUSession, run_session, write_message
from carlife_host.usb import (ACCESSORY_CLASS, ADB_CLASS, Alternate, ConfigDescriptor, Endpoint,
                              EndpointDescriptor, Interface, InterfaceDescriptor, LibUSB, USBHandle,
                              select_accessory)

FIXTURES = Path(__file__).parent / "fixtures"
GOLDEN = json.loads((FIXTURES / "golden.json").read_text())


class MemoryTransport:
    def __init__(self):
        self.data = bytearray()

    def write(self, data):
        count = min(3, len(data))
        self.data.extend(data[:count])
        return count

    def messages(self):
        return USBDecoder().append(self.data)


class Clock:
    def __init__(self):
        self.now = 100.0

    def __call__(self):
        return self.now


class ProtocolTests(unittest.TestCase):
    def test_reference_golden_version_and_match(self):
        self.assertEqual(Message(1, 0x18001, pb((1, 2), (2, 0))).wire().hex(), GOLDEN["hu_version"])
        self.assertEqual(Message(1, 0x10002, pb((1, 1))).wire().hex(), GOLDEN["md_match"])
        self.assertEqual(Message(1, 0x18043, subscription((0,))).wire().hex(), GOLDEN["subscribe_turn"])
        self.assertEqual(touch(0, [(0, 640, 360)]).wire().hex(), GOLDEN["touch_down_640_360"])
        # The independent vectors are retained in fixtures/golden.json with their pinned source.

    def test_fragmented_and_coalesced_frames(self):
        messages = [Message(1, 0x10002, pb((1, 1))), Message(2, 0x20001, b"\0\0\0\1\x65" * 5000),
                    Message(3, 0x30006, bytes(4096), timestamp=12345), touch(1, [(0, 1, 2)], packed=True)]
        wire = b"".join(message.wire() for message in messages)
        for split in (1, 3, 7, 16384, len(wire)):
            decoder = USBDecoder()
            actual = []
            for at in range(0, len(wire), split):
                actual.extend(decoder.append(wire[at:at + split]))
            decoder.finish()
            self.assertEqual(actual, messages)
        chunks = list(messages[1].chunks())
        self.assertEqual(struct.unpack(">II", chunks[0]), (2, 25012))
        self.assertEqual([len(chunk) for chunk in chunks[1:]], [16384, 8628])

    def test_partial_writes_keep_one_outer(self):
        transport, counters = MemoryTransport(), Counters()
        message = Message(3, 0x30006, bytes(4096), timestamp=42)
        write_message(transport, message, counters)
        self.assertEqual(bytes(transport.data), message.wire())
        self.assertEqual(counters.snapshot()["usb.tx_bytes"], len(message.wire()))

    def test_reject_invalid_lengths_and_protobuf(self):
        for wire in (struct.pack(">II", 8, 12), struct.pack(">II", 2, 9),
                     struct.pack(">II", 2, 9 * 1024 * 1024),
                     bytes.fromhex("00000001000000080004000000010002")):
            with self.assertRaises(ProtocolError):
                USBDecoder().append(wire)
        decoder = USBDecoder()
        decoder.append(b"\0")
        with self.assertRaises(ProtocolError):
            decoder.finish()
        for data in (b"\x80", b"\0", b"\x0a\xff", b"\x08" + b"\xff" * 10):
            with self.assertRaises(ProtocolError):
                parse_pb(data)

    def test_multitouch_two_and_ten(self):
        two = touch(261, [(0, 400, 300), (1, 600, 300)])
        self.assertEqual(parse_pb(two.payload), {1: [261], 2: [400], 3: [300], 4: [600], 5: [300]})
        ten = touch(9 << 8 | 5, [(at, at * 10, at * 10) for at in range(10)], packed=True)
        self.assertEqual(ten.id, 425998)
        self.assertEqual(len(ten.payload), 54)
        self.assertEqual(struct.unpack_from(">BHH", ten.payload, 49), (9, 90, 90))
        for points, packed in (([(i, 0, 0) for i in range(11)], True), ([(0, 0, 0)] * 2, True),
                               ([(0, 1280, 0)], False)):
            with self.assertRaises(ValueError):
                touch(0, points, packed=packed)

    def test_hud_schemas_and_token_omission(self):
        next_turn = Message(1, 0x10030, pb((1, 2), (2, 7), (3, "世纪大道"), (4, 500), (5, 250), (6, 60)))
        decoded = decode_control(next_turn)
        self.assertEqual((decoded["nextTurn"], decoded["roadName"], decoded["remainDistance_m"]), (7, "世纪大道", 250))
        for msg_id in (0x18043, 0x18045):
            decoded = decode_control(Message(1, msg_id, subscription()))
            self.assertEqual(decoded["schema"], "CarlifeSubscribeMobileCarLifeInfoList")
            self.assertEqual(decoded["entries"], [{"moduleID": 0}, {"moduleID": 1}])
        info = decode_control(Message(1, 0x10004, pb((14, "box"), (22, "secret"), (38, "secret"))))
        self.assertNotIn("secret", json.dumps(info))
        with self.assertRaises(ProtocolError):
            decode_subscription(pb((1, 2), (2, pb((1, 0)))))


class FakeLib:
    def __init__(self):
        self.calls = []

    def libusb_claim_interface(self, handle, number):
        self.calls.append(("claim", number))
        return 0

    def libusb_release_interface(self, handle, number):
        self.calls.append(("release", number))
        return 0

    def libusb_set_interface_alt_setting(self, handle, number, alternate):
        self.calls.append(("alternate", number, alternate))
        return 0

    def libusb_close(self, handle):
        self.calls.append(("close",))

    def libusb_control_transfer(self, handle, direction, request, value, index, buffer, size, timeout):
        self.calls.append(("control", direction, request, index, C.string_at(buffer, size)))
        if direction == 0xC0:
            C.memmove(buffer, b"\x02\0", 2)
            return 2
        return size


class USBTests(unittest.TestCase):
    def setUp(self):
        self.log = EventLog(stream=None)
        self.backend = LibUSB.__new__(LibUSB)  # Does not invoke CDLL or libusb_init.
        self.backend.lib = FakeLib()
        self.backend.log = self.log
        self.adb = Alternate(2, 0, *ADB_CLASS, (Endpoint(0x84, 2, 512), Endpoint(4, 2, 512)))
        self.accessory = Alternate(5, 0, *ACCESSORY_CLASS, (Endpoint(0x86, 2, 512), Endpoint(7, 2, 512)))
        self.backend.descriptors = lambda handle: [self.adb, self.accessory]

    def test_only_actual_accessory_number_and_endpoints_are_used(self):
        handle = USBHandle(self.backend, 1, {"vid": "18d1", "pid": "2d01"})
        handle.claim_accessory()
        self.assertEqual((handle.ep_in, handle.ep_out, handle.claimed.number), (0x86, 7, 5))
        handle.close()
        self.assertEqual(self.backend.lib.calls, [("claim", 5), ("release", 5), ("close",)])

    def test_adb_only_or_shared_number_is_never_claimed(self):
        for alternatives in ([self.adb], [self.adb, Alternate(2, 0, *ACCESSORY_CLASS, self.accessory.endpoints)]):
            with self.assertRaises(RuntimeError):
                select_accessory(alternatives)
        self.assertEqual(self.backend.lib.calls, [])

    def test_missing_or_ambiguous_accessory_endpoints_fail(self):
        for alts in ([self.accessory, Alternate(6, 0, *ACCESSORY_CLASS, self.accessory.endpoints)],
                     [self.accessory, Alternate(6, 1, *ACCESSORY_CLASS, self.accessory.endpoints)],
                     [Alternate(5, 0, *ACCESSORY_CLASS, (Endpoint(0x86, 3, 64), Endpoint(7, 2, 512)))]):
            with self.assertRaises(RuntimeError):
                select_accessory(alts)

    def test_aoa_51_52_53_without_claiming(self):
        handle = USBHandle(self.backend, 1, {"vid": "1d6b", "pid": "0104"})
        handle.request_aoa()
        handle.close()
        controls = self.backend.lib.calls[:-1]
        self.assertEqual([c[2] for c in controls], [51, 52, 52, 52, 52, 52, 52, 53])
        self.assertEqual([c[3] for c in controls[1:7]], list(range(6)))
        self.assertTrue(all(c[4].endswith(b"\0") for c in controls[1:7]))
        self.assertTrue(all(c[0] in ("control", "close") for c in self.backend.lib.calls))

    def test_explicit_baseline_is_required_for_an_alternate_id(self):
        handle = USBHandle(self.backend, 1, {"vid": "2717", "pid": "ff40"})
        with self.assertRaisesRegex(RuntimeError, "selected baseline 1d6b:0104"):
            handle.request_aoa()
        self.assertEqual(self.backend.lib.calls, [])
        handle.request_aoa((0x2717, 0xff40))
        self.assertEqual([call[2] for call in self.backend.lib.calls], [51, 52, 52, 52, 52, 52, 52, 53])
        args = parser().parse_args(["--baseline-id", "2717:ff40", "request-aoa"])
        self.assertEqual(args.baseline_id, (0x2717, 0xff40))
        self.assertEqual(parser().parse_args(["prepare-only"]).baseline_id, (0x1d6b, 0x0104))
        for text in ["", "1d6b", "1d6b:104", "1d6b:0104:ffff", "GGGG:0104"]:
            with self.assertRaises(Exception):
                usb_id(text)

    def test_enumeration_visits_only_the_selected_baseline_and_accessory_ids(self):
        visited = []
        self.backend._visit = lambda ids, serial, callback: visited.append((ids, serial))
        self.assertEqual(self.backend.enumerate("serial"), [])
        self.assertEqual(visited, [(((0x1d6b, 0x0104), (0x18d1, 0x2d01)), "serial")])
        self.backend.enumerate("other", (0x2717, 0xff40))
        self.assertEqual(visited[-1], (((0x2717, 0xff40), (0x18d1, 0x2d01)), "other"))

    def test_native_descriptor_layout_reads_real_interface_number(self):
        endpoints = (EndpointDescriptor * 2)()
        endpoints[0].bEndpointAddress, endpoints[0].bmAttributes = 0x89, 2
        endpoints[1].bEndpointAddress, endpoints[1].bmAttributes = 10, 2
        alt = InterfaceDescriptor()
        alt.bInterfaceNumber, alt.bNumEndpoints = 7, 2
        alt.bInterfaceClass, alt.bInterfaceSubClass, alt.bInterfaceProtocol = ACCESSORY_CLASS
        alt.endpoint = endpoints
        interface = Interface(C.pointer(alt), 1)
        config = ConfigDescriptor()
        config.bNumInterfaces, config.interface = 1, C.pointer(interface)

        def get_config(dev, pointer):
            C.cast(pointer, C.POINTER(C.POINTER(ConfigDescriptor)))[0] = C.pointer(config)
            return 0

        self.backend.lib.libusb_get_device = lambda handle: 123
        self.backend.lib.libusb_get_active_config_descriptor = get_config
        self.backend.lib.libusb_free_config_descriptor = lambda value: self.backend.lib.calls.append(("free_config",))
        result = LibUSB.descriptors(self.backend, 1)
        selected, ep_in, ep_out = select_accessory(result)
        self.assertEqual((selected.number, ep_in, ep_out), (7, 0x89, 10))
        self.assertEqual((C.sizeof(EndpointDescriptor), C.sizeof(InterfaceDescriptor), C.sizeof(ConfigDescriptor)), (32, 40, 40))

    def test_prepare_and_command_do_not_initialize_usb(self):
        with patch("carlife_host.cli.LibUSB", side_effect=AssertionError("USB must not initialize")):
            with patch("carlife_host.cli.EventLog", return_value=EventLog(stream=None)):
                self.assertEqual(main(["prepare-only"]), 0)

    def test_bulk_timeout_keeps_delivered_prefix_and_short_write(self):
        handle = USBHandle(self.backend, 1, {"vid": "18d1", "pid": "2d01"})
        handle.claim_accessory()

        def transfer(device, endpoint, buffer, size, transferred, timeout):
            C.cast(transferred, C.POINTER(C.c_int))[0] = 3
            if endpoint & 0x80:
                C.memmove(buffer, b"abc", 3)
            return -7

        self.backend.lib.libusb_bulk_transfer = transfer
        self.assertEqual(handle.read(), b"abc")
        self.assertEqual(handle.write(b"abcdef"), 3)
        handle.close()


class SessionTests(unittest.TestCase):
    def setUp(self):
        self.clock, self.transport, self.log = Clock(), MemoryTransport(), EventLog(stream=None)
        self.session = HUSession(self.transport, self.log, fixture=bytes(1280), mic_policy="md", clock=self.clock)

    def test_native_presence_order_and_handshake(self):
        self.session.start()
        for msg_id in (0x1001B, 0x10018, 0x10004):
            payload = pb((14, "offline fake MD")) if msg_id == 0x10004 else b""
            self.session.receive(Message(1, msg_id, payload))
        self.session.receive(USBDecoder().append(bytes.fromhex(GOLDEN["md_match"]))[0])
        ids = [message.id for message in self.transport.messages()]
        self.assertEqual(ids, [0x18001, 0x18043, 0x18003, 0x18027, 0x18007])
        self.assertEqual(parse_pb(self.transport.messages()[3].payload)[4], [b"20772104"])
        self.assertEqual(self.session.device["model"], "offline fake MD")
        self.session.receive(Message(1, 0x10008, pb((1, 1280), (2, 720), (3, 30))))
        self.assertEqual(self.session.state, "streaming")
        self.assertEqual(self.transport.messages()[-1].id, 0x18009)
        self.session.receive(USBDecoder().append(bytes.fromhex(GOLDEN["subscribe_turn_done"]))[0])
        self.assertEqual(self.transport.messages()[-1], Message(1, 0x18045, subscription((0,))))

    def test_voice_fixture_is_md_gated_paced_and_role_scoped(self):
        self.session.state = "streaming"
        self.session.command({"command": "voice"})
        voice = self.transport.messages()[-1]
        self.assertEqual((voice.channel, voice.id, parse_pb(voice.payload)), (1, 0x18028, {1: [4], 2: [1]}))
        self.session.tick()
        self.assertEqual(len(self.transport.messages()), 1)  # Voice command alone never sends PCM.
        self.session.receive(Message(1, 0x10022))
        self.session.tick()
        mic = self.transport.messages()[-1]
        self.assertEqual((mic.channel, mic.id, len(mic.payload), mic.timestamp), (5, 0x58001, 640, 0))
        count = len(self.transport.messages())
        self.session.tick()
        self.assertEqual(len(self.transport.messages()), count)
        self.clock.now += .0201
        self.session.tick()
        self.assertEqual(len(self.transport.messages()), count + 1)
        self.session.receive(Message(1, 0x10023))
        self.clock.now += .1
        self.session.tick()
        self.assertFalse(self.session.mic.active)
        self.session.receive(Message(1, 0x10026, pb((1, 1), (2, pb((1, 6), (2, 1))))))
        self.session.receive(Message(1, 0x10022))
        self.assertFalse(self.session.mic.active)  # phone microphone role
        disabled = FixtureMic(bytes(640), self.log, Counters(), "disabled")
        disabled.gate(True, self.clock(), "test")
        self.assertIsNone(disabled.take(self.clock()))

    def test_pcm_formats_drift_and_h264_counts_are_honest(self):
        self.session.receive(Message(3, 0x30001, pb((1, 48000), (2, 2), (3, 16))))
        for index in range(3):
            self.clock.now += 4096 / 192000
            self.session.receive(Message(3, 0x30006, bytes(4096), timestamp=index * 21))
        self.session.receive(Message(4, 0x40001, pb((1, 24000), (2, 1), (3, 16))))
        self.session.receive(Message(4, 0x40003, bytes(960)))
        self.session.receive(Message(2, 0x20001, b"\0\0\0\1\x67\0\0\0\1\x65"))
        self.session.receive(Message(2, 0x20002))
        stats = self.session.snapshot()
        self.assertAlmostEqual(stats["audio"]["3"]["arrival_minus_pcm_duration_s"], 0, places=10)
        self.assertEqual(stats["audio"]["4"]["format"], {"rate": 24000, "channels": 1, "bits": 16})
        self.assertEqual(stats["video"]["access_units_received"], 1)
        self.assertIsNone(stats["video"]["decoded_frame_count"])
        self.assertEqual(stats["video"]["heartbeats"], 1)

    def test_swipes_are_bounded_and_both_encodings_work(self):
        self.session.state = "streaming"
        self.session.command({"command": "swipe", "steps": 4, "duration": .5})
        self.clock.now += .6
        self.session.tick()
        self.assertEqual([parse_pb(m.payload)[1][0] for m in self.transport.messages()], [0, 2, 2, 2, 1])
        self.session.command({"command": "touch", "action": 0, "points": [[i, i, i] for i in range(10)], "packed": True})
        self.assertEqual(self.transport.messages()[-1].id, 425998)
        with self.assertRaises(ValueError):
            self.session.command({"command": "swipe", "steps": 4096})


class OfflineIntegrationTests(unittest.TestCase):
    def test_fixture_and_three_frame_decode(self):
        fixture = FIXTURES / "three-frames.h264"
        types = annexb_types(fixture.read_bytes())
        self.assertEqual(types.count(5), 3)
        if shutil.which("ffmpeg"):
            result = subprocess.run(["ffmpeg", "-hide_banner", "-loglevel", "error", "-f", "h264", "-i", str(fixture),
                                     "-f", "framemd5", "-"], capture_output=True, text=True, check=True)
            frames = [line for line in result.stdout.splitlines() if line and not line.startswith("#")]
            self.assertEqual(len(frames), 3)
        with tempfile.TemporaryDirectory() as temp:
            path = Path(temp) / "voice.wav"
            with wave.open(str(path), "wb") as target:
                target.setparams((1, 2, 16000, 0, "NONE", "not compressed"))
                target.writeframes(bytes(1280))
            self.assertEqual(read_fixture(path), bytes(1280))

    def test_bounded_player_pipe_delivery_and_failure_logging(self):
        stream, counters = io.StringIO(), Counters()
        log = EventLog(stream=stream)
        player = Player("fake", [sys.executable, "-c", "import sys; sys.stdin.buffer.read()"], log, counters, budget=4096)
        self.assertFalse(player.submit(bytes(4097), time.monotonic()))
        self.assertTrue(player.submit(bytes(4096), time.monotonic()))
        deadline = time.monotonic() + 2
        while counters.snapshot().get("player.fake.pipe_packets_written", 0) < 1 and time.monotonic() < deadline:
            player.writer.join(.01)
        player.close()
        self.assertEqual(counters.snapshot()["player.fake.pipe_bytes_written"], 4096)
        self.assertEqual(counters.snapshot()["player.fake.dropped_bytes"], 4097)
        self.assertIn("player_delivery_refused", stream.getvalue())
        failed = Player("failed", [sys.executable, "-c", "raise SystemExit(3)"], log, counters, write_timeout=.2)
        failed.process.wait(timeout=2)
        failed.submit(bytes(4096), time.monotonic())
        failed.writer.join(2)
        failed.close()
        self.assertEqual(counters.snapshot()["player.failed.failures"], 1)
        self.assertIn("BrokenPipeError", stream.getvalue())
        self.assertIn("traceback", stream.getvalue())

    def test_slow_player_is_bounded_and_timeout_is_logged(self):
        stream, counters = io.StringIO(), Counters()
        log = EventLog(stream=stream)
        player = Player("slow", [sys.executable, "-c", "import time; time.sleep(5)"], log, counters,
                        budget=2 * 1024 * 1024, write_timeout=.05)
        self.assertTrue(player.submit(bytes(1024 * 1024), time.monotonic()))
        player.writer.join(2)
        player.close()
        self.assertEqual(counters.snapshot()["player.slow.failures"], 1)
        self.assertGreater(counters.snapshot()["player.slow.undelivered_on_failure_bytes"], 0)
        self.assertIn("TimeoutError", stream.getvalue())

    def test_unix_control_command_and_status(self):
        with tempfile.TemporaryDirectory() as temp:
            path = str(Path(temp) / "hu.sock")
            log = EventLog(stream=None)
            control = ControlServer(path, log)
            result = []
            errors = []

            def client():
                try:
                    result.append(send_command(path, {"command": "status"}))
                except Exception as exc:
                    log.error("test Unix control client", exc)
                    errors.append(exc)

            thread = threading.Thread(target=client)
            thread.start()
            deadline = time.monotonic() + 2
            while thread.is_alive() and time.monotonic() < deadline:
                control.drain(lambda command: {"state": "offline"})
                thread.join(.005)
            thread.join(1)
            control.close()
            self.assertEqual(errors, [])
            self.assertEqual(result, [{"ok": True, "result": {"state": "offline"}}])

    def test_socketpair_full_usb_stream_and_media_capture(self):
        host, md = socket.socketpair()
        log = EventLog(stream=None)
        errors, received = [], []

        class SocketTransport:
            def write(self, data):
                return host.send(data[:3])

            def read(self, timeout_ms):
                ready, _, _ = select.select([host], [], [], timeout_ms / 1000)
                return host.recv(7) if ready else None

        stopped = threading.Event()

        def device():
            decoder = USBDecoder()
            try:
                while not stopped.is_set():
                    ready, _, _ = select.select([md], [], [], .02)
                    if not ready:
                        continue
                    data = md.recv(65536)
                    if not data:
                        return
                    for message in decoder.append(data):
                        received.append(message)
                        if message.id == 0x18001:
                            wire = bytes.fromhex(GOLDEN["md_match"]) + Message(1, 0x1001B).wire() + Message(1, 0x10018).wire()
                            md.sendall(wire)
                        elif message.id == 0x18043:
                            md.sendall(bytes.fromhex(GOLDEN["subscribe_turn_done"]))
                        elif message.id == 0x18007:
                            md.sendall(Message(1, 0x10008, pb((1, 1280), (2, 720), (3, 30))).wire())
                        elif message.id == 0x18009:
                            video = (FIXTURES / "three-frames.h264").read_bytes()
                            access_units = [b"\0\0\0\1\x09" + unit for unit in video.split(b"\0\0\0\1\x09")[1:]]
                            packets = [Message(3, 0x30001, pb((1, 48000), (2, 2), (3, 16))), Message(3, 0x30006, bytes(4096)),
                                       Message(4, 0x40001, pb((1, 16000), (2, 1), (3, 16))), Message(4, 0x40003, bytes(640))]
                            packets += [Message(2, 0x20001, unit) for unit in access_units]
                            md.sendall(b"".join(packet.wire() for packet in packets))
            except Exception as exc:
                log.error("offline fake MD socketpair", exc)
                errors.append(exc)

        with tempfile.TemporaryDirectory() as temp:
            session = HUSession(SocketTransport(), log, capture_dir=Path(temp) / "capture")
            thread = threading.Thread(target=device)
            thread.start()
            try:
                run_session(session, .3, stats_interval=.1)
            finally:
                stopped.set()
                thread.join(1)
                host.close()
                md.close()
            self.assertEqual(errors, [])
            self.assertEqual(session.state, "streaming")
            self.assertEqual(session.video["access_units_received"], 3)
            self.assertEqual(session.audio[3]["bytes"], 4096)
            self.assertEqual(session.audio[4]["bytes"], 640)
            self.assertEqual(next((Path(temp) / "capture").glob("*.h264")).read_bytes(), (FIXTURES / "three-frames.h264").read_bytes())
            self.assertIn(0x18045, [m.id for m in received])


if __name__ == "__main__":
    unittest.main()
