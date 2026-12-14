"""Small ctypes libusb boundary. No USB call occurs at import time.

Only the selected accessory interface may be claimed/released. There are no
device reset, configuration, kernel-driver detach, or ADB operations here.
"""
import ctypes as C
from dataclasses import asdict, dataclass
from pathlib import Path
import time

U8, U16, I32 = C.c_uint8, C.c_uint16, C.c_int
PTR = C.c_void_p
DEFAULT_ID = (0x1D6B, 0x0104)
ACCESSORY_ID = (0x18D1, 0x2D01)
ACCESSORY_CLASS = (0xFF, 0xFF, 0)
ADB_CLASS = (0xFF, 0x42, 1)
LIBRARY_PATHS = ("/opt/homebrew/lib/libusb-1.0.dylib", "/usr/local/lib/libusb-1.0.dylib",
                 "/usr/lib/x86_64-linux-gnu/libusb-1.0.so.0", "/usr/lib/aarch64-linux-gnu/libusb-1.0.so.0")


class USBError(RuntimeError):
    def __init__(self, operation, code, name):
        super().__init__(f"{operation}: {name} ({code})")
        self.code = code
        self.operation = operation


class DeviceDescriptor(C.Structure):
    _fields_ = [("bLength", U8), ("bDescriptorType", U8), ("bcdUSB", U16),
                ("bDeviceClass", U8), ("bDeviceSubClass", U8), ("bDeviceProtocol", U8),
                ("bMaxPacketSize0", U8), ("idVendor", U16), ("idProduct", U16),
                ("bcdDevice", U16), ("iManufacturer", U8), ("iProduct", U8),
                ("iSerialNumber", U8), ("bNumConfigurations", U8)]


class EndpointDescriptor(C.Structure):
    _fields_ = [("bLength", U8), ("bDescriptorType", U8), ("bEndpointAddress", U8),
                ("bmAttributes", U8), ("wMaxPacketSize", U16), ("bInterval", U8),
                ("bRefresh", U8), ("bSynchAddress", U8), ("extra", PTR), ("extra_length", I32)]


class InterfaceDescriptor(C.Structure):
    _fields_ = [("bLength", U8), ("bDescriptorType", U8), ("bInterfaceNumber", U8),
                ("bAlternateSetting", U8), ("bNumEndpoints", U8), ("bInterfaceClass", U8),
                ("bInterfaceSubClass", U8), ("bInterfaceProtocol", U8), ("iInterface", U8),
                ("endpoint", C.POINTER(EndpointDescriptor)), ("extra", PTR), ("extra_length", I32)]


class Interface(C.Structure):
    _fields_ = [("altsetting", C.POINTER(InterfaceDescriptor)), ("num_altsetting", I32)]


class ConfigDescriptor(C.Structure):
    _fields_ = [("bLength", U8), ("bDescriptorType", U8), ("wTotalLength", U16),
                ("bNumInterfaces", U8), ("bConfigurationValue", U8), ("iConfiguration", U8),
                ("bmAttributes", U8), ("MaxPower", U8), ("interface", C.POINTER(Interface)),
                ("extra", PTR), ("extra_length", I32)]


@dataclass(frozen=True)
class Endpoint:
    address: int
    attributes: int
    max_packet_size: int


@dataclass(frozen=True)
class Alternate:
    number: int
    alternate: int
    klass: int
    subclass: int
    protocol: int
    endpoints: tuple

    @property
    def signature(self):
        return self.klass, self.subclass, self.protocol


def select_accessory(alternates):
    adb_numbers = {a.number for a in alternates if a.signature == ADB_CLASS}
    candidates = [a for a in alternates if a.signature == ACCESSORY_CLASS and a.number not in adb_numbers]
    if len({a.number for a in candidates}) != 1:
        raise RuntimeError(f"expected one accessory interface number, found {sorted({a.number for a in candidates})}")
    # Only one alternate per interface may be active; prefer its default setting.
    defaults = [a for a in candidates if a.alternate == 0]
    candidates = defaults or candidates
    if len(candidates) != 1:
        raise RuntimeError(f"expected one unambiguous ff/ff/00 accessory alternate, found {len(candidates)}")
    alt = candidates[0]
    bulk = [e for e in alt.endpoints if e.attributes & 3 == 2]
    incoming = [e for e in bulk if e.address & 0x80]
    outgoing = [e for e in bulk if not e.address & 0x80]
    if len(incoming) != 1 or len(outgoing) != 1:
        raise RuntimeError(f"accessory interface {alt.number} needs one bulk IN and one bulk OUT")
    return alt, incoming[0].address, outgoing[0].address


def library_path(explicit=None):
    if explicit:
        if not Path(explicit).is_file():
            raise FileNotFoundError(explicit)
        return explicit
    return next((path for path in LIBRARY_PATHS if Path(path).is_file()), None)


class LibUSB:
    def __init__(self, logger, path=None):
        path = library_path(path)
        if path is None:
            raise RuntimeError("libusb library missing; on Mac install Homebrew libusb or pass --libusb")
        self.log = logger
        self.lib = C.CDLL(path)
        self._bind()
        self.context = PTR()
        self.check(self.lib.libusb_init(C.byref(self.context)), "libusb_init")

    def _bind(self):
        signatures = {
            "init": ([C.POINTER(PTR)], I32), "exit": ([PTR], None),
            "get_device_list": ([PTR, C.POINTER(C.POINTER(PTR))], C.c_ssize_t),
            "free_device_list": ([C.POINTER(PTR), I32], None),
            "get_device_descriptor": ([PTR, C.POINTER(DeviceDescriptor)], I32),
            "get_bus_number": ([PTR], U8), "get_device_address": ([PTR], U8),
            "get_device": ([PTR], PTR), "open": ([PTR, C.POINTER(PTR)], I32),
            "close": ([PTR], None),
            "get_string_descriptor_ascii": ([PTR, U8, PTR, I32], I32),
            "get_active_config_descriptor": ([PTR, C.POINTER(C.POINTER(ConfigDescriptor))], I32),
            "free_config_descriptor": ([C.POINTER(ConfigDescriptor)], None),
            "claim_interface": ([PTR, I32], I32), "release_interface": ([PTR, I32], I32),
            "set_interface_alt_setting": ([PTR, I32, I32], I32),
            "control_transfer": ([PTR, U8, U8, U16, U16, PTR, U16, C.c_uint], I32),
            "bulk_transfer": ([PTR, U8, PTR, I32, C.POINTER(I32), C.c_uint], I32),
            "error_name": ([I32], C.c_char_p),
        }
        for name, (args, result) in signatures.items():
            fn = getattr(self.lib, "libusb_" + name)
            fn.argtypes, fn.restype = args, result

    def check(self, result, operation):
        if result < 0:
            raise USBError(operation, result, self.lib.libusb_error_name(result).decode("ascii"))
        return result

    def close(self):
        if self.context:
            self.lib.libusb_exit(self.context)
            self.context = PTR()

    def _serial(self, handle, descriptor):
        if descriptor.iSerialNumber == 0:
            return None
        buffer = C.create_string_buffer(256)
        size = self.check(self.lib.libusb_get_string_descriptor_ascii(
            handle, descriptor.iSerialNumber, buffer, len(buffer)), "read USB serial")
        return buffer.raw[:size].decode("utf-8")

    def _info(self, dev, descriptor, serial):
        return {"vid": f"{descriptor.idVendor:04x}", "pid": f"{descriptor.idProduct:04x}",
                "bus": self.lib.libusb_get_bus_number(dev), "address": self.lib.libusb_get_device_address(dev),
                "serial": serial, "device_class": descriptor.bDeviceClass,
                "configurations": descriptor.bNumConfigurations}

    def _visit(self, ids, serial, callback):
        devices = C.POINTER(PTR)()
        count = self.check(self.lib.libusb_get_device_list(self.context, C.byref(devices)), "enumerate USB devices")
        try:
            for index in range(count):
                dev = devices[index]
                descriptor = DeviceDescriptor()
                self.check(self.lib.libusb_get_device_descriptor(dev, C.byref(descriptor)), "read device descriptor")
                if (descriptor.idVendor, descriptor.idProduct) not in ids:
                    continue
                handle = PTR()
                self.check(self.lib.libusb_open(dev, C.byref(handle)), "open selected VID/PID for serial/descriptor")
                retained = False
                try:
                    actual_serial = self._serial(handle, descriptor)
                    if serial is None or actual_serial == serial:
                        retained = callback(handle, self._info(dev, descriptor, actual_serial))
                finally:
                    if not retained:
                        self.lib.libusb_close(handle)
        finally:
            self.lib.libusb_free_device_list(devices, 1)

    def descriptors(self, handle):
        config = C.POINTER(ConfigDescriptor)()
        dev = self.lib.libusb_get_device(handle)
        self.check(self.lib.libusb_get_active_config_descriptor(dev, C.byref(config)), "read active configuration (no configuration change)")
        try:
            result = []
            for index in range(config.contents.bNumInterfaces):
                interface = config.contents.interface[index]
                for alt_index in range(interface.num_altsetting):
                    alt = interface.altsetting[alt_index]
                    endpoints = tuple(Endpoint(e.bEndpointAddress, e.bmAttributes, e.wMaxPacketSize)
                                      for e in alt.endpoint[:alt.bNumEndpoints])
                    result.append(Alternate(alt.bInterfaceNumber, alt.bAlternateSetting, alt.bInterfaceClass,
                                            alt.bInterfaceSubClass, alt.bInterfaceProtocol, endpoints))
            return result
        finally:
            self.lib.libusb_free_config_descriptor(config)

    def enumerate(self, serial=None, baseline_id=DEFAULT_ID):
        found = []

        def collect(handle, info):
            found.append({**info, "alternates": [asdict(a) for a in self.descriptors(handle)]})
            return False

        self._visit((baseline_id, ACCESSORY_ID), serial, collect)
        return found

    def open_selected(self, ids, serial=None):
        found = []

        def retain(handle, info):
            found.append((handle, info))
            return True

        try:
            self._visit(ids, serial, retain)
            if len(found) != 1:
                raise RuntimeError(f"expected exactly one selected USB device, found {len(found)}; use --serial")
            handle, info = found.pop()
            return USBHandle(self, handle, info)
        finally:
            for handle, _ in found:
                self.lib.libusb_close(handle)


class USBHandle:
    def __init__(self, backend, handle, info):
        self.backend, self.handle, self.info = backend, handle, info
        self.claimed = None
        self.ep_in = self.ep_out = None

    def claim_accessory(self):
        if (self.info["vid"], self.info["pid"]) != ("18d1", "2d01"):
            raise RuntimeError("bulk CarLife requires 18d1:2d01 accessory+ADB mode")
        alternates = self.backend.descriptors(self.handle)
        alt, ep_in, ep_out = select_accessory(alternates)
        self.backend.check(self.backend.lib.libusb_claim_interface(self.handle, alt.number),
                           f"claim accessory interface {alt.number} ff/ff/00")
        self.claimed = alt
        if alt.alternate:
            self.backend.check(self.backend.lib.libusb_set_interface_alt_setting(self.handle, alt.number, alt.alternate),
                               f"select accessory interface {alt.number} alternate {alt.alternate}")
        self.ep_in, self.ep_out = ep_in, ep_out
        self.backend.log.event("accessory_claimed", device=self.info, alternate=asdict(alt),
                               endpoint_in=ep_in, endpoint_out=ep_out,
                               adb_interface_numbers=[a.number for a in alternates if a.signature == ADB_CLASS])

    def control(self, direction, request, index=0, data=b"", size=0):
        buffer = C.create_string_buffer(size) if direction == 0xC0 else C.create_string_buffer(data)
        count = self.backend.check(self.backend.lib.libusb_control_transfer(
            self.handle, direction, request, 0, index, buffer,
            size if direction == 0xC0 else len(data), 2000), f"AOA control request {request} index {index}")
        if direction != 0xC0 and count != len(data):
            raise RuntimeError(f"short AOA string/control write {count}/{len(data)}")
        return buffer.raw[:count]

    def request_aoa(self, baseline_id=DEFAULT_ID):
        expected = tuple(f"{value:04x}" for value in baseline_id)
        if (self.info["vid"], self.info["pid"]) != expected:
            raise RuntimeError(f"AOA request requires selected baseline {expected[0]}:{expected[1]}")
        protocol = self.control(0xC0, 51, size=2)
        if len(protocol) != 2 or int.from_bytes(protocol, "little") < 1:
            raise RuntimeError(f"unsupported AOA protocol response {protocol.hex()}")
        identity = ("Mac CarLife Host", "CarLife", "CarLife HU simulator", "2.0",
                    "https://carlife.baidu.com", "Mac-HU-Simulator")
        for index, value in enumerate(identity):
            self.control(0x40, 52, index=index, data=value.encode() + b"\0")
        self.backend.log.event("aoa_identity_sent", protocol=int.from_bytes(protocol, "little"), device=self.info)
        self.control(0x40, 53)
        self.backend.log.event("aoa_start_requested", device=self.info)

    def read(self, timeout_ms=20):
        buffer = C.create_string_buffer(65536)
        transferred = I32()
        result = self.backend.lib.libusb_bulk_transfer(self.handle, self.ep_in, buffer, len(buffer),
                                                      C.byref(transferred), timeout_ms)
        if result != -7:  # Timeout is a normal poll result; any delivered prefix remains valid.
            self.backend.check(result, f"bulk IN endpoint {self.ep_in:#04x}")
        return buffer.raw[:transferred.value] if transferred.value else None

    def write(self, data):
        buffer = C.create_string_buffer(data)
        transferred = I32()
        result = self.backend.lib.libusb_bulk_transfer(self.handle, self.ep_out, buffer, len(data),
                                                      C.byref(transferred), 2000)
        if result == -7 and transferred.value:
            self.backend.log.event("usb_write_timeout_partial", endpoint=self.ep_out, bytes=transferred.value)
        else:
            self.backend.check(result, f"bulk OUT endpoint {self.ep_out:#04x}")
        return transferred.value

    def close(self):
        if not self.handle:
            return
        try:
            if self.claimed is not None:
                # claimed is assigned only after select_accessory + successful claim.
                assert self.claimed.signature == ACCESSORY_CLASS
                self.backend.check(self.backend.lib.libusb_release_interface(self.handle, self.claimed.number),
                                   f"release accessory interface {self.claimed.number}")
                self.claimed = None
        finally:
            self.backend.lib.libusb_close(self.handle)
            self.handle = None


def wait_for_accessory(backend, serial, timeout, baseline_id=DEFAULT_ID):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        try:
            devices = backend.enumerate(serial, baseline_id)
        except USBError as exc:
            if exc.code not in (-4, -5):
                raise
            backend.log.error("read descriptors during AOA re-enumeration; retrying within deadline", exc)
            time.sleep(0.2)
            continue
        accessory = [d for d in devices if (d["vid"], d["pid"]) == ("18d1", "2d01")]
        if len(accessory) == 1:
            backend.log.event("aoa_accessory_reappeared", device=accessory[0], claimed=False)
            return accessory[0]
        if len(accessory) > 1:
            raise RuntimeError("multiple accessory devices; provide a unique --serial")
        time.sleep(0.2)
    raise TimeoutError(f"18d1:2d01 serial={serial!r} did not reappear within {timeout}s")
