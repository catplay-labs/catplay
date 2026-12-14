/* SPDX-License-Identifier: GPL-2.0 */
/* Userspace fixture executes the real driver against deterministic kernel APIs. */
#include <assert.h>
#include <errno.h>
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/types.h>

typedef uint8_t u8;
typedef long long loff_t;
#define __user
#define GFP_KERNEL 0
#define THIS_MODULE NULL
#define MISC_DYNAMIC_MINOR 1
#define SPI_MODE_0 0
#define SYS_RESTART 1
#define SYS_HALT 2
#define SYS_POWER_OFF 3
#define NOTIFY_DONE 0
#define container_of(ptr, type, member) ((type *)((char *)(ptr) - offsetof(type, member)))
#define MODULE_LICENSE(text)
#define module_spi_driver(driver) static void *registered_driver __attribute__((used)) = &driver

struct device { int unused; };
struct spi_device { struct device dev; unsigned int mode, bits_per_word, max_speed_hz; void *data; };
struct inode { int unused; };
struct file { void *private_data; };
struct mutex { int held; };
struct kref { unsigned int count; };
struct notifier_block { int (*notifier_call)(struct notifier_block *, unsigned long, void *); };
struct file_operations {
	void *owner;
	int (*open)(struct inode *, struct file *);
	ssize_t (*write)(struct file *, const char *, size_t, loff_t *);
	int (*release)(struct inode *, struct file *);
};
struct miscdevice { int minor; const char *name; const struct file_operations *fops; struct device *parent; unsigned int mode; };
struct of_device_id { const char *compatible; };
struct spi_driver {
	struct { const char *name; const struct of_device_id *of_match_table; bool suppress_bind_attrs; } driver;
	int (*probe)(struct spi_device *);
	void (*remove)(struct spi_device *);
};
static unsigned char sent[3072];
static int transfers, spi_error, error_logs, frees;
static bool compatible = true;
static struct notifier_block *reboot_notifier;
static struct miscdevice *registered_misc;
static void *kzalloc(size_t size, int flags) { return calloc(1, size); }
static void *kmalloc(size_t size, int flags) { return malloc(size); }
static void kfree(void *ptr) { if (ptr) frees++; free(ptr); }
static void kref_init(struct kref *refs) { refs->count = 1; }
static void kref_get(struct kref *refs) { assert(refs->count); refs->count++; }
static void kref_put(struct kref *refs, void (*release)(struct kref *)) { assert(refs->count); if (!--refs->count) release(refs); }
static void mutex_init(struct mutex *lock) { lock->held = 0; }
static void mutex_lock(struct mutex *lock) { assert(!lock->held); lock->held = 1; }
static void mutex_unlock(struct mutex *lock) { assert(lock->held); lock->held = 0; }
static int spi_setup(struct spi_device *spi) { assert(spi->mode == 0 && spi->bits_per_word == 8 && spi->max_speed_hz == 3125000); return 0; }
static int spi_write(struct spi_device *spi, const void *buffer, size_t size) { assert(size == sizeof(sent)); memcpy(sent, buffer, size); transfers++; return spi_error; }
#define dev_err_ratelimited(device, format, ...) (error_logs++)
#define dev_err(device, format, ...) (error_logs++)
static int nonseekable_open(struct inode *inode, struct file *file) { return 0; }
static int copy_from_user(void *out, const void *in, size_t size) { memcpy(out, in, size); return 0; }
static bool of_machine_is_compatible(const char *name) { assert(!strcmp(name, "p2l,ly2872-v851s")); return compatible; }
static int register_reboot_notifier(struct notifier_block *notifier) { assert(!reboot_notifier); reboot_notifier = notifier; return 0; }
static int unregister_reboot_notifier(struct notifier_block *notifier) { assert(reboot_notifier == notifier); reboot_notifier = NULL; return 0; }
static int misc_register(struct miscdevice *misc) { assert(!registered_misc); registered_misc = misc; return 0; }
static void misc_deregister(struct miscdevice *misc) { assert(registered_misc == misc); registered_misc = NULL; }
static void spi_set_drvdata(struct spi_device *spi, void *data) { spi->data = data; }
static void *spi_get_drvdata(struct spi_device *spi) { return spi->data; }

#include "ly2872-led.c"

static void expect_rgb(unsigned char r, unsigned char g, unsigned char b)
{
	unsigned char expected[LY2872_LED_FRAME_SIZE];
	ly2872_led_encode(expected, r, g, b);
	assert(!memcmp(sent, expected, sizeof(sent)));
}

static struct file open_lease(void)
{
	struct file file = { .private_data = registered_misc };
	assert(!ly2872_led_open(NULL, &file));
	return file;
}

static void test_encoding(void)
{
	unsigned char frame[LY2872_LED_FRAME_SIZE];
	unsigned int n, led, channel, bit, i;
	for (n = 0; n < 256; n++) {
		unsigned char rgb[] = { n, 255 - n, n ^ 0xa5 };
		unsigned char grb[] = { rgb[1], rgb[0], rgb[2] };
		ly2872_led_encode(frame, rgb[0], rgb[1], rgb[2]);
		for (i = 0; i < LY2872_LED_DATA_OFFSET; i++) assert(frame[i] == 0);
		for (led = 0; led < 5; led++)
			for (channel = 0; channel < 3; channel++)
				for (bit = 0; bit < 8; bit++)
					assert(frame[LY2872_LED_DATA_OFFSET + led * 24 + channel * 8 + bit] ==
					       (grb[channel] & (0x80 >> bit) ? 0xe0 : 0x80));
		for (i = LY2872_LED_DATA_OFFSET + 5 * 24; i < sizeof(frame); i++) assert(frame[i] == 0);
	}
}

static void test_states_and_reboot(void)
{
	struct spi_device spi = { 0 };
	struct file boot, projection, second;
	struct ly2872_led *led;
	int before;
	assert(!ly2872_led_probe(&spi));
	led = spi.data;
	expect_rgb(0, 12, 0);
	boot = open_lease();
	assert(ly2872_led_write(&boot, "ready\n", 6, NULL) == 6);
	expect_rgb(0, 0, 12);
	assert(!ly2872_led_release(NULL, &boot));
	projection = open_lease();
	assert(ly2872_led_write(&projection, "bad", 3, NULL) == -EINVAL);
	before = transfers;
	assert(ly2872_led_write(&projection, "1\n", 2, NULL) == 2);
	assert(transfers == before + 1);
	expect_rgb(0, 0, 0);
	assert(ly2872_led_write(&projection, "1\n", 2, NULL) == 2);
	assert(led->projecting == 1);
	assert(ly2872_led_write(&projection, "ready\n", 6, NULL) == 6);
	expect_rgb(0, 0, 0);
	second = open_lease();
	assert(ly2872_led_write(&second, "1\n", 2, NULL) == 2);
	assert(led->projecting == 2);
	assert(!ly2872_led_release(NULL, &second));
	assert(led->projecting == 1);
	expect_rgb(0, 0, 0);
	assert(ly2872_led_write(&projection, "0\n", 2, NULL) == 2);
	expect_rgb(0, 0, 12);
	assert(ly2872_led_write(&projection, "1\n", 2, NULL) == 2);
	assert(ly2872_led_reboot(&led->reboot, SYS_HALT, NULL) == NOTIFY_DONE);
	assert(!led->rebooting);
	assert(ly2872_led_reboot(&led->reboot, SYS_RESTART, NULL) == NOTIFY_DONE);
	expect_rgb(12, 12, 0);
	before = transfers;
	assert(ly2872_led_write(&projection, "0\n", 2, NULL) == -ESHUTDOWN);
	assert(!ly2872_led_release(NULL, &projection));
	assert(transfers == before);
	expect_rgb(12, 12, 0);
	ly2872_led_remove(&spi);
	assert(!registered_misc && !reboot_notifier);
}

static void test_close_and_controller_remove(void)
{
	struct spi_device spi = { 0 };
	struct file lease;
	struct ly2872_led *led;
	int before, freed;
	assert(!ly2872_led_probe(&spi));
	led = spi.data;
	lease = open_lease();
	assert(ly2872_led_write(&lease, "ready\n", 6, NULL) == 6);
	assert(ly2872_led_write(&lease, "1\n", 2, NULL) == 2);
	assert(!ly2872_led_release(NULL, &lease));
	expect_rgb(0, 0, 12);
	lease = open_lease();
	assert(ly2872_led_write(&lease, "1\n", 2, NULL) == 2);
	before = transfers;
	freed = frees;
	ly2872_led_remove(&spi);
	assert(frees == freed && led->refs.count == 1);
	assert(ly2872_led_write(&lease, "1\n", 2, NULL) == -ENODEV);
	assert(!ly2872_led_release(NULL, &lease));
	assert(frees == freed + 3 && transfers == before);
}

static void test_transfer_errors_and_recovery(void)
{
	struct spi_device spi = { 0 };
	struct file lease, second;
	struct ly2872_led *led;
	int before;
	spi_error = -EIO;
	before = error_logs;
	assert(ly2872_led_probe(&spi) == -EIO);
	assert(error_logs == before + 1);
	assert(!registered_misc && !reboot_notifier);
	spi_error = 0;
	assert(!ly2872_led_probe(&spi));
	led = spi.data;
	lease = open_lease();
	spi_error = -EIO;
	before = error_logs;
	assert(ly2872_led_write(&lease, "ready\n", 6, NULL) == -EIO);
	assert(error_logs == before + 1);
	assert(!led->ready);
	spi_error = 0;
	assert(ly2872_led_write(&lease, "ready\n", 6, NULL) == 6);
	assert(led->ready);
	expect_rgb(0, 0, 12);
	spi_error = -EIO;
	before = error_logs;
	assert(ly2872_led_write(&lease, "1\n", 2, NULL) == -EIO);
	assert(error_logs == before + 1);
	assert(!led->projecting && !((struct ly2872_led_lease *)lease.private_data)->projecting);
	spi_error = 0;
	assert(ly2872_led_write(&lease, "1\n", 2, NULL) == 2);
	assert(led->projecting == 1);
	expect_rgb(0, 0, 0);
	spi_error = -EIO;
	before = error_logs;
	assert(ly2872_led_write(&lease, "0\n", 2, NULL) == -EIO);
	assert(error_logs == before + 1);
	assert(led->projecting == 1 && ((struct ly2872_led_lease *)lease.private_data)->projecting);
	spi_error = 0;
	assert(ly2872_led_write(&lease, "0\n", 2, NULL) == 2);
	assert(!led->projecting);
	expect_rgb(0, 0, 12);
	assert(ly2872_led_write(&lease, "1\n", 2, NULL) == 2);
	spi_error = -EIO;
	before = error_logs;
	assert(!ly2872_led_release(NULL, &lease));
	assert(error_logs == before + 1 && !led->projecting);
	spi_error = 0;
	second = open_lease();
	assert(ly2872_led_write(&second, "0\n", 2, NULL) == 2);
	expect_rgb(0, 0, 12);
	spi_error = -EIO;
	before = error_logs;
	assert(ly2872_led_reboot(&led->reboot, SYS_RESTART, NULL) == NOTIFY_DONE);
	assert(error_logs == before + 1);
	assert(!ly2872_led_release(NULL, &second));
	spi_error = 0;
	ly2872_led_remove(&spi);
	compatible = false;
	assert(ly2872_led_probe(&spi) == -ENODEV);
}

int main(void)
{
	test_encoding();
	test_states_and_reboot();
	test_close_and_controller_remove();
	test_transfer_errors_and_recovery();
	puts("LY2872 encoder and driver lifecycle tests passed");
	return 0;
}
