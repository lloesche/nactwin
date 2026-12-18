// SPDX-License-Identifier: GPL-2.0-only
/*
 * csr_sdio_mmc for the emulated CSR9300: the Hydra driver's SDIO glue, and the SDIO host's rescan.
 *
 * On the unit the chip's Wi-Fi sits on the i.MX6's first eSDHC. Once the chip is out of reset,
 * csr_chip_power.sh has the host look for it again: through the host's "scan" attribute, which on
 * a kernel whose minor version is below 10 (as this one's is, by the script's reckoning) is
 * /sys/devices/platform/sdhci-esdhc-imx.0/scan. The emulated chip has no SDIO bus; this module,
 * which the firmware loads before it powers the chip up, gives that attribute, which takes the
 * rescan and has nothing to find.
 */
#include <linux/device.h>
#include <linux/err.h>
#include <linux/init.h>
#include <linux/module.h>
#include <linux/platform_device.h>

static ssize_t scan_store(struct device *dev, struct device_attribute *attr, const char *buf,
			  size_t count)
{
	return count;
}
static DEVICE_ATTR_WO(scan);

static struct platform_device *host;

static int __init csr_sdio_mmc_init(void)
{
	int err;

	host = platform_device_register_simple("sdhci-esdhc-imx", 0, NULL, 0);
	if (IS_ERR(host))
		return PTR_ERR(host);
	err = device_create_file(&host->dev, &dev_attr_scan);
	if (err)
		platform_device_unregister(host);
	return err;
}

static void __exit csr_sdio_mmc_exit(void)
{
	device_remove_file(&host->dev, &dev_attr_scan);
	platform_device_unregister(host);
}

module_init(csr_sdio_mmc_init);
module_exit(csr_sdio_mmc_exit);
MODULE_DESCRIPTION("csr_sdio_mmc of the emulated CSR9300: the SDIO host's rescan");
MODULE_LICENSE("GPL");
