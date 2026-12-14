"""Native USB v2 framing, protobuf fields and HU input encoders.

Wire basis: reference/honda/{Tests/USBHandshakeReplay,Sources/CarLifeKit} and
reference/carlife-guide/headswap-protocol.md. One outer frame owns one whole
inner message, independently of USB transfer boundaries.
"""
from dataclasses import dataclass
import struct

MAX_MESSAGE = 67_108_864


class ProtocolError(ValueError):
    pass


@dataclass(frozen=True)
class Message:
    channel: int
    id: int
    payload: bytes = b""
    timestamp: int = 0

    def inner(self):
        size = header_size(self.channel)
        if len(self.payload) > MAX_MESSAGE - size or (size == 8 and len(self.payload) > 65535):
            raise ProtocolError("payload exceeds channel length limit")
        header = (struct.pack(">HHI", len(self.payload), 0, self.id) if size == 8
                  else struct.pack(">III", len(self.payload), self.timestamp, self.id))
        return header + self.payload

    def chunks(self):
        body = self.inner()
        yield struct.pack(">II", self.channel, len(body))
        for at in range(0, len(body), 16384):
            yield body[at:at + 16384]

    def wire(self):
        return b"".join(self.chunks())


def header_size(channel):
    if not 1 <= channel <= 7:
        raise ProtocolError(f"invalid channel {channel}")
    return 8 if channel in (1, 6) else 12


class USBDecoder:
    def __init__(self, max_message=8 * 1024 * 1024):
        if not 12 <= max_message <= MAX_MESSAGE:
            raise ValueError("max_message must be 12..67108864")
        self.max_message = max_message
        self.buffer = bytearray()

    def append(self, data):
        self.buffer.extend(data)
        messages = []
        at = 0
        while len(self.buffer) - at >= 8:
            channel, total = struct.unpack_from(">II", self.buffer, at)
            size = header_size(channel)
            if not size <= total <= self.max_message:
                raise ProtocolError(f"invalid outer size channel={channel} total={total}")
            if len(self.buffer) - at < 8 + total:
                break
            inner = at + 8
            if size == 8:
                length, _, msg_id = struct.unpack_from(">HHI", self.buffer, inner)
                timestamp = 0
            else:
                length, timestamp, msg_id = struct.unpack_from(">III", self.buffer, inner)
            if length != total - size:
                raise ProtocolError(f"outer/inner length mismatch channel={channel}: {total}/{length}")
            messages.append(Message(channel, msg_id, bytes(self.buffer[inner + size:inner + total]), timestamp))
            at += 8 + total
        if at:
            del self.buffer[:at]
        return messages

    def finish(self):
        if self.buffer:
            raise ProtocolError(f"truncated USB message: {len(self.buffer)} pending bytes")


def varint(value):
    if value < 0:
        value &= (1 << 64) - 1
    out = bytearray()
    while value > 127:
        out.append((value & 127) | 128)
        value >>= 7
    out.append(value)
    return bytes(out)


def pb(*fields):
    out = bytearray()
    for field, value in fields:
        if isinstance(value, str):
            value = value.encode("utf-8")
        if isinstance(value, bytes):
            out.extend(varint((field << 3) | 2) + varint(len(value)) + value)
        else:
            out.extend(varint(field << 3) + varint(value))
    return bytes(out)


def parse_pb(data):
    at = 0
    fields = {}

    def read_varint():
        nonlocal at
        value = 0
        for shift in range(0, 70, 7):
            if at == len(data):
                raise ProtocolError("truncated protobuf varint")
            byte = data[at]
            at += 1
            if shift == 63 and byte > 1:
                raise ProtocolError("protobuf varint overflow")
            value |= (byte & 127) << shift
            if not byte & 128:
                return value
        raise ProtocolError("protobuf varint overflow")

    while at < len(data):
        tag = read_varint()
        field, wire = tag >> 3, tag & 7
        if field == 0:
            raise ProtocolError("protobuf field zero")
        if wire == 0:
            value = read_varint()
        elif wire in (1, 2, 5):
            length = read_varint() if wire == 2 else (8 if wire == 1 else 4)
            if length > len(data) - at:
                raise ProtocolError("truncated protobuf field")
            value = data[at:at + length]
            at += length
        else:
            raise ProtocolError(f"unsupported protobuf wire type {wire}")
        fields.setdefault(field, []).append(value)
    return fields


def number(fields, key, default=None):
    if key not in fields:
        if default is None:
            raise ProtocolError(f"missing protobuf integer field {key}")
        return default
    value = fields[key][-1]
    if not isinstance(value, int):
        raise ProtocolError(f"protobuf field {key} is not an integer")
    return value


def named_fields(data, schema):
    fields = parse_pb(data)
    result = {}
    for field, name in schema.items():
        if field in fields:
            value = fields[field][-1]
            result[name] = value.decode("utf-8") if isinstance(value, bytes) else value
    unknown = sorted(set(fields) - set(schema))
    if unknown:
        result["unmapped_field_numbers"] = unknown
    return result


def subscription(modules=(0, 1)):
    return pb((1, len(modules)), *((2, pb((1, module))) for module in modules))


def decode_subscription(data):
    fields = parse_pb(data)
    entries = []
    for value in fields.get(2, []):
        if not isinstance(value, bytes):
            raise ProtocolError("subscription entry must be a nested protobuf")
        entry = parse_pb(value)
        item = {"moduleID": number(entry, 1)}
        if 2 in entry:
            item["supportFlag"] = bool(number(entry, 2))
        entries.append(item)
    count = number(fields, 1)
    if count != len(entries):
        raise ProtocolError(f"subscription count mismatch {count}/{len(entries)}")
    return {"cnt": count, "entries": entries}


def decode_control(message):
    if message.id in (0x18043, 0x18045, 0x18046, 0x10044):
        return {"schema": "CarlifeSubscribeMobileCarLifeInfoList", **decode_subscription(message.payload)}
    if message.id == 0x10030:
        fields = parse_pb(message.payload)
        for key in (1, 2, 4, 5, 6):
            number(fields, key)
        if 3 not in fields or not isinstance(fields[3][-1], bytes):
            raise ProtocolError("next-turn requires roadName string")
        return {"schema": "CarlifeNaviNextTurnInfo", **named_fields(message.payload, {
            1: "action", 2: "nextTurn", 3: "roadName", 4: "totalDistance_m",
            5: "remainDistance_m", 6: "time_s"})}
    schemas = {
        # Deliberately omit token/other opaque identity fields from diagnostics.
        0x10004: {1: "os", 4: "brand", 13: "manufacturer", 14: "model", 19: "release",
                    20: "sdk", 21: "sdk_int", 24: "carlifeversion", 36: "systemVersion"},
        0x10008: {1: "width", 2: "height", 3: "fps"},
        0x10035: {1: "source", 2: "title", 3: "artist", 4: "album", 6: "duration_s", 8: "identifier"},
        0x10036: {1: "progressBar"},
        0x10002: {1: "matchStatus", 2: "echoed_major"},
        0x1004B: {1: "authenResult"},
    }
    if message.id in schemas:
        return named_fields(message.payload, schemas[message.id])
    return {"payload_bytes": len(message.payload)}


def touch(action, points, packed=False, width=1280, height=720):
    """points = [(id, x, y)], coordinates in negotiated video pixels."""
    masked = action & 255
    if masked not in (0, 1, 2, 3, 5, 6):
        raise ValueError("touch action must be Android DOWN/UP/MOVE/CANCEL/POINTER_DOWN/POINTER_UP")
    if not 1 <= len(points) <= (10 if packed else 2):
        raise ValueError("packed touch needs 1..10 points; protobuf needs 1..2")
    ids = [p[0] for p in points]
    if len(set(ids)) != len(ids) or any(not 0 <= p <= 9 for p in ids):
        raise ValueError("touch IDs must be unique within 0..9")
    for _, x, y in points:
        if not (0 <= x < width and 0 <= y < height and x <= 65535 and y <= 65535):
            raise ValueError("touch coordinate outside negotiated video")
    if masked in (5, 6) and action >> 8 >= len(points):
        raise ValueError("pointer action index is outside points")
    if packed:
        payload = struct.pack(">I", action) + b"".join(struct.pack(">BHH", *p) for p in points)
    else:
        if ids != list(range(len(points))):
            raise ValueError("protobuf point IDs must be 0, then 1")
        payload = pb((1, action), (2, points[0][1]), (3, points[0][2]))
        if len(points) == 2:
            payload += pb((4, points[1][1]), (5, points[1][2]))
    return Message(6, 425998 if packed else 425985, payload)


def annexb_types(data):
    # A 4-byte prefix also contains a 3-byte prefix; advance over the matched one.
    types = []
    at = 0
    while at + 3 < len(data):
        size = 4 if data[at:at + 4] == b"\x00\x00\x00\x01" else (3 if data[at:at + 3] == b"\x00\x00\x01" else 0)
        if size and at + size < len(data):
            types.append(data[at + size] & 31)
            at += size + 1
        else:
            at += 1
    return types
