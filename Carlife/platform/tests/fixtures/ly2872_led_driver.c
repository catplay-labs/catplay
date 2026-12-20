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
	void (*shutdown)(struct spi_device *);
};
#include "ly2872-led-frame.h"
static unsigned char sent[LY2872_LED_FRAME_SIZE];
static int transfers, spi_error, error_logs, frees;
static const char *machine = "p2l,ly2872-v851s";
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
static bool of_machine_is_compatible(const char *name) { return !strcmp(name, machine); }
static int register_reboot_notifier(struct notifier_block *notifier) { assert(!reboot_notifier); reboot_notifier = notifier; return 0; }
static int unregister_reboot_notifier(struct notifier_block *notifier) { assert(reboot_notifier == notifier); reboot_notifier = NULL; return 0; }
static int misc_register(struct miscdevice *misc) { assert(!registered_misc); registered_misc = misc; return 0; }
static void misc_deregister(struct miscdevice *misc) { assert(registered_misc == misc); registered_misc = NULL; }
static void spi_set_drvdata(struct spi_device *spi, void *data) { spi->data = data; }
static void *spi_get_drvdata(struct spi_device *spi) { return spi->data; }

/* One millisecond per jiffy. A running callback may requeue itself. */
struct work_struct { void (*run)(struct work_struct *); };
struct delayed_work { struct work_struct work; unsigned long due; };
static struct delayed_work *pending;
static unsigned long jiffies;
#define msecs_to_jiffies(ms) (ms)
#define jiffies_to_msecs(ticks) (ticks)
#define INIT_DELAYED_WORK(dwork, callback) ((dwork)->work.run = (callback))
#define to_delayed_work(w) container_of(w, struct delayed_work, work)

static bool schedule_delayed_work(struct delayed_work *work, unsigned long delay)
{
	assert(delay && (!pending || pending == work));
	if (pending)
		return false;
	work->due = jiffies + delay;
	pending = work;
	return true;
}

static void advance(unsigned int ms)
{
	unsigned long end = jiffies + ms;

	while (pending && pending->due <= end) {
		struct delayed_work *next = pending;

		pending = NULL;
		jiffies = next->due;
		next->work.run(&next->work);
	}
	jiffies = end;
}

static bool cancel_delayed_work_sync(struct delayed_work *work);

#include "ly2872-led.c"

static bool cancel_delayed_work_sync(struct delayed_work *work)
{
	struct ly2872_led *led = container_of(work, struct ly2872_led, animation);

	assert(!led->lock.held);
	if (!pending)
		return false;
	assert(pending == work);
	pending = NULL;
	/* Model a callback already dispatched but blocked on the device mutex. */
	work->work.run(&work->work);
	assert(!pending);
	return true;
}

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
	assert(LY2872_LED_DATA_OFFSET == 128);
	assert(sizeof(frame) == 128 + 5 * 24 + 128);
	for (n = 0; n < 256; n++) {
		unsigned char rgb[] = { n, 255 - n, n ^ 0xa5 };
		unsigned char grb[] = { rgb[1], rgb[0], rgb[2] };
		memset(frame, 0xff, sizeof(frame));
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
	struct file boot, session, second;
	struct ly2872_led *led;
	int before;

	assert(!ly2872_led_probe(&spi));
	led = spi.data;
	expect_rgb(0, 0, 0);
	advance(500);
	boot = open_lease();
	assert(ly2872_led_write(&boot, "ready\n", 6, NULL) == 6);
	assert(!ly2872_led_release(NULL, &boot));
	advance(250);
	expect_rgb(15, 4, 24);
	advance(750);
	expect_rgb(30, 8, 48);
	assert(!pending);
	session = open_lease();
	assert(ly2872_led_write(&session, "bad\n", 4, NULL) == -EINVAL);
	assert(ly2872_led_write(&session, "car\n", 4, NULL) == 4);
	advance(250);
	expect_rgb(15, 16, 48);
	advance(250);
	expect_rgb(0, 24, 48);
	before = transfers;
	advance(750);
	expect_rgb(0, 12, 24);
	assert(ly2872_led_write(&session, "car\n", 4, NULL) == 4);
	advance(750);
	expect_rgb(0, 0, 0);
	advance(1500);
	expect_rgb(0, 24, 48);
	assert(transfers == before + 96);
	assert(led->started == jiffies);

	/* Fade from half brightness; a second session must not restart it. */
	advance(750);
	assert(ly2872_led_write(&session, "1\n", 2, NULL) == 2);
	expect_rgb(0, 12, 24);
	advance(200);
	expect_rgb(0, 6, 12);
	second = open_lease();
	assert(ly2872_led_write(&second, "1\n", 2, NULL) == 2);
	assert(ly2872_led_write(&session, "1\n", 2, NULL) == 2);
	assert(led->projecting == 2);
	advance(200);
	expect_rgb(0, 0, 0);
	assert(!pending);
	before = transfers;
	assert(ly2872_led_write(&session, "car\n", 4, NULL) == 4);
	advance(3000);
	assert(transfers == before && !pending);
	assert(!ly2872_led_release(NULL, &second));
	advance(250);
	expect_rgb(0, 12, 24);
	advance(250);
	expect_rgb(0, 24, 48);
	assert(ly2872_led_write(&session, "0\n", 2, NULL) == 2);
	advance(250);
	expect_rgb(15, 16, 48);
	advance(250);
	expect_rgb(30, 8, 48);
	assert(!pending);
	assert(ly2872_led_write(&session, "car\n", 4, NULL) == 4);
	advance(100);
	assert(ly2872_led_reboot(&led->reboot, SYS_HALT, NULL) == NOTIFY_DONE);
	assert(!led->rebooting && pending);
	assert(ly2872_led_reboot(&led->reboot, SYS_RESTART, NULL) == NOTIFY_DONE);
	expect_rgb(12, 12, 0);
	assert(!pending);
	before = transfers;
	assert(ly2872_led_write(&session, "0\n", 2, NULL) == -ESHUTDOWN);
	assert(!ly2872_led_release(NULL, &session));
	assert(transfers == before);
	ly2872_led_remove(&spi);
	assert(!registered_misc && !reboot_notifier && !pending);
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
	advance(1500);
	assert(ly2872_led_write(&lease, "car\n", 4, NULL) == 4);
	advance(250);
	expect_rgb(15, 16, 48);
	assert(ly2872_led_write(&lease, "1\n", 2, NULL) == 2);
	advance(200);
	expect_rgb(8, 8, 24);
	assert(!ly2872_led_release(NULL, &lease));
	advance(250);
	expect_rgb(19, 8, 36);
	advance(250);
	expect_rgb(30, 8, 48);
	assert(!pending);
	lease = open_lease();
	assert(ly2872_led_write(&lease, "1\n", 2, NULL) == 2);
	before = transfers;
	freed = frees;
	ly2872_led_remove(&spi);
	assert(frees == freed && led->refs.count == 1 && !pending);
	assert(ly2872_led_write(&lease, "1\n", 2, NULL) == -ENODEV);
	assert(!ly2872_led_release(NULL, &lease));
	assert(frees == freed + 3 && transfers == before);
}

static void test_early_projection_and_shutdown(void)
{
	struct spi_device spi = { 0 };
	struct file lease;
	struct ly2872_led *led;
	int before;

	assert(!ly2872_led_probe(&spi));
	led = spi.data;
	lease = open_lease();
	advance(750);
	assert(ly2872_led_write(&lease, "1\n", 2, NULL) == 2);
	advance(400);
	expect_rgb(0, 0, 0);
	assert(!pending);
	assert(!ly2872_led_release(NULL, &lease));
	advance(500);
	expect_rgb(30, 8, 48);
	lease = open_lease();
	assert(ly2872_led_write(&lease, "car\n", 4, NULL) == 4);
	before = transfers;
	assert(ly2872_led_reboot(&led->reboot, SYS_POWER_OFF, NULL) == NOTIFY_DONE);
	ly2872_led_driver.shutdown(&spi);
	assert(!ly2872_led_release(NULL, &lease));
	assert(!pending && transfers == before);
	ly2872_led_remove(&spi);
}

static void test_transfer_errors_and_recovery(void)
{
	struct spi_device spi = { 0 };
	struct file lease;
	struct ly2872_led *led;
	int before;

	spi_error = -EIO;
	before = error_logs;
	assert(ly2872_led_probe(&spi) == -EIO);
	assert(error_logs == before + 1);
	assert(!registered_misc && !reboot_notifier && !pending);
	spi_error = 0;
	assert(!ly2872_led_probe(&spi));
	led = spi.data;
	lease = open_lease();
	advance(1500);
	assert(ly2872_led_write(&lease, "1\n", 2, NULL) == 2);
	advance(350);
	spi_error = -EIO;
	before = error_logs;
	advance(50);
	assert(error_logs > before && pending);
	spi_error = 0;
	advance(10);
	expect_rgb(0, 0, 0);
	assert(!pending);
	assert(!ly2872_led_release(NULL, &lease));
	advance(500);
	expect_rgb(30, 8, 48);
	spi_error = -EIO;
	before = error_logs;
	assert(ly2872_led_reboot(&led->reboot, SYS_RESTART, NULL) == NOTIFY_DONE);
	assert(error_logs == before + 1);
	spi_error = 0;
	ly2872_led_remove(&spi);
	machine = "p2l,unknown";
	assert(ly2872_led_probe(&spi) == -ENODEV);
}

int main(void)
{
	test_encoding();
	test_states_and_reboot();
	machine = "p2l,ly8952-v851s";
	test_states_and_reboot();
	test_close_and_controller_remove();
	test_early_projection_and_shutdown();
	test_transfer_errors_and_recovery();
	puts("LY2872/LY8952 encoder, animation and driver lifecycle tests passed");
	return 0;
}
