// SPDX-License-Identifier: GPL-2.0-only
#define _GNU_SOURCE
#include <linux/reboot.h>
#include <stdio.h>
#include <sys/syscall.h>
#include <unistd.h>

int main(int argc, char **argv)
{
    if (argc != 1) {
        fprintf(stderr, "Usage: %s\n", argv[0]);
        return 2;
    }

    /* BusyBox reboot via init would discard the mode and disarm FEL. */
    sync();
    syscall(SYS_reboot, LINUX_REBOOT_MAGIC1, LINUX_REBOOT_MAGIC2,
            LINUX_REBOOT_CMD_RESTART2, "usb");
    perror("p2l-reboot-fel: RESTART2 usb");
    return 1;
}
