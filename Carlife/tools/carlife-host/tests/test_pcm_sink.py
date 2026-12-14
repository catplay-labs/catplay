"""PCM driver tests without opening a sound card or USB device."""
import io
from pathlib import Path
import sys
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from carlife_host.pcm_sink import play


class Stream:
    latency = 0.01

    def __init__(self, **settings):
        self.settings = settings
        self.writes = []
        self.closed = False

    def __enter__(self):
        return self

    def __exit__(self, *args):
        self.closed = True

    def write(self, data):
        self.writes.append(data)
        return len(self.writes) == 2


class Driver:
    def RawOutputStream(self, **settings):
        self.stream = Stream(**settings)
        return self.stream


class PcmSinkTests(unittest.TestCase):
    def test_fragmented_pipe_reads_preserve_whole_samples_without_waiting_for_eof(self):
        class Source:
            def __init__(self):
                self.chunks = iter([b"\x01", b"\x02\x03\x04", b"\x05\x06", b"\x07\x08", b""])

            def read1(self, size):
                return next(self.chunks)

        driver = Driver()
        play(Source(), driver, 48000, 2, 16, lambda *a, **k: None)
        self.assertEqual(driver.stream.writes, [bytes([1, 2, 3, 4]), bytes([5, 6, 7, 8])])

    def test_media_direct_write_keeps_pcm_and_tail_and_reports_driver_underflow(self):
        driver, events = Driver(), []
        data = bytes(range(256)) * 31
        play(io.BytesIO(data), driver, 48000, 2, 16,
             lambda event, **fields: events.append((event, fields)))
        self.assertEqual(b"".join(driver.stream.writes), data)
        self.assertEqual([len(x) for x in driver.stream.writes], [3840, 3840, 256])
        self.assertEqual(driver.stream.settings["dtype"], "int16")
        self.assertTrue(driver.stream.closed)
        self.assertEqual(events[-1][1], {"written_bytes": len(data), "underflows": 1})

    def test_partial_stereo_sample_at_eof_propagates_and_closes_driver(self):
        driver = Driver()
        with self.assertRaisesRegex(ValueError, "partial 4-byte"):
            play(io.BytesIO(b"\0\0"), driver, 48000, 2, 16, lambda *a, **k: None)
        self.assertTrue(driver.stream.closed)
