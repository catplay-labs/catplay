# RTP ingress timing

`rtp-timing.c` is a bounded, header-only ARMv7 diagnostic for Linux 4.9. It
records kernel receive timestamps and userspace observation times separately,
RTP sequence/timestamp, ports, payload type and length. It saves no addresses
or audio payload. Samples stay in bounded memory and print after capture.

```sh
zig cc -target arm-linux-musleabihf -mcpu=cortex_a7 -Os -static -s \
  -Wall -Wextra -Werror -Wno-sign-compare \
  Carlife/tools/diagnostics/rtp-timing.c -o /tmp/rtp-timing
```

The warning exception applies to musl's `CMSG_NXTHDR` macro. The legacy
timestamp option and raw recvmsg are intentional: this kernel predates the
modern 64-bit-time ancillary ABI. Use CSV captures outside Git. Kernel arrival
timestamps exclude application scheduling delay, but cannot distinguish phone
transmit batching from buffering in the box's Wi-Fi chipset/driver.

The device-owning session controls deployment and capture. This tool does not
change process priorities, USB configuration or network services.
