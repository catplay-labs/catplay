"""HU 2.0 state machine; transport and media sinks are injectable offline."""
from dataclasses import asdict
import heapq
import time

from .media import AudioFormat, Counters, FixtureMic, MediaOutputs
from .protocol import (Message, ProtocolError, USBDecoder, annexb_types, decode_control,
                       decode_subscription, number, parse_pb, pb, subscription, touch)


def write_message(transport, message, counters):
    for chunk in message.chunks():
        at = 0
        while at < len(chunk):
            count = transport.write(chunk[at:])
            if not 0 < count <= len(chunk) - at:
                raise RuntimeError(f"USB write made invalid progress {count}/{len(chunk) - at}")
            at += count
            counters.add("usb.tx_bytes", count)
    counters.add(f"tx.ch{message.channel}.packets")
    counters.add(f"tx.ch{message.channel}.payload_bytes", len(message.payload))
    counters.add(f"tx.id_{message.id:08x}.packets")


class HUSession:
    def __init__(self, transport, log, *, fixture=b"", mic_policy="disabled", fixture_loop=False,
                 ffplay=None, capture_dir=None, width=1280, height=720, fps=30, clock=time.monotonic,
                 counters=None, outputs=None, identity="Mac CarLife HU", audio_backend="ffplay"):
        self.transport, self.log, self.clock = transport, log, clock
        self.counters = counters if counters is not None else Counters()
        self.outputs = outputs if outputs is not None else MediaOutputs(
            log, self.counters, ffplay, capture_dir, audio_backend=audio_backend)
        self.mic = FixtureMic(fixture, log, self.counters, mic_policy, fixture_loop)
        self.width, self.height, self.fps = width, height, fps
        self.identity = identity
        self.state = "new"
        self.started_at = clock()
        self.start_video_at = None
        self.voice_command_at = None
        self.device = None
        self.record_requested = False
        self.vr_active = False
        self.mic_role = 0 if fixture and mic_policy == "md" else 2
        self.scheduled = []
        self.schedule_sequence = 0
        self.stopping = False
        self.awaiting_video_keyframe = False
        self.audio = {}
        self.video = {"access_units_received": 0, "bytes": 0, "heartbeats": 0,
                      "decoded_frame_count": None, "rendered_frame_count": None,
                      "signaled_format": None}
        self.video_first_at = None
        self.window_at = clock()
        self.window_video_count = 0

    def send(self, message):
        write_message(self.transport, message, self.counters)
        if message.channel in (1, 6) and message.id not in (425985, 425998):
            fields = decode_control(message) if message.channel == 1 else {"payload_bytes": len(message.payload)}
            self.log.event("control_tx", channel=message.channel, id=f"0x{message.id:08x}", decoded=fields)

    def start(self):
        self.send(Message(1, 0x18001, pb((1, 2), (2, 0))))
        self.state = "await_match"
        self.log.event("hu_version_sent", major=2, minor=0, width=self.width, height=self.height, requested_fps=self.fps)

    def _after_match(self):
        # heads­wap 5681f806: 0 is turn-by-turn, 2 is media metadata.
        self.send(Message(1, 0x18043, subscription((0, 2))))
        self.send(Message(1, 0x18003, pb((1, "macOS"), (4, "Mac CarLife Host"), (13, "Local test HU"),
                                      (14, self.identity), (24, "2.0"))))
        # All required CarlifeStatisticsInfo fields. CUID is a local test identity.
        self.send(Message(1, 0x18027, pb((1, self.identity), (2, "2.0"), (3, 1),
                                      (4, "20772104"), (5, 1), (6, 0), (7, 0))))
        self.send(Message(1, 0x18007, pb((1, self.width), (2, self.height), (3, self.fps))))
        self.state = "await_init"

    def _features(self):
        entries = [("MULTI_TOUCH", 1), ("VOICE_WAKEUP", 1),
                   ("VOICE_MIC", 0 if self.mic.policy == "md" and self.mic.data else 2),
                   ("MEDIA_SAMPLE_RATE", 1), ("CONTENT_ENCRYPTION", 0)]
        self.send(Message(1, 0x18052, pb((1, len(entries)),
                                      *((2, pb((1, name), (2, value))) for name, value in entries))))

    def _gate_mic(self, reason, restart=False):
        self.mic.gate((self.record_requested or self.vr_active) and self.mic_role == 0,
                      self.clock(), reason, restart)

    def _module_status(self, data):
        fields = parse_pb(data)
        entries = fields.get(2, [])
        if number(fields, 1) != len(entries):
            raise ProtocolError("module status count does not match entries")
        decoded = []
        for value in entries:
            if not isinstance(value, bytes):
                raise ProtocolError("module status entry is not a nested message")
            entry = parse_pb(value)
            module, status = number(entry, 1), number(entry, 2)
            decoded.append({"moduleID": module, "statusID": status})
            if module == 4:
                self.vr_active = status == 1
            elif module == 6:
                self.mic_role = status
        self.log.event("module_status", entries=decoded)
        self._gate_mic("MD module status")

    def receive(self, message, read_return_at=None):
        now = self.clock()
        self.counters.add(f"rx.ch{message.channel}.packets")
        self.counters.add(f"rx.ch{message.channel}.payload_bytes", len(message.payload))
        self.counters.add(f"rx.id_{message.id:08x}.packets")
        if read_return_at is not None:
            self.counters.maximum("usb.max_read_return_to_dispatch_ms", (now - read_return_at) * 1000)
        if message.channel == 1:
            decoded = decode_control(message)
            self.log.event("control_rx", channel=1, id=f"0x{message.id:08x}", decoded=decoded)
            if message.id == 0x10002:
                if number(parse_pb(message.payload), 1) != 1:
                    raise ProtocolError("MD rejected HU 2.0 version")
                if self.state == "await_match":
                    self._after_match()
            elif message.id == 0x10004:
                self.device = decoded
            elif message.id == 0x10008:
                if self.state != "await_init":
                    raise ProtocolError(f"INIT_DONE received in state {self.state}")
                fields = parse_pb(message.payload)
                width, height, fps = number(fields, 1), number(fields, 2), number(fields, 3)
                if not (1 <= width <= 4096 and 1 <= height <= 4096 and 1 <= fps <= 120):
                    raise ProtocolError("invalid signaled video dimensions/frame rate")
                self.width, self.height, self.fps = width, height, fps
                self.video["signaled_format"] = {"width": width, "height": height, "fps": fps,
                                                  "codec": "H264 Annex-B", "source": "MD INIT_DONE"}
                self.send(Message(1, 0x18009))
                self.start_video_at = now
                self.state = "streaming"
                self.log.event("video_start_requested", width=width, height=height, signaled_fps=fps)
            elif message.id == 0x10044:
                info = decode_subscription(message.payload)
                supported = tuple(e["moduleID"] for e in info["entries"] if e.get("supportFlag", False))
                if supported:
                    self.send(Message(1, 0x18045, subscription(supported)))
            elif message.id == 0x10051:
                self._features()
            elif message.id == 0x10038:
                self.send(Message(1, 0x18025))
            elif message.id == 0x1004B and not number(parse_pb(message.payload), 1):
                raise ProtocolError("MD did not accept test HU")
            elif message.id in (0x10022, 0x10024):
                self.record_requested = True
                if self.voice_command_at is not None:
                    self.log.event("voice_record_response", command_to_record_signal_ms=(now - self.voice_command_at) * 1000,
                                   measures="HU command write to MD record signal; excludes voice recognition/playback")
                    self.voice_command_at = None
                self._gate_mic(f"MD record start {message.id:#x}", restart=True)
            elif message.id == 0x10023:
                self.record_requested = self.vr_active = False
                self._gate_mic("MD record end")
            elif message.id == 0x10026:
                self._module_status(message.payload)
        elif message.channel == 2:
            if message.id not in (0x20001, 0x20002):
                self.log.event("unhandled_video_message", id=f"0x{message.id:08x}", bytes=len(message.payload))
            elif not message.payload:
                self.video["heartbeats"] += 1
            else:
                nal_types = annexb_types(message.payload)
                if not nal_types:
                    raise ProtocolError("video payload has no Annex-B start code")
                self.video["bytes"] += len(message.payload)
                if any(kind in (1, 5) for kind in nal_types):
                    self.video["access_units_received"] += 1
                    if self.video_first_at is None:
                        self.video_first_at = now
                        self.log.event("first_video_access_unit", nal_types=nal_types,
                                       start_to_first_video_ms=None if self.start_video_at is None else (now - self.start_video_at) * 1000)
                for kind in nal_types:
                    self.counters.add(f"video.nal_type_{kind}")
                if not self.awaiting_video_keyframe or 5 in nal_types:
                    self.awaiting_video_keyframe = False
                    self.outputs.deliver(2, message.payload, now)
                else:
                    self.counters.add("player.video.waiting_idr_packets")
        elif message.channel in (3, 4, 5):
            self._audio(message, now)

    def _audio(self, message, now):
        channel, msg_id = message.channel, message.id
        init_id, data_id = {3: (0x30001, 0x30006), 4: (0x40001, 0x40003), 5: (0x50002, 0x50003)}[channel]
        if msg_id == init_id:
            fields = parse_pb(message.payload)
            fmt = AudioFormat(number(fields, 1), number(fields, 2), number(fields, 3))
            if not (8000 <= fmt.rate <= 192000 and fmt.channels in (1, 2) and fmt.bits in (8, 16)):
                raise ProtocolError(f"unsupported explicit audio format {fmt}")
            self.outputs.configure(channel, fmt)
            self.audio.pop(channel, None)
            self.log.event("audio_init", channel=channel, format=asdict(fmt), sample_encoding="s16le" if fmt.bits == 16 else "u8")
        elif msg_id == data_id:
            fmt = self.outputs.formats[channel]
            if len(message.payload) % fmt.frame_bytes:
                self.counters.add(f"audio.ch{channel}.invalid_partial_sample_packets")
                raise ProtocolError(f"Ch{channel} PCM payload is not a whole number of samples")
            duration = len(message.payload) / fmt.bytes_per_second
            lane = self.audio.setdefault(channel, {"format": asdict(fmt), "bytes": 0, "packets": 0,
                                                   "pcm_duration_s": 0.0, "base_at": now - duration,
                                                   "last_at": now, "arrival_gap_indications": 0,
                                                   "arrival_minus_pcm_duration_s": 0.0,
                                                   "max_abs_arrival_minus_pcm_duration_s": 0.0,
                                                   "first_sender_timestamp_raw": message.timestamp,
                                                   "last_sender_timestamp_raw": message.timestamp})
            if now - lane["last_at"] > max(0.25, duration * 3):
                lane["arrival_gap_indications"] += 1
                self.log.event("audio_arrival_gap_indication", channel=channel, gap_s=now - lane["last_at"],
                               known_packet_loss=False)
            lane["bytes"] += len(message.payload)
            lane["packets"] += 1
            lane["pcm_duration_s"] += duration
            drift = now - lane["base_at"] - lane["pcm_duration_s"]
            lane["arrival_minus_pcm_duration_s"] = drift
            lane["max_abs_arrival_minus_pcm_duration_s"] = max(lane["max_abs_arrival_minus_pcm_duration_s"], abs(drift))
            lane["last_at"] = now
            lane["last_sender_timestamp_raw"] = message.timestamp
            self.counters.add(f"audio.ch{channel}.packet_size_{len(message.payload)}")
            if channel == 3 and len(message.payload) != 4096:
                self.counters.add("audio.ch3.non4096_packets")
            self.outputs.deliver(channel, message.payload, now)
        elif msg_id in (0x30002, 0x30003, 0x40002, 0x50004, 0x50006):
            self.outputs.stop(channel)
            self.audio.pop(channel, None)
            self.log.event("audio_stop", channel=channel, id=f"0x{msg_id:08x}")
        else:
            self.log.event("unhandled_audio_message", channel=channel, id=f"0x{msg_id:08x}", bytes=len(message.payload))

    def tick(self):
        now = self.clock()
        if self.state == "streaming" and self.outputs.video_player_closed():
            self.outputs.stop(2)
            self.awaiting_video_keyframe = True
            # Checked CarLife VIDEO_RESET: device requests a new CarPlay IDR.
            self.send(Message(1, 0x1800b))
            self.log.event("video_player_recovery_requested", requires="SPS/PPS + IDR")
        while self.scheduled and self.scheduled[0][0] <= now:
            _, _, message = heapq.heappop(self.scheduled)
            self.send(message)
        mic = self.mic.take(now)
        if mic is not None:
            self.send(Message(5, 0x58001, mic))

    def command(self, command):
        kind = command["command"]
        if kind == "status":
            return self.snapshot()
        if kind == "stop":
            self.stopping = True
            return {"stopping": True}
        if self.state != "streaming":
            raise ValueError(f"input requires negotiated streaming state, current={self.state}")
        if kind == "voice":
            active = command.get("active", True)
            if not isinstance(active, bool):
                raise ValueError("voice active must be boolean")
            self.send(Message(1, 0x18028, pb((1, 4), (2, 1 if active else 0))))
            if active:
                self.voice_command_at = self.clock()
            return {"voice_requested": active, "mic_requires_MD_record_or_VR_role": True}
        if kind == "key":
            code = int(command["code"])
            if not 0 <= code <= 65535:
                raise ValueError("key code must fit u16")
            self.send(Message(6, 0x68008, pb((1, code))))
        elif kind == "touch":
            self.send(touch(int(command["action"]), command["points"], bool(command.get("packed", False)), self.width, self.height))
        elif kind == "swipe":
            start, end = command.get("start", [100, self.height // 2]), command.get("end", [self.width - 100, self.height // 2])
            duration, steps = float(command.get("duration", 0.5)), int(command.get("steps", 30))
            if not (0 < duration <= 30 and 2 <= steps <= 600):
                raise ValueError("swipe duration must be (0,30] seconds and steps 2..600")
            if len(self.scheduled) + steps + 1 > 4096:
                raise ValueError("scheduled touch event limit reached")
            packed = bool(command.get("packed", False))
            now = self.clock()
            events = []
            for index in range(steps + 1):
                ratio = index / steps
                x = round(start[0] + (end[0] - start[0]) * ratio)
                y = round(start[1] + (end[1] - start[1]) * ratio)
                action = 0 if index == 0 else (1 if index == steps else 2)
                events.append((now + duration * ratio, touch(action, [(0, x, y)], packed, self.width, self.height)))
            for at, message in events:
                self.schedule_sequence += 1
                heapq.heappush(self.scheduled, (at, self.schedule_sequence, message))
        else:
            raise ValueError(f"unknown command {kind!r}")
        return {"accepted": kind}

    def snapshot(self):
        now = self.clock()
        elapsed = now - self.window_at
        count = self.video["access_units_received"]
        video = {**self.video, "received_access_units_per_s_window": (count - self.window_video_count) / elapsed if elapsed > 0 else None,
                 "window_duration_s": elapsed}
        self.window_at, self.window_video_count = now, count
        audio = {str(channel): {key: value for key, value in lane.items() if key not in ("base_at", "last_at")}
                 for channel, lane in self.audio.items()}
        return {"state": self.state, "elapsed_s": now - self.started_at, "device_info": self.device,
                "video": video, "audio": audio, "counters": self.counters.snapshot(),
                "audio_formats": {str(channel): {**asdict(fmt), "source": self.outputs.format_sources[channel]}
                                  for channel, fmt in self.outputs.formats.items()},
                "mic": {"policy": self.mic.policy, "role": self.mic_role, "record_requested": self.record_requested,
                        "vr_active": self.vr_active, "fixture_active": self.mic.active, "fixture_exhausted": self.mic.exhausted},
                "measurement_limits": {"audio_drift": "arrival elapsed minus received PCM duration; not playout latency",
                                       "wire_loss": "not measurable without sender sequence/counters",
                                       "video_rate": "received H264 messages containing VCL NAL; not decoded or displayed fps",
                                       "latency": "read-return to dispatch / submit to pipe / command to record signal only"}}


def run_session(session, duration, *, control=None, swipe_interval=0, handshake_timeout=15, stats_interval=1):
    decoder = USBDecoder()
    start = session.clock()
    next_stats = start + stats_interval
    next_swipe = start
    session.start()
    try:
        while not session.stopping and session.clock() - start < duration:
            now = session.clock()
            if session.state != "streaming" and now - start > handshake_timeout:
                raise TimeoutError(f"HU handshake timed out in {session.state} after {handshake_timeout}s")
            if control:
                control.drain(session.command)
            if swipe_interval and session.state == "streaming" and now >= next_swipe:
                session.command({"command": "swipe", "packed": session.schedule_sequence % 2 == 1})
                next_swipe = now + swipe_interval
            session.tick()
            wait_ms = 20
            if session.mic.active and not session.mic.exhausted:
                wait_ms = max(1, min(wait_ms, int((session.mic.deadline - session.clock()) * 1000)))
            data = session.transport.read(wait_ms)
            read_return_at = session.clock()
            if data is not None:
                if not data:
                    decoder.finish()
                    raise EOFError("transport closed before requested run duration")
                session.counters.add("usb.rx_bytes", len(data))
                for message in decoder.append(data):
                    session.receive(message, read_return_at)
            if session.clock() >= next_stats:
                session.log.event("stats", **session.snapshot())
                next_stats = session.clock() + stats_interval
    finally:
        try:
            session.outputs.close()
        finally:
            session.log.event("final_stats", **session.snapshot())
