/* Test the built adbd functions with simulated FunctionFS descriptors. */
#include <assert.h>
#include <errno.h>
#include <fcntl.h>
#include <stdbool.h>
#include <stdio.h>
#include <string.h>
#include <sys/types.h>

typedef struct usb_handle {
    int control, bulk_out, bulk_in, lock, notify;
} usb_handle;

#define USB_FFS_ADB_EP0 "ep0"
#define USB_FFS_ADB_OUT "ep1"
#define USB_FFS_ADB_IN "ep2"
#define FUNCTIONFS_CLEAR_HALT 1
#define D(...) ((void)0)

/* Only the descriptor metadata types are modeled; lifecycle functions below
 * are extracted from the patched pinned OE source, without rewriting them. */
#define cpu_to_le32(x) (x)
#define FUNCTIONFS_DESCRIPTORS_MAGIC 1
#define FUNCTIONFS_DESCRIPTORS_MAGIC_V2 2
#define FUNCTIONFS_HAS_FS_DESC 1
#define FUNCTIONFS_HAS_HS_DESC 2
#define FUNCTIONFS_HAS_SS_DESC 4
#define FUNCTIONFS_HAS_MS_OS_DESC 8
struct descriptor_header { int magic, length, flags, fs_count, hs_count; };
struct desc_v1 { struct descriptor_header header; int fs_descs, hs_descs; };
struct desc_v2 {
    struct descriptor_header header;
    int fs_count, hs_count, ss_count, os_count, fs_descs, hs_descs, ss_descs;
    int os_header, os_desc, os_prop_header;
    struct { int guid; } os_prop_values;
};
static const int fs_descriptors, hs_descriptors, ss_descriptors;
static const int os_desc_header, os_desc_compat, os_prop_header, os_desc_guid;
static const char strings[3];
static bool live[256], gadget_bound;
static int next_fd, descriptor_writes, notifications;
static bool fail_out, fail_in, fail_descriptor, short_descriptor, short_strings;

static int adb_open(const char *path, int flags)
{
    (void)flags;
    if ((!strcmp(path, "ep1") && fail_out) || (!strcmp(path, "ep2") && fail_in)) {
        errno = EIO;
        return -1;
    }
    assert(next_fd < 256);
    live[next_fd] = true;
    return next_fd++;
}

static ssize_t adb_write(int fd, const void *bytes, size_t count)
{
    (void)bytes;
    assert(live[fd]);
    if (fail_descriptor) { errno = EIO; return -1; }
    descriptor_writes++;
    if ((short_descriptor && count == sizeof(struct desc_v2)) ||
        (short_strings && count == sizeof(strings))) return (ssize_t)count - 1;
    return (ssize_t)count;
}

static int adb_close(int fd)
{
    assert(fd >= 0 && live[fd]);
    live[fd] = false;
    if (fd == 0) gadget_bound = false; /* Last ep0 close resets FunctionFS. */
    return 0;
}

static int ioctl(int fd, unsigned long request)
{
    (void)request;
    assert(live[fd]);
    return 0;
}

static void adb_mutex_lock(int *lock) { assert(!*lock); *lock = 1; }
static void adb_mutex_unlock(int *lock) { assert(*lock); *lock = 0; }
static void adb_cond_signal(int *condition) { (void)condition; notifications++; }

/* PRODUCTION_FUNCTIONS */

int main(void)
{
    usb_handle h = {.control = -1, .bulk_out = -1, .bulk_in = -1};
    assert(init_functionfs(&h) == 0);
    assert(h.control == 0 && descriptor_writes == 2);
    gadget_bound = true;
    for (int attempt = 0; attempt < 10; attempt++) {
        usb_ffs_kick(&h);
        assert(h.control == 0 && live[0] && gadget_bound);
        assert(h.bulk_out == -1 && h.bulk_in == -1);
        assert(init_functionfs(&h) == 0);
        assert(descriptor_writes == 2); /* No duplicate descriptor writes. */
    }
    assert(notifications == 10);
    usb_ffs_kick(&h);
    fail_out = true;
    assert(init_functionfs(&h) == -1 && h.control == 0 && live[0]);
    fail_out = false;
    fail_in = true;
    assert(init_functionfs(&h) == -1 && h.bulk_out == -1 && live[0]);
    fail_in = false;
    assert(init_functionfs(&h) == 0 && descriptor_writes == 2);
    usb_ffs_kick(&h);
    assert(adb_close(h.control) == 0);
    h.control = -1;
    fail_descriptor = true;
    assert(init_functionfs(&h) == -1 && h.control == -1);
    fail_descriptor = false;
    short_descriptor = true;
    assert(init_functionfs(&h) == -1 && h.control == -1);
    short_descriptor = false;
    short_strings = true;
    assert(init_functionfs(&h) == -1 && h.control == -1);
    for (int fd = 0; fd < next_fd; fd++) assert(!live[fd]);
    puts("PASS adbd reconnect retains ep0; endpoint setup errors close only owned descriptors");
    return 0;
}
