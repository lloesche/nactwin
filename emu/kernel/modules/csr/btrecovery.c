// SPDX-License-Identifier: GPL-2.0-only
/*
 * btrecovery for the emulated CSR9300. On the unit, Continental's module pulses the chip's supply
 * when its ready line stays low: csr_chip_power.sh writes attempt numbers to
 * /sys/devices/btrecovery/value until the line rises. The emulated chip is always ready, so the
 * value is only kept.
 */
#include <linux/device.h>
#include <linux/kernel.h>
#include <linux/moduleparam.h>
#include <linux/init.h>
#include <linux/module.h>

static int gpio = -1;
module_param(gpio, int, 0444);
MODULE_PARM_DESC(gpio, "The chip's reset line");

static struct device *recovery;
static int value;

static ssize_t value_show(struct device *dev, struct device_attribute *attr, char *buf)
{
	return sysfs_emit(buf, "%d\n", value);
}

static ssize_t value_store(struct device *dev, struct device_attribute *attr, const char *buf,
			   size_t count)
{
	int err = kstrtoint(buf, 0, &value);

	return err ? err : count;
}
static DEVICE_ATTR_RW(value);

static int __init btrecovery_init(void)
{
	int err;

	recovery = root_device_register("btrecovery");
	if (IS_ERR(recovery))
		return PTR_ERR(recovery);
	err = device_create_file(recovery, &dev_attr_value);
	if (err)
		root_device_unregister(recovery);
	return err;
}

static void __exit btrecovery_exit(void)
{
	device_remove_file(recovery, &dev_attr_value);
	root_device_unregister(recovery);
}

module_init(btrecovery_init);
module_exit(btrecovery_exit);
MODULE_DESCRIPTION("btrecovery of the emulated CSR9300: /sys/devices/btrecovery/value");
MODULE_LICENSE("GPL");
