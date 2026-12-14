#!/usr/bin/env python3
"""Unicorn test of the u5a-loader boot path against a full NOR image (as Boot0 would load it).

usage: emu_boot.py <u5a-nor.bin> <outdir-with-zImage/board.dtb/rootfs.erofs>
       emu_boot.py <u5a-loader-boot.img>  (small synthetic payloads, including SPI3 stalls)
Runs the clean image and four corrupted copies (flipped byte in each image, broken table) and checks:
clean -> kernel entry 0x41800000 with the three images byte-exact in DRAM, report stage 6;
corrupt -> GPR[2] = FEL flag and a watchdog SRST write, with the expected failure stage.
"""
from pathlib import Path
import runpy, struct, sys
from unicorn import *
from unicorn.arm_const import *

DRAM = {'zImage': 0x41800000, 'board.dtb': 0x43000000, 'rootfs.erofs': 0x43400000}
NOROFF = {'zImage': 0x80000, 'board.dtb': 0x460000, 'rootfs.erofs': 0x480000}
smoke = len(sys.argv) == 2
if smoke:
    image = runpy.run_path(str(Path(__file__).resolve().parents[1] / 'scripts/p2l-nor-image.py'))
    FILES = {name: bytes([i]) * 4096 for i, name in enumerate(DRAM, 1)}
    NOR, _ = image['assemble'](bytes(image['SIZE']), Path(sys.argv[1]).read_bytes(), FILES)
else:
    nor_path, d = sys.argv[1:3]
    NOR = Path(nor_path).read_bytes()
    FILES = {n: (Path(d) / n).read_bytes() for n in DRAM}


class LedSpi:
    """Model one SPI3 TX burst with a 64-byte FIFO and a selectable blocked phase."""
    def __init__(self, mu, stall):
        self.stall = stall
        self.tx = bytearray()
        self.used = 0
        self.started = False
        self.checked = False
        self.regs = {}
        mu.mem_map(0x04028000, 0x1000)
        mu.mem_write(0x02000154, struct.pack('<I', 0xa5b00cde))
        mu.mem_write(0x0200196c, struct.pack('<I', 0x00030003))
        mu.hook_add(UC_HOOK_MEM_WRITE | UC_HOOK_MEM_READ, self.hook,
                    begin=0x04028000, end=0x04028fff)

    def hook(self, uc, access, addr, size, value, data):
        assert not self.checked, 'SPI3 accessed after SPI0 startup'
        off = addr - 0x04028000
        if access == UC_MEM_WRITE:
            if off == 0x200:
                assert size == 1 and self.used < 64
                self.tx.append(value)
                self.used += 1
                return
            if off == 0x08 and value & (1 << 31):
                assert not self.started and self.used == 64
                assert value == 0x80002144 and self.regs[0x04] == 0x83
                assert all(self.regs[r] == 3072 for r in (0x30, 0x34, 0x38))
                self.started = True
            self.regs[off] = value
            return
        value = self.regs.get(off, 0)
        if off == 0x04:
            assert uc.mem_read(0x02000154, 4) == struct.pack('<I', 0xa5b66cde)
            assert uc.mem_read(0x0200196c, 4) == struct.pack('<I', 0x000b000b)
            assert uc.mem_read(0x0200194c, 4) == struct.pack('<I', 0x8100030b)
            if self.stall != 1:
                value &= ~(1 << 31)
        elif off == 0x1c:
            assert self.started
            if self.stall != 2:
                self.used = max(0, self.used - 17)
            value = self.used << 16
        elif off == 0x08 and self.stall != 3 and len(self.tx) == 3072:
            value &= ~(1 << 31)
        uc.mem_write(addr, struct.pack('<I', value))

    def check_before_nor(self, uc):
        assert uc.mem_read(0x3a038, 4) == struct.pack('<I', self.stall)
        assert uc.mem_read(0x02000154, 4) == struct.pack('<I', 0xa5b00cde)
        assert uc.mem_read(0x0200194c, 4) == bytes(4)
        # SPI0 has now enabled its own bus and reset bits.
        assert uc.mem_read(0x0200196c, 4) == struct.pack('<I', 0x00030003)
        frame = bytearray(3072)
        pixel = bytes(0xe0 if bit == '1' else 0x80 for bit in '00000000' '00001100' '00000000')
        frame[1500:1620] = pixel * 5
        assert self.tx == frame[:(3072, 0, 64, 3072)[self.stall]]
        self.checked = True


def run(nor, label, stall=0):
    mu = Uc(UC_ARCH_ARM, UC_MODE_ARM)
    mu.ctl_set_cpu_model(UC_CPU_ARM_CORTEX_A7)
    mu.mem_map(0x40000000, 0x4000000)
    mu.mem_map(0x00020000, 0x20000)
    for b in (0x02000000, 0x02001000, 0x02050000, 0x04025000, 0x04100000, 0x07090000):
        mu.mem_map(b, 0x1000)
    mu.mem_write(0x42000000, nor[0x10400:0x10400 + 0x3c000])     # what Boot0 copies from the TOC1
    led = LedSpi(mu, stall)
    st = {"cs": False, "cmd": [], "addr": None, "rx": [], "tx": [], "srst": False}
    regs = {}
    def fb(tx):
        c = st["cmd"]; c.append(tx)
        if c[0] == 0x9f:
            i = len(c) - 2
            return (0x0b4018 >> (16 - 8 * i)) & 0xff if 0 <= i < 3 else 0xff
        if c[0] == 0x03:
            if len(c) <= 4:
                if len(c) == 4: st["addr"] = (c[1] << 16) | (c[2] << 8) | c[3]
                return 0xff
            b = nor[st["addr"]]; st["addr"] += 1; return b
        raise RuntimeError("cmd 0x%02x" % c[0])
    def hook(uc, access, addr, size, value, data):
        if not led.checked:
            led.check_before_nor(uc)
        off = addr - 0x04025000
        if access == UC_MEM_WRITE:
            if off == 0x08:
                act = not (value & 0x80)
                if act and not st["cs"]: st["cmd"], st["addr"] = [], None
                st["cs"] = act
                if value & (1 << 31):
                    n = regs.get(0x30, 0); mtc = regs.get(0x34, 0)
                    assert st["cs"] and n <= 64 and len(st["tx"]) == mtc <= n, (n, mtc, len(st["tx"]))
                    st["rx"] += [fb(b) for b in st["tx"] + [0] * (n - mtc)]; st["tx"] = []; value &= ~(1 << 31)
            if off == 0x04: value &= ~(1 << 31)
            if off == 0x200: st["tx"].append(value & 0xff); return
            regs[off] = value
        else:
            if off == 0x300:
                b = [st["rx"].pop(0) for _ in range(min(size, len(st["rx"])))]
                v = sum(x << (8 * i) for i, x in enumerate(b))
            else:
                v = min(len(st["rx"]), 64) if off == 0x1c else regs.get(off, 0)
            uc.mem_write(addr, struct.pack('<I', v)[:size])
    mu.hook_add(UC_HOOK_MEM_WRITE | UC_HOOK_MEM_READ, hook, begin=0x04025000, end=0x04025fff)
    def wd(uc, access, addr, size, value, data):
        if addr == 0x020500a8 and value == 0x16aa0001:
            st["srst"] = True; uc.emu_stop()
    mu.hook_add(UC_HOOK_MEM_WRITE, wd, begin=0x020500a8, end=0x020500ab)
    tick = [0]
    def code(uc, addr, size, data):
        # Keep the simulated counter slow enough for the 20 ms LED deadline.
        tick[0] += 50 if led.checked else 2
        if addr == 0x41800000: uc.emu_stop(); return
        insn = struct.unpack('<I', uc.mem_read(addr, 4))[0]
        if insn & 0x0fffffff == 0x0e0e0f10: uc.reg_write(UC_ARM_REG_PC, addr + 4); return
        if insn & 0x0ff00fff == 0x0c500f0e:
            uc.reg_write(UC_ARM_REG_R0 + ((insn >> 12) & 15), tick[0] & 0xffffffff)
            uc.reg_write(UC_ARM_REG_R0 + ((insn >> 16) & 15), tick[0] >> 32)
            uc.reg_write(UC_ARM_REG_PC, addr + 4)
    mu.hook_add(UC_HOOK_CODE, code)
    mu.emu_start(0x42000000, 0x41800004, count=3_000_000 if smoke else 1_500_000_000)
    assert led.checked, 'loader did not reach SPI0'
    pc = mu.reg_read(UC_ARM_REG_PC)
    stage = struct.unpack('<I', mu.mem_read(0x3a008, 4))[0]
    gpr2 = struct.unpack('<I', mu.mem_read(0x07090108, 4))[0]
    exact = {n: bytes(mu.mem_read(DRAM[n], len(FILES[n]))) == FILES[n] for n in FILES}
    print("%-16s pc=0x%08x stage=0x%02x gpr2=0x%08x srst=%s r2=0x%08x dram_exact=%s"
          % (label, pc, stage, gpr2, st["srst"], mu.reg_read(UC_ARM_REG_R2), exact))
    return pc, stage, gpr2, st["srst"], exact, mu.reg_read(UC_ARM_REG_R2)

ok = True
for stall, label in enumerate(("clean", "LED reset stuck", "LED FIFO full", "LED XCH stuck") if smoke else ("clean",)):
    pc, stage, gpr2, srst, exact, r2 = run(NOR, label, stall)
    ok &= pc == 0x41800000 and stage == 6 and all(exact.values()) and r2 == 0x43000000 and not srst
for name, want in (("zImage", 0xF0), ("board.dtb", 0xF1), ("rootfs.erofs", 0xF2)):
    bad = bytearray(NOR); bad[NOROFF[name] + len(FILES[name]) // 2] ^= 0x40
    pc, stage, gpr2, srst, _, _ = run(bytes(bad), "corrupt " + name)
    ok &= srst and gpr2 == 0x5aa5a55a and stage == want and pc != 0x41800000
bad = bytearray(NOR); bad[0x470010] ^= 1
pc, stage, gpr2, srst, _, _ = run(bytes(bad), "corrupt table")
ok &= srst and gpr2 == 0x5aa5a55a and stage == 0xE2
print("EMU_BOOT_PASS" if ok else "EMU_BOOT_FAIL")
sys.exit(0 if ok else 1)
