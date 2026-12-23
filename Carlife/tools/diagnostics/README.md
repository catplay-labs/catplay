# RTP ingress timing

[rtp-timing.c](rtp-timing.c) is a bounded, header-only ARMv7 diagnostic for
Linux. It was designed for Linux 4.9. Current LY2872 and LY8952 images use
Linux 7.3.6. The tool captures incoming IPv4/IPv6 UDP
packets on `wlan0` whose payload starts with an RTP v2 header, recording kernel
receive timestamps (`SCM_TIMESTAMPNS`) and userspace observation times
(`CLOCK_REALTIME`) separately along with ports, `ssrc`, RTP sequence/timestamp,
UDP payload length, and payload type. It saves no IP addresses or audio payload;
samples stay in bounded memory (up to 12,000 packets) and print as CSV after
capture.

## Build

```sh
zig cc -target arm-linux-musleabihf -mcpu=cortex_a7 -Os -static -s \
  -Wall -Wextra -Werror -Wno-sign-compare \
  Carlife/tools/diagnostics/rtp-timing.c -o /tmp/rtp-timing
```

The warning exception applies to musl's `CMSG_NXTHDR` macro. The legacy
`SCM_TIMESTAMPNS` (option `35`), `SO_RCVTIMEO` (option `20`, 1 s), and raw
`SYS_recvmsg` syscall retain compatibility with the original ARM32 kernel.

## Usage and CSV output

Deploy to the device and run as root (or with `CAP_NET_RAW`) while `wlan0` is
up. `SECONDS` is required and must be an integer in `1..60` (no default):

```sh
/tmp/rtp-timing 15 > /tmp/rtp.csv
```

The tool exits with an error if a 12,001st matching packet arrives during
capture or if kernel `SCM_TIMESTAMPNS` is absent. Keep CSV captures outside Git.
Stdout format:

```text
kernel_ns,user_ns,src_port,dst_port,ssrc,seq,rtp_timestamp,udp_payload_bytes,rtp_pt
```

## Interpreting captures

- Compare successive `kernel_ns` values to study arrival spacing. The delay
  from `kernel_ns` to `user_ns` includes scheduling of the capture process.
- Group packets by stream and check for late or reordered sequence numbers
  before interpreting a gap. A gap in this capture alone cannot prove Wi-Fi
  loss or show what the player actually rendered.
- The CarPlay player uses the RTP timestamp gap to limit loss concealment.
  This probe observes packets before decoding and cannot measure the number
  of replacement samples committed by the player.

For on-device system logs, CarLife diagnostic bundles and `openlife-trace`
timelines, see the [system console guide](../../system-web/README.md).
