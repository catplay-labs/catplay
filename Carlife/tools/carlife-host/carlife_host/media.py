"""Bounded ffplay delivery and 16 kHz PCM speech fixtures."""
from collections import Counter, deque
from contextlib import ExitStack
from dataclasses import dataclass
import json
import math
import os
from pathlib import Path
import select
import subprocess
import sys
import threading
import time
import traceback
import wave


class EventLog:
    def __init__(self, path=None, stream=sys.stdout):
        self.stream = stream
        self.file = open(path, "x", encoding="utf-8") if path else None
        self.lock = threading.Lock()
        self.started = time.monotonic()

    def event(self, event, **fields):
        line = json.dumps({"event": event, "monotonic_s": round(time.monotonic() - self.started, 6),
                           "wall_time_s": time.time(), **fields}, ensure_ascii=False, sort_keys=True)
        with self.lock:
            if self.stream is not None:
                self.stream.write(line + "\n")
                self.stream.flush()
            if self.file:
                self.file.write(line + "\n")
                self.file.flush()

    def error(self, context, exc):
        self.event("error", operation=context, error=str(exc), exception_type=type(exc).__name__,
                   traceback="".join(traceback.format_exception(type(exc), exc, exc.__traceback__)))

    def close(self):
        if self.file:
            self.file.close()


class Counters:
    def __init__(self):
        self.lock = threading.Lock()
        self.values = Counter()

    def add(self, key, value=1):
        with self.lock:
            self.values[key] += value

    def maximum(self, key, value):
        with self.lock:
            self.values[key] = max(self.values[key], value)

    def snapshot(self):
        with self.lock:
            return dict(self.values)


@dataclass(frozen=True)
class AudioFormat:
    rate: int
    channels: int
    bits: int

    @property
    def frame_bytes(self):
        return self.channels * self.bits // 8

    @property
    def bytes_per_second(self):
        return self.rate * self.frame_bytes

    def command(self, ffplay, title):
        return [ffplay, "-hide_banner", "-loglevel", "warning", "-nostats", "-autoexit", "-nodisp",
                "-window_title", title, "-probesize", "32", "-analyzeduration", "1", "-f", "s16le" if self.bits == 16 else "u8",
                "-ar", str(self.rate), "-ch_layout", "mono" if self.channels == 1 else "stereo", "-i", "pipe:0"]


class Player:
    """Queue acceptance and pipe writes are measured; decoder/rendering are not."""
    def __init__(self, name, command, log, counters, budget=1024 * 1024, write_timeout=None):
        self.name, self.log, self.counters = name, log, counters
        self.budget, self.write_timeout = budget, write_timeout
        self.queue = deque()
        self.queued_bytes = 0
        self.condition = threading.Condition()
        self.stopping = False
        self.drain_on_close = True
        self.failed = False
        self.last_overflow_log = -math.inf
        self.process = subprocess.Popen(command, stdin=subprocess.PIPE, stderr=subprocess.PIPE,
                                        stdout=subprocess.DEVNULL, bufsize=0)
        os.set_blocking(self.process.stdin.fileno(), False)
        self.writer = threading.Thread(target=self._writer, name=f"player-{name}", daemon=True)
        self.stderr_reader = threading.Thread(target=self._stderr, name=f"player-log-{name}", daemon=True)
        self.writer.start()
        self.stderr_reader.start()
        self.log.event("player_started", player=name, pid=self.process.pid, command=command, queue_budget_bytes=budget)

    def submit(self, data, now):
        with self.condition:
            if self.failed or self.stopping or self.queued_bytes + len(data) > self.budget:
                self.counters.add(f"player.{self.name}.dropped_packets")
                self.counters.add(f"player.{self.name}.dropped_bytes", len(data))
                if now - self.last_overflow_log >= 1:
                    self.log.event("player_delivery_refused", player=self.name, failed=self.failed,
                                   queued_bytes=self.queued_bytes, refused_bytes=len(data))
                    self.last_overflow_log = now
                return False
            self.queue.append((data, now))
            self.queued_bytes += len(data)
            self.counters.maximum(f"player.{self.name}.queue_high_water_bytes", self.queued_bytes)
            self.condition.notify()
            return True

    def _writer(self):
        data, at = b"", 0
        try:
            while True:
                with self.condition:
                    self.condition.wait_for(lambda: self.stopping or bool(self.queue))
                    if self.stopping and not self.drain_on_close:
                        for data, _ in self.queue:
                            self.counters.add(f"player.{self.name}.shutdown_discard_bytes", len(data))
                        self.queue.clear()
                        self.queued_bytes = 0
                        return
                    if not self.queue:
                        return
                    data, queued_at = self.queue.popleft()
                    self.queued_bytes -= len(data)
                at = 0
                deadline = None if self.write_timeout is None else time.monotonic() + self.write_timeout
                while at < len(data):
                    if self.stopping and not self.drain_on_close:
                        self.counters.add(f"player.{self.name}.shutdown_discard_bytes", len(data) - at)
                        return
                    if deadline is not None and time.monotonic() > deadline:
                        raise TimeoutError(f"{self.name} pipe stalled for {self.write_timeout}s")
                    _, writable, _ = select.select([], [self.process.stdin.fileno()], [], 0.1)
                    if writable:
                        count = os.write(self.process.stdin.fileno(), data[at:])
                        if count <= 0:
                            raise RuntimeError(f"{self.name} player made no write progress")
                        at += count
                        self.counters.add(f"player.{self.name}.pipe_bytes_written", count)
                latency = (time.monotonic() - queued_at) * 1000
                self.counters.add(f"player.{self.name}.pipe_packets_written")
                self.counters.maximum(f"player.{self.name}.max_submit_to_pipe_ms", latency)
        except Exception as exc:
            with self.condition:
                self.failed = True
                self.counters.add(f"player.{self.name}.undelivered_on_failure_bytes", len(data) - at)
                for pending, _ in self.queue:
                    self.counters.add(f"player.{self.name}.undelivered_on_failure_bytes", len(pending))
                self.queue.clear()
                self.queued_bytes = 0
            self.log.error(f"deliver {self.name} player stdin", exc)
            self.counters.add(f"player.{self.name}.failures")
            self.process.terminate()

    def _stderr(self):
        try:
            for raw in self.process.stderr:
                self.log.event("player_stderr", player=self.name, message=raw.decode("utf-8", errors="replace").rstrip())
        except Exception as exc:
            self.log.error(f"read {self.name} player stderr", exc)
            self.counters.add(f"player.{self.name}.stderr_failures")

    def close(self, drain=True):
        with self.condition:
            self.drain_on_close = drain
            self.stopping = True
            self.condition.notify_all()
        self.writer.join(timeout=3)
        if self.writer.is_alive():
            raise RuntimeError(f"{self.name} player writer did not stop")
        self.process.stdin.close()
        try:
            code = self.process.wait(timeout=1)
        except subprocess.TimeoutExpired as exc:
            self.log.error(f"wait for {self.name} player exit; terminating", exc)
            self.process.terminate()
            try:
                code = self.process.wait(timeout=1)
            except subprocess.TimeoutExpired as timeout:
                self.log.error(f"terminate {self.name} player timed out; killing", timeout)
                self.process.kill()
                code = self.process.wait(timeout=1)
        self.stderr_reader.join(timeout=1)
        self.process.stderr.close()
        self.log.event("player_closed", player=self.name, exit_code=code)


class MediaOutputs:
    def __init__(self, log, counters, ffplay=None, capture_dir=None, player_factory=Player,
                 audio_backend="ffplay"):
        self.log, self.counters, self.ffplay = log, counters, ffplay
        self.capture_dir = Path(capture_dir) if capture_dir else None
        if self.capture_dir:
            self.capture_dir.mkdir(parents=True, exist_ok=False)
        self.players = {}
        self.captures = {}
        self.formats = {3: AudioFormat(48000, 2, 16), 4: AudioFormat(16000, 1, 16), 5: AudioFormat(16000, 1, 16)}
        self.format_sources = {3: "default until MD INIT", 4: "default until MD INIT", 5: "default until MD INIT"}
        self.player_factory = player_factory
        self.audio_backend = audio_backend
        self.format_generation = Counter()

    def configure(self, channel, audio_format):
        if audio_format != self.formats[channel]:
            self.stop(channel, close_player=True)
            self.format_generation[channel] += 1
        self.formats[channel] = audio_format
        self.format_sources[channel] = "MD INIT"

    def deliver(self, channel, data, now):
        if self.capture_dir:
            if channel not in self.captures:
                extension = "h264" if channel == 2 else f"{self.formats[channel].rate}-{self.formats[channel].channels}ch-{self.formats[channel].bits}bit.pcm"
                path = self.capture_dir / f"ch{channel}-{self.format_generation[channel]}.{extension}"
                self.captures[channel] = open(path, "xb")
                self.log.event("capture_opened", channel=channel, path=str(path), synchronous_file_io=True)
            self.captures[channel].write(data)
            self.counters.add(f"capture.ch{channel}.bytes", len(data))
        if self.ffplay:
            if channel not in self.players:
                name = {2: "video", 3: "media", 4: "tts", 5: "vr-reply"}[channel]
                command = ([self.ffplay, "-hide_banner", "-loglevel", "warning", "-nostats", "-autoexit",
                            "-window_title", "CarLife video", "-flags", "low_delay",
                            "-framedrop", "-probesize", "32768", "-analyzeduration", "0", "-f", "h264", "-i", "pipe:0"] if channel == 2
                           else self.formats[channel].command(self.ffplay, f"CarLife {name}"))
                if channel != 2 and self.audio_backend == "portaudio":
                    fmt = self.formats[channel]
                    command = [sys.executable, str(Path(__file__).with_name("pcm_sink.py")),
                               "--rate", str(fmt.rate), "--channels", str(fmt.channels),
                               "--bits", str(fmt.bits)]
                self.players[channel] = self.player_factory(name, command, self.log, self.counters,
                                                            budget=2 * 1024 * 1024 if channel == 2 else 128 * 1024)
            self.players[channel].submit(data, now)

    def video_player_closed(self):
        player = self.players.get(2)
        return player is not None and (player.failed or player.process.poll() is not None)

    def stop(self, channel, *, close_player=False):
        # Like headswap's Speakers.on, normal PCM STOP does not tear down the
        # sound-card stream. Already queued PCM finishes; the next same-format
        # stream uses the same ordered writer, without overlapping two players.
        if channel in self.players and (channel == 2 or close_player or self.audio_backend == "ffplay"):
            self.players.pop(channel).close(drain=channel != 2)
        if channel in self.captures:
            self.captures.pop(channel).close()
            self.format_generation[channel] += 1

    def close(self):
        with ExitStack() as cleanup:
            for channel in set(self.players) | set(self.captures):
                cleanup.callback(self.stop, channel, close_player=True)


def read_fixture(path):
    if Path(path).stat().st_size > 8 * 1024 * 1024:
        raise ValueError("microphone fixture must be at most 8 MiB")
    with wave.open(str(path), "rb") as source:
        if (source.getnchannels(), source.getsampwidth(), source.getframerate(), source.getcomptype()) != (1, 2, 16000, "NONE"):
            raise ValueError("fixture must be uncompressed WAV, 16000 Hz, mono, signed PCM16 little-endian")
        data = source.readframes(source.getnframes())
    if not data or len(data) % 2:
        raise ValueError("fixture must contain whole nonempty PCM16 samples")
    return data


class FixtureMic:
    def __init__(self, data, log, counters, policy="disabled", loop=False):
        self.data, self.log, self.counters, self.policy, self.loop = data, log, counters, policy, loop
        self.active = False
        self.exhausted = False
        self.offset = 0
        self.deadline = 0.0

    def gate(self, allowed, now, reason, restart=False):
        active = bool(allowed and self.policy == "md" and self.data)
        if active and (not self.active or restart):
            self.offset = 0
            self.exhausted = False
            self.deadline = now
            self.log.event("mic_fixture_started", reason=reason, rate=16000, channels=1, bits=16,
                           fixture_bytes=len(self.data), loop=self.loop)
        elif self.active and not active:
            self.log.event("mic_fixture_stopped", reason=reason, bytes_consumed=self.offset)
        self.active = active

    def take(self, now):
        if not self.active or self.exhausted or now < self.deadline:
            return None
        lateness = now - self.deadline
        if lateness > 0.04:
            self.log.event("mic_pacing_late", lateness_ms=lateness * 1000, policy="resume_without_burst")
            self.counters.add("mic.late_packets")
            self.deadline = now
        chunk = self.data[self.offset:self.offset + 640]
        self.offset += len(chunk)
        self.deadline += 0.020
        if self.offset == len(self.data):
            if self.loop:
                self.offset = 0
            else:
                self.exhausted = True
                self.log.event("mic_fixture_eof", bytes=len(self.data))
        # Fixed 20 ms packets, including a zero-padded final packet.
        return chunk.ljust(640, b"\0")
