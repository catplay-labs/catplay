// SPDX-License-Identifier: GPL-2.0
/* LY2872's five onboard LEDs. No userspace service owns the SPI controller. */
#include <linux/fs.h>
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

#include "ly2872-led-frame.h"

struct ly2872_led {
	struct spi_device *spi;
	struct kref refs;
	struct miscdevice misc;
	struct mutex lock;
	struct notifier_block reboot;
	bool ready;
	bool rebooting;
	bool removing;
	unsigned int projecting;
	u8 *frame;
};

struct ly2872_led_lease {
	struct ly2872_led *led;
	bool projecting;
};

/* After probe publishes the device, callers hold lock throughout SPI I/O. */
static int ly2872_led_show(struct ly2872_led *led, u8 red, u8 green, u8 blue)
{
	int ret;

	ly2872_led_encode(led->frame, red, green, blue);
	ret = spi_write(led->spi, led->frame, LY2872_LED_FRAME_SIZE);
	if (ret)
		dev_err_ratelimited(&led->spi->dev, "LED frame SPI transfer failed: %d\n", ret);
	return ret;
}

static int ly2872_led_show_state(struct ly2872_led *led, bool ready, unsigned int projecting)
{
	if (projecting)
		return ly2872_led_show(led, 0, 0, 0);
	if (ready)
		return ly2872_led_show(led, 0, 0, LY2872_LED_LEVEL);
	return ly2872_led_show(led, 0, LY2872_LED_LEVEL, 0);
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
	int ret = 0;
	unsigned int projecting;
	bool ready, lease_projecting;

	if (size != 2 && size != sizeof(command))
		return -EINVAL;
	if (copy_from_user(command, buffer, size))
		return -EFAULT;
	if (!((size == 2 && (command[0] == '0' || command[0] == '1') && command[1] == '\n') ||
	      (size == sizeof(command) && !memcmp(command, "ready\n", sizeof(command)))))
		return -EINVAL;

	mutex_lock(&led->lock);
	if (led->rebooting || led->removing) {
		ret = led->removing ? -ENODEV : -ESHUTDOWN;
		goto out;
	}
	ready = led->ready;
	projecting = led->projecting;
	lease_projecting = lease->projecting;
	if (size == sizeof(command)) {
		ready = true;
	} else {
		lease_projecting = command[0] == '1';
		if (lease_projecting != lease->projecting) {
			if (lease_projecting)
				projecting++;
			else
				projecting--;
		}
	}
	ret = ly2872_led_show_state(led, ready, projecting);
	/* A failed synchronous transfer leaves the command available for retry. */
	if (!ret) {
		led->ready = ready;
		led->projecting = projecting;
		lease->projecting = lease_projecting;
	}
out:
	mutex_unlock(&led->lock);
	return ret ? ret : (ssize_t)size;
}

static int ly2872_led_release(struct inode *inode, struct file *file)
{
	struct ly2872_led_lease *lease = file->private_data;
	struct ly2872_led *led = lease->led;

	mutex_lock(&led->lock);
	if (lease->projecting) {
		led->projecting--;
		/* Closing always relinquishes the lease; show() logs transfer errors. */
		if (!led->rebooting && !led->removing)
			ly2872_led_show_state(led, led->ready, led->projecting);
	}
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
	ly2872_led_show(led, LY2872_LED_LEVEL, LY2872_LED_LEVEL, 0);
	mutex_unlock(&led->lock);
	return NOTIFY_DONE;
}

static int ly2872_led_probe(struct spi_device *spi)
{
	struct ly2872_led *led;
	int ret;

	if (!of_machine_is_compatible("p2l,ly2872-v851s"))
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
	spi->mode = SPI_MODE_0;
	spi->bits_per_word = 8;
	spi->max_speed_hz = 3125000;
	ret = spi_setup(spi);
	if (ret) {
		dev_err(&spi->dev, "LED SPI setup failed: %d\n", ret);
		goto free;
	}
	ret = ly2872_led_show_state(led, false, 0);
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
	return 0;
free:
	kref_put(&led->refs, ly2872_led_free);
	return ret;
}

static void ly2872_led_remove(struct spi_device *spi)
{
	struct ly2872_led *led = spi_get_drvdata(spi);
	int ret;

	/* Controller removal can remove this child even with unbind disabled. */
	mutex_lock(&led->lock);
	led->removing = true;
	mutex_unlock(&led->lock);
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
};
module_spi_driver(ly2872_led_driver);
MODULE_LICENSE("GPL");
