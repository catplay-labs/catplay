/* Header-only RTP timing probe for the ARMv7 Linux 4.9 device.
 * Use kernel receive timestamps, not time spent waiting for userspace to run.
 * Linux 4.9 ARM SCM_TIMESTAMPNS (35) has two 32-bit longs. Raw recvmsg avoids
 * the modern musl time64 ancillary conversion. No payloads or addresses saved.
 */
#include <arpa/inet.h>
#include <errno.h>
#include <linux/if_ether.h>
#include <linux/if_packet.h>
#include <net/if.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/syscall.h>
#include <time.h>
#include <unistd.h>
#if !defined(__linux__) || !defined(__arm__)
#error "This probe uses the ARM32 Linux legacy timestamp ABI."
#endif

struct sample {
    uint64_t kernel_ns, user_ns;
    uint32_t ssrc, stamp;
    uint16_t src, dst, seq, length;
    uint8_t pt;
};
static uint64_t clock_ns(clockid_t id) {
    struct timespec ts;
    if (clock_gettime(id, &ts)) { perror("RTP timing clock_gettime"); exit(1); }
    return (uint64_t)ts.tv_sec * 1000000000 + ts.tv_nsec;
}
static uint16_t be16(const unsigned char *p) { return (uint16_t)p[0] << 8 | p[1]; }
static uint32_t be32(const unsigned char *p) { return (uint32_t)be16(p) << 16 | be16(p + 2); }
int main(int argc, char **argv) {
    char *end;
    long seconds = argc == 2 ? strtol(argv[1], &end, 10) : 0;
    if (argc != 2 || *end || seconds < 1 || seconds > 60) {
        fprintf(stderr, "usage: rtp-timing SECONDS (1..60), wlan0 receive headers only\n"); return 1;
    }
    int fd = socket(AF_PACKET, SOCK_RAW, htons(ETH_P_ALL));
    if (fd < 0) { perror("RTP timing AF_PACKET socket"); return 1; }
    struct sockaddr_ll addr = { .sll_family = AF_PACKET, .sll_protocol = htons(ETH_P_ALL),
                               .sll_ifindex = (int)if_nametoindex("wlan0") };
    if (!addr.sll_ifindex || bind(fd, (struct sockaddr *)&addr, sizeof addr)) {
        perror("RTP timing bind wlan0"); return 1;
    }
    int one = 1;
    struct { int32_t sec, usec; } timeout = {1, 0};
    if (setsockopt(fd, SOL_SOCKET, 35, &one, sizeof one) ||
        setsockopt(fd, SOL_SOCKET, 20, &timeout, sizeof timeout)) {
        perror("RTP timing legacy timestamp/receive timeout"); return 1;
    }
    const size_t capacity = 12000;
    struct sample *samples = calloc(capacity, sizeof *samples);
    if (!samples) { perror("RTP timing sample allocation"); return 1; }
    size_t count = 0;
    uint64_t deadline = clock_ns(CLOCK_MONOTONIC) + seconds * UINT64_C(1000000000);
    while (clock_ns(CLOCK_MONOTONIC) < deadline) {
        unsigned char data[128];
        union { struct cmsghdr align; unsigned char bytes[128]; } control;
        struct sockaddr_ll from;
        struct iovec iov = { data, sizeof data };
        struct msghdr msg = { .msg_name = &from, .msg_namelen = sizeof from,
            .msg_iov = &iov, .msg_iovlen = 1, .msg_control = control.bytes,
            .msg_controllen = sizeof control.bytes };
        long n = syscall(SYS_recvmsg, fd, &msg, MSG_TRUNC);
        if (n < 0) {
            if (errno == EAGAIN || errno == EINTR) continue;
            perror("RTP timing recvmsg"); return 1;
        }
        uint64_t user_ns = clock_ns(CLOCK_REALTIME);
        if (from.sll_pkttype == PACKET_OUTGOING) continue;
        size_t size = (size_t)n < sizeof data ? (size_t)n : sizeof data, off = 0;
        if (size >= 42 && be16(data + 12) == 0x0800 && data[23] == 17 &&
            (be16(data + 20) & 0x1fff) == 0)
            off = 14 + (data[14] & 15) * 4;
        else if (size >= 74 && be16(data + 12) == 0x86dd && data[20] == 17)
            off = 54;
        if (!off || off + 20 > size || (data[off + 8] >> 6) != 2) continue;
        uint64_t kernel_ns = 0;
        for (struct cmsghdr *c = CMSG_FIRSTHDR(&msg); c; c = CMSG_NXTHDR(&msg, c)) {
            if (c->cmsg_level == SOL_SOCKET && c->cmsg_type == 35 &&
                c->cmsg_len >= CMSG_LEN(8)) {
                int32_t ts[2]; memcpy(ts, CMSG_DATA(c), sizeof ts);
                kernel_ns = (uint64_t)(uint32_t)ts[0] * 1000000000 + (uint32_t)ts[1];
            }
        }
        if (!kernel_ns) { fprintf(stderr, "RTP timing: kernel SCM_TIMESTAMPNS missing\n"); return 1; }
        if (count == capacity) { fprintf(stderr, "RTP timing sample capacity reached\n"); return 1; }
        unsigned char *rtp = data + off + 8;
        samples[count++] = (struct sample){kernel_ns, user_ns, be32(rtp + 8),
            be32(rtp + 4), be16(data + off), be16(data + off + 2), be16(rtp + 2),
            (uint16_t)(be16(data + off + 4) - 8), (uint8_t)(rtp[1] & 127)};
    }
    if (close(fd)) { perror("RTP timing close socket"); return 1; }
    puts("kernel_ns,user_ns,src_port,dst_port,ssrc,seq,rtp_timestamp,udp_payload_bytes,rtp_pt");
    for (size_t i = 0; i < count; ++i) {
        struct sample *s = samples + i;
        printf("%llu,%llu,%u,%u,%u,%u,%u,%u,%u\n", (unsigned long long)s->kernel_ns,
            (unsigned long long)s->user_ns, s->src, s->dst, s->ssrc, s->seq,
            s->stamp, s->length, s->pt);
    }
    free(samples);
    if (fflush(stdout)) { perror("RTP timing stdout"); return 1; }
    return 0;
}
