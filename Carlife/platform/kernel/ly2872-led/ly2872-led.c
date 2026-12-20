// SPDX-License-Identifier: GPL-2.0
/* LY2872 and LY8952 onboard SPI status LEDs. No userspace service owns the SPI controller. */
#include <linux/fs.h>
#include <linux/jiffies.h>
#include <linux/miscdevice.h>
#include <linux/kref.h>
#include <linux/module.h>
#include <linux/mutex.h>
#include <linux/of.h>
#include <linux/reboot.h>
#include <linux/slab.h>
#include <linux/spi/spi.h>
#include <linux/string.h>
#include <linux/uaccess.h>
#include <linux/workqueue.h>

#include "ly2872-led-frame.h"

#define LY2872_LED_TICK_MS 10
#define LY2872_LED_BREATH_MS 3000
#define LY2872_LED_CROSSFADE_MS 500
#define LY2872_LED_FADE_OUT_MS 400

struct led_rgb {
	u8 r, g, b;
};

enum ly2872_led_mode {
	LY2872_WAIT_CAR,
	LY2872_WAIT_PHONE,
	LY2872_PROJECTING,
};

static const struct led_rgb target[] = {
	[LY2872_WAIT_CAR] = { 30, 8, 48 },
	[LY2872_WAIT_PHONE] = { 0, LY2872_LED_LEVEL / 2, LY2872_LED_LEVEL },
	[LY2872_PROJECTING] = { 0, 0, 0 },
};

struct ly2872_led {
	struct spi_device *spi;
	struct kref refs;
	struct miscdevice misc;
	struct mutex lock;
	struct notifier_block reboot;
	struct delayed_work animation;
	enum ly2872_led_mode mode;
	unsigned long started;
	unsigned int transition_ms;
	struct led_rgb from;
	struct led_rgb shown;
	bool valid;
	bool rebooting;
	bool removing;
	unsigned int projecting;
	unsigned int waiting;
	u8 *frame;
};

struct ly2872_led_lease {
	struct ly2872_led *led;
	enum ly2872_led_mode mode;
};

/* After probe publishes the device, callers hold lock throughout SPI I/O. */
static int ly2872_led_show(struct ly2872_led *led, struct led_rgb rgb)
{
	int ret;

	if (led->valid && !memcmp(&led->shown, &rgb, sizeof(rgb)))
		return 0;
	ly2872_led_encode(led->frame, rgb.r, rgb.g, rgb.b);
	ret = spi_write(led->spi, led->frame, LY2872_LED_FRAME_SIZE);
	led->valid = !ret;
	if (!ret)
		led->shown = rgb;
	if (ret)
		dev_err_ratelimited(&led->spi->dev, "LED frame SPI transfer failed: %d\n", ret);
	return ret;
}

/* Cubic smoothstep in fixed point, with zero slope at both ends. */
static unsigned int ly2872_led_curve(unsigned int ms, unsigned int duration,
				     unsigned int range)
{
	unsigned int t = ms * 256 / duration;

	return (range * t * t * (768 - 2 * t) + (1U << 23)) >> 24;
}

static void ly2872_led_queue(struct ly2872_led *led)
{
	schedule_delayed_work(&led->animation, msecs_to_jiffies(LY2872_LED_TICK_MS));
}

static u8 ly2872_mix(u8 from, u8 to, unsigned int weight)
{
	return (from * (128 - weight) + to * weight + 64) >> 7;
}

static void ly2872_led_animate(struct work_struct *work)
{
	struct ly2872_led *led = container_of(to_delayed_work(work), struct ly2872_led, animation);
	struct led_rgb rgb;
	unsigned long now, elapsed;
	unsigned int ms, weight, level;
	int ret;

	mutex_lock(&led->lock);
	if (led->rebooting || led->removing)
		goto out;

	now = jiffies;
	elapsed = now - led->started;
	rgb = target[led->mode];
	if (led->transition_ms) {
		ms = jiffies_to_msecs(elapsed);
		if (ms < led->transition_ms) {
			weight = ly2872_led_curve(ms, led->transition_ms, 128);
			rgb.r = ly2872_mix(led->from.r, rgb.r, weight);
			rgb.g = ly2872_mix(led->from.g, rgb.g, weight);
			rgb.b = ly2872_mix(led->from.b, rgb.b, weight);
		} else {
			led->transition_ms = 0;
			led->started = now;
		}
	} else if (led->mode == LY2872_WAIT_PHONE) {
		elapsed %= msecs_to_jiffies(LY2872_LED_BREATH_MS);
		led->started = now - elapsed;
		ms = jiffies_to_msecs(elapsed);
		if (ms > LY2872_LED_BREATH_MS / 2)
			ms = LY2872_LED_BREATH_MS - ms;
		level = LY2872_LED_LEVEL - ly2872_led_curve(ms, LY2872_LED_BREATH_MS / 2,
							   LY2872_LED_LEVEL);
		rgb.g = (level + 1) / 2;
		rgb.b = level;
	}
	ret = ly2872_led_show(led, rgb);
	if (ret || led->transition_ms || led->mode == LY2872_WAIT_PHONE)
		ly2872_led_queue(led);
out:
	mutex_unlock(&led->lock);
}

/* One descriptor per session. A projecting session takes precedence. */
static void ly2872_led_set_lease(struct ly2872_led_lease *lease, enum ly2872_led_mode state)
{
	struct ly2872_led *led = lease->led;
	enum ly2872_led_mode mode;

	if (lease->mode == state)
		return;
	led->projecting -= lease->mode == LY2872_PROJECTING;
	led->waiting -= lease->mode == LY2872_WAIT_PHONE;
	lease->mode = state;
	led->projecting += state == LY2872_PROJECTING;
	led->waiting += state == LY2872_WAIT_PHONE;

	mode = led->projecting ? LY2872_PROJECTING :
	       led->waiting ? LY2872_WAIT_PHONE : LY2872_WAIT_CAR;
	if (led->mode == mode || led->rebooting || led->removing)
		return;
	/* A transition may be interrupted mid-frame. Start at the last displayed color. */
	led->from = led->shown;
	led->started = jiffies;
	led->transition_ms = mode == LY2872_PROJECTING ?
		LY2872_LED_FADE_OUT_MS : LY2872_LED_CROSSFADE_MS;
	led->mode = mode;
	ly2872_led_queue(led);
}

static void ly2872_led_free(struct kref *refs)
{
	struct ly2872_led *led = container_of(refs, struct ly2872_led, refs);

	kfree(led->frame);
	kfree(led);
}

static int ly2872_led_open(struct inode *inode, struct file *file)
{
	struct ly2872_led *led = container_of(file->private_data, struct ly2872_led, misc);
	struct ly2872_led_lease *lease = kzalloc(sizeof(*lease), GFP_KERNEL);

	if (!lease)
		return -ENOMEM;
	kref_get(&led->refs);
	lease->led = led;
	file->private_data = lease;
	return nonseekable_open(inode, file);
}

static ssize_t ly2872_led_write(struct file *file, const char __user *buffer,
			       size_t size, loff_t *offset)
{
	struct ly2872_led_lease *lease = file->private_data;
	struct ly2872_led *led = lease->led;
	char command[6];
	enum ly2872_led_mode state;
	int ret = 0;

	if (size != 2 && size != 4 && size != sizeof(command))
		return -EINVAL;
	if (copy_from_user(command, buffer, size))
		return -EFAULT;
	if (size == 2 && !memcmp(command, "1\n", 2))
		state = LY2872_PROJECTING;
	else if (size == 4 && !memcmp(command, "car\n", 4))
		state = LY2872_WAIT_PHONE;
	else if ((size == 2 && !memcmp(command, "0\n", 2)) ||
		 (size == 6 && !memcmp(command, "ready\n", 6)))
		/* Base system ready does not imply a connected head unit. */
		state = LY2872_WAIT_CAR;
	else
		return -EINVAL;

	mutex_lock(&led->lock);
	if (led->removing || led->rebooting)
		ret = led->removing ? -ENODEV : -ESHUTDOWN;
	else
		ly2872_led_set_lease(lease, state);
	mutex_unlock(&led->lock);
	return ret ? ret : (ssize_t)size;
}

static int ly2872_led_release(struct inode *inode, struct file *file)
{
	struct ly2872_led_lease *lease = file->private_data;
	struct ly2872_led *led = lease->led;

	mutex_lock(&led->lock);
	ly2872_led_set_lease(lease, LY2872_WAIT_CAR);
	mutex_unlock(&led->lock);
	kfree(lease);
	kref_put(&led->refs, ly2872_led_free);
	return 0;
}

static const struct file_operations ly2872_led_fops = {
	.owner = THIS_MODULE,
	.open = ly2872_led_open,
	.write = ly2872_led_write,
	.release = ly2872_led_release,
};

static int ly2872_led_reboot(struct notifier_block *notifier, unsigned long action, void *data)
{
	struct ly2872_led *led = container_of(notifier, struct ly2872_led, reboot);

	if (action != SYS_RESTART)
		return NOTIFY_DONE;
	/* Runs before device_shutdown(), while SPI and DMA are still available. */
	mutex_lock(&led->lock);
	if (led->removing) {
		mutex_unlock(&led->lock);
		return NOTIFY_DONE;
	}
	led->rebooting = true;
	ly2872_led_show(led, (struct led_rgb){ 12, 12, 0 });
	mutex_unlock(&led->lock);
	cancel_delayed_work_sync(&led->animation);
	return NOTIFY_DONE;
}

static int ly2872_led_probe(struct spi_device *spi)
{
	struct ly2872_led *led;
	int ret;

	if (!of_machine_is_compatible("p2l,ly2872-v851s") &&
	    !of_machine_is_compatible("p2l,ly8952-v851s"))
		return -ENODEV;
	led = kzalloc(sizeof(*led), GFP_KERNEL);
	if (!led)
		return -ENOMEM;
	kref_init(&led->refs);
	led->frame = kmalloc(LY2872_LED_FRAME_SIZE, GFP_KERNEL);
	if (!led->frame) {
		ret = -ENOMEM;
		goto free;
	}
	led->spi = spi;
	mutex_init(&led->lock);
	INIT_DELAYED_WORK(&led->animation, ly2872_led_animate);
	spi->mode = SPI_MODE_0;
	spi->bits_per_word = 8;
	spi->max_speed_hz = 3125000;
	ret = spi_setup(spi);
	if (ret) {
		dev_err(&spi->dev, "LED SPI setup failed: %d\n", ret);
		goto free;
	}
	led->mode = LY2872_WAIT_CAR;
	led->started = jiffies;
	led->transition_ms = LY2872_LED_BREATH_MS / 2;
	ret = ly2872_led_show(led, (struct led_rgb){ 0 });
	if (ret)
		goto free;
	led->reboot.notifier_call = ly2872_led_reboot;
	ret = register_reboot_notifier(&led->reboot);
	if (ret) {
		dev_err(&spi->dev, "LED reboot notifier registration failed: %d\n", ret);
		goto free;
	}
	led->misc.minor = MISC_DYNAMIC_MINOR;
	led->misc.name = "p2l-led";
	led->misc.fops = &ly2872_led_fops;
	led->misc.parent = &spi->dev;
	led->misc.mode = 0600;
	ret = misc_register(&led->misc);
	if (ret) {
		int unregister_ret;

		dev_err(&spi->dev, "LED device registration failed: %d\n", ret);
		unregister_ret = unregister_reboot_notifier(&led->reboot);
		if (unregister_ret)
			dev_err(&spi->dev, "LED notifier cleanup failed: %d\n", unregister_ret);
		goto free;
	}
	spi_set_drvdata(spi, led);
	mutex_lock(&led->lock);
	if (!led->rebooting && led->mode == LY2872_WAIT_CAR)
		ly2872_led_queue(led);
	mutex_unlock(&led->lock);
	return 0;
free:
	kref_put(&led->refs, ly2872_led_free);
	return ret;
}

static void ly2872_led_shutdown(struct spi_device *spi)
{
	struct ly2872_led *led = spi_get_drvdata(spi);

	mutex_lock(&led->lock);
	led->removing = true;
	mutex_unlock(&led->lock);
	cancel_delayed_work_sync(&led->animation);
}

static void ly2872_led_remove(struct spi_device *spi)
{
	struct ly2872_led *led = spi_get_drvdata(spi);
	int ret;

	/* Controller removal can remove this child even with unbind disabled. */
	ly2872_led_shutdown(spi);
	misc_deregister(&led->misc);
	ret = unregister_reboot_notifier(&led->reboot);
	if (ret)
		dev_err(&spi->dev, "LED notifier removal failed: %d\n", ret);
	/* Open files retain only the allocation, never access the removed SPI. */
	kref_put(&led->refs, ly2872_led_free);
}

static const struct of_device_id ly2872_led_match[] = {
	{ .compatible = "p2l,ly2872-led" },
	{ }
};

/* Built in only; disallow unbind while userspace can own a lease. */
static struct spi_driver ly2872_led_driver = {
	.driver = {
		.name = "ly2872-led",
		.of_match_table = ly2872_led_match,
		.suppress_bind_attrs = true,
	},
	.probe = ly2872_led_probe,
	.remove = ly2872_led_remove,
	.shutdown = ly2872_led_shutdown,
};
module_spi_driver(ly2872_led_driver);
MODULE_LICENSE("GPL");
