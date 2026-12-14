"""Exercise real bounded pipe workers with local child processes, never USB."""
import io
from pathlib import Path
import sys
import tempfile
import time
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from carlife_host.media import Counters, EventLog, MediaOutputs, Player
from carlife_host.protocol import Message
from carlife_host.session import HUSession


class Transport:
    def __init__(self):
        self.written = bytearray()

    def write(self, data):
        self.written.extend(data)
        return len(data)


class PlaybackLifecycleTests(unittest.TestCase):
    def test_normal_stop_preserves_a_burst_and_reuses_the_same_pcm_writer(self):
        log, counters = EventLog(stream=io.StringIO()), Counters()
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "played.pcm"

            def player(name, command, log, counters, **kwargs):
                command = [sys.executable, "-c",
                           "import sys; from pathlib import Path; Path(sys.argv[1]).write_bytes(sys.stdin.buffer.read())",
                           str(path)]
                return Player(name, command, log, counters, **kwargs)

            outputs = MediaOutputs(log, counters, "unused", player_factory=player,
                                   audio_backend="portaudio")
            session = HUSession(Transport(), log, outputs=outputs, counters=counters)
            data = b"\x12\x34" * (32768 // 2)
            for at in range(0, len(data), 4096):
                session.receive(Message(3, 0x30006, data[at:at + 4096]))
            original = outputs.players[3]
            session.receive(Message(3, 0x30002))
            self.assertIs(outputs.players[3], original)
            outputs.close()
            self.assertEqual(path.read_bytes(), data)
            self.assertEqual(counters.snapshot()["player.media.pipe_bytes_written"], len(data))

    def test_closed_video_requests_new_idr_and_discards_reference_dependent_frames(self):
        log, counters, transport = EventLog(stream=io.StringIO()), Counters(), Transport()

        def player(name, command, log, counters, **kwargs):
            return Player(name, [sys.executable, "-c", "import sys; sys.stdin.buffer.read()"],
                          log, counters, **kwargs)

        outputs = MediaOutputs(log, counters, "unused", player_factory=player)
        session = HUSession(transport, log, outputs=outputs, counters=counters)
        session.state = "streaming"
        idr = Message(2, 0x20001, b"\0\0\0\1\x65\x88")
        try:
            session.receive(idr)
            old = outputs.players[2]
            old.process.terminate()
            old.process.wait(timeout=2)
            session.tick()
            self.assertEqual(bytes(transport.written), Message(1, 0x1800b).wire())
            session.receive(Message(2, 0x20001, b"\0\0\0\1\x41\x88"))
            self.assertNotIn(2, outputs.players)
            session.receive(idr)
            self.assertIsNot(outputs.players[2], old)
            self.assertFalse(session.awaiting_video_keyframe)
            self.assertEqual(counters.snapshot()["player.video.waiting_idr_packets"], 1)
        finally:
            outputs.close()
