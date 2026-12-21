// SPDX-License-Identifier: GPL-2.0-only
/*
 * The chip link of the emulated CSR9300: how the chip's functions in the guest (hydra_core's
 * packet tap, the Wi-Fi driver unifi_sdio) reach the chip, which runs on the host.
 *
 * The emulator's guest daemon nac-csrd holds /dev/nac-csr-link and joins it to the virtio
 * serial port to the host: a read takes the next frame for the chip, a write gives one frame from
 * it, whole (see nac_csr_link.h for the frames). Each frame from the chip is checked (a kind the
 * chip sends, its length) and passed to the function registered for its kind.
 *
 * The link is its own module, loaded with the daemon and never unloaded, while the functions
 * load and unload with the firmware's scripts (which power-cycle the chip by unloading its
 * driver). It also registers the two SoC-side devices that stay present across Hydra driver
 * unloads: the SDIO host rescan attribute (/sys/devices/platform/sdhci-esdhc-imx.0/scan,
 * written by csr_chip_power.sh on power-up and power-down after unload_hydra.sh has removed
 * csr_sdio_mmc), and the chip's UART (/dev/ttymxc1, a sink tty that accepts load_hydra_extra.sh's
 * ldattach of uart.ko's line discipline 19 at 2 Mbit/s). Without a holder of the link
 * nothing reaches the chip: sending fails at once rather than piling up, and when the holder
 * goes, or the chip starts afresh (NAC_CSR_CHIP_RESET), the functions are told: what they had
 * with the chip is gone.
 */
#include <linux/atomic.h>
#include <linux/device.h>
#include <linux/err.h>
#include <linux/fs.h>
#include <linux/init.h>
#include <linux/miscdevice.h>
#include <linux/mm.h>
#include <linux/module.h>
#include <linux/platform_device.h>
#include <linux/poll.h>
#include <linux/slab.h>
#include <linux/tty.h>
#include <linux/tty_driver.h>
#include <linux/uaccess.h>
#include <asm/unaligned.h>

#include "nac_csr_link.h"

#define HEADER 9
#define MAX_FRAME (HEADER + NAC_CSR_MAX_PAYLOAD)
/* The bytes of frames for the chip held while it takes them, at most. */
#define MAX_PENDING (1024 * 1024)
/* The functions of the chip (Bluetooth, Wi-Fi). */
#define MAX_FUNCTIONS 4
/* The bytes of messages held for a reader that doesn't read, at most. */
#define MAX_READS (256 * 1024)

/* A frame for the chip, or a message for a reader. */
struct buffer {
	struct list_head node;
	size_t length;
	u8 data[];
};

/* Guards the frames for the chip, the holder and the functions. */
static DEFINE_SPINLOCK(lock);
static LIST_HEAD(to_chip);
static size_t pending;
static DECLARE_WAIT_QUEUE_HEAD(chip_readable);
static bool held;
static const struct nac_csr_function *functions[MAX_FUNCTIONS];

/* Whether the chip sends frames of kind (and the guest's functions don't). */
static bool from_chip(u8 kind)
{
	return kind < 32 && (NAC_CSR_KIND(kind) & NAC_CSR_FROM_CHIP);
}

static struct buffer *buffer_new(size_t length, gfp_t gfp)
{
	struct buffer *buffer = NULL;
	size_t bytes = struct_size(buffer, data, length);

	buffer = gfp == GFP_KERNEL ? kvmalloc(bytes, gfp) : kmalloc(bytes, gfp);
	if (buffer)
		buffer->length = length;
	return buffer;
}

/* A frame for the chip with room for its payload, or an ERR_PTR. */
static struct buffer *frame_new(u8 kind, u32 id, size_t length, gfp_t gfp)
{
	struct buffer *frame;

	if (from_chip(kind) || length > NAC_CSR_MAX_PAYLOAD)
		return ERR_PTR(-EINVAL);
	frame = buffer_new(HEADER + length, gfp);
	if (!frame)
		return ERR_PTR(-ENOMEM);
	frame->data[0] = kind;
	put_unaligned_le32(id, frame->data + 1);
	put_unaligned_le32(length, frame->data + 5);
	return frame;
}

/* Queues frame for the chip, or frees it. */
static int frame_queue(struct buffer *frame)
{
	int err = 0;

	spin_lock_bh(&lock);
	if (!held)
		err = -ENOTCONN;
	else if (pending + frame->length > MAX_PENDING)
		err = -ENOBUFS;
	if (!err) {
		list_add_tail(&frame->node, &to_chip);
		pending += frame->length;
		wake_up_interruptible(&chip_readable);
	}
	spin_unlock_bh(&lock);
	if (err)
		kvfree(frame);
	return err;
}

static int send_frame(u8 kind, u32 id, const void *payload, size_t length, gfp_t gfp)
{
	struct buffer *frame = frame_new(kind, id, length, gfp);

	if (IS_ERR(frame))
		return PTR_ERR(frame);
	memcpy(frame->data + HEADER, payload, length);
	return frame_queue(frame);
}

int nac_csr_send(u8 kind, u32 id, const void *payload, size_t length)
{
	return send_frame(kind, id, payload, length, GFP_KERNEL);
}
EXPORT_SYMBOL_GPL(nac_csr_send);

int nac_csr_send_atomic(u8 kind, u32 id, const void *payload, size_t length)
{
	return send_frame(kind, id, payload, length, GFP_ATOMIC);
}
EXPORT_SYMBOL_GPL(nac_csr_send_atomic);

int nac_csr_send_user(u8 kind, u32 id, const void __user *payload, size_t length)
{
	struct buffer *frame = frame_new(kind, id, length, GFP_KERNEL);

	if (IS_ERR(frame))
		return PTR_ERR(frame);
	if (copy_from_user(frame->data + HEADER, payload, length)) {
		kvfree(frame);
		return -EFAULT;
	}
	return frame_queue(frame);
}
EXPORT_SYMBOL_GPL(nac_csr_send_user);

int nac_csr_function_register(const struct nac_csr_function *function)
{
	int i, free = -1, err = 0;

	spin_lock_bh(&lock);
	for (i = 0; i < MAX_FUNCTIONS; i++) {
		if (!functions[i])
			free = free < 0 ? i : free;
		else if (functions[i]->kinds & function->kinds)
			err = -EBUSY;
	}
	if (!err && free < 0)
		err = -ENOSPC;
	if (!err)
		functions[free] = function;
	spin_unlock_bh(&lock);
	return err;
}
EXPORT_SYMBOL_GPL(nac_csr_function_register);

void nac_csr_function_unregister(const struct nac_csr_function *function)
{
	int i;

	spin_lock_bh(&lock);
	for (i = 0; i < MAX_FUNCTIONS; i++)
		if (functions[i] == function)
			functions[i] = NULL;
	spin_unlock_bh(&lock);
}
EXPORT_SYMBOL_GPL(nac_csr_function_unregister);

/* Tells every function the chip has gone or started afresh; lock held. */
static void reset_functions(void)
{
	int i;

	for (i = 0; i < MAX_FUNCTIONS; i++)
		if (functions[i])
			functions[i]->reset();
}

/* Passes a frame from the chip to its function (or drops it: its users went with it). */
static void deliver(u8 kind, u32 id, const u8 *payload, size_t length)
{
	int i;

	spin_lock_bh(&lock);
	if (kind == NAC_CSR_CHIP_RESET) {
		reset_functions();
	} else {
		for (i = 0; i < MAX_FUNCTIONS; i++) {
			if (functions[i] && (functions[i]->kinds & NAC_CSR_KIND(kind))) {
				functions[i]->receive(kind, id, payload, length);
				break;
			}
		}
	}
	spin_unlock_bh(&lock);
}

static int link_open(struct inode *inode, struct file *file)
{
	int err = 0;

	spin_lock_bh(&lock);
	if (held)
		err = -EBUSY;
	held = true;
	spin_unlock_bh(&lock);
	return err ? err : nonseekable_open(inode, file);
}

/* The holder has gone, and the chip with it: what waits for it is dropped. */
static int link_release(struct inode *inode, struct file *file)
{
	struct buffer *frame, *next;
	LIST_HEAD(dropped);

	spin_lock_bh(&lock);
	held = false;
	list_splice_init(&to_chip, &dropped);
	pending = 0;
	reset_functions();
	spin_unlock_bh(&lock);
	list_for_each_entry_safe(frame, next, &dropped, node)
		kvfree(frame);
	return 0;
}

static struct buffer *frame_take(void)
{
	struct buffer *frame;

	spin_lock_bh(&lock);
	frame = list_first_entry_or_null(&to_chip, struct buffer, node);
	if (frame) {
		list_del(&frame->node);
		pending -= frame->length;
	}
	spin_unlock_bh(&lock);
	return frame;
}

static bool chip_has_frames(void)
{
	bool ready;

	spin_lock_bh(&lock);
	ready = !list_empty(&to_chip);
	spin_unlock_bh(&lock);
	return ready;
}

/* The next frame for the chip; the read must hold it whole. */
static ssize_t link_read(struct file *file, char __user *data, size_t count, loff_t *offset)
{
	struct buffer *frame;
	ssize_t length;

	if (count < MAX_FRAME)
		return -EINVAL;
	while (!(frame = frame_take())) {
		if (file->f_flags & O_NONBLOCK)
			return -EAGAIN;
		if (wait_event_interruptible(chip_readable, chip_has_frames()))
			return -ERESTARTSYS;
	}
	length = frame->length;
	if (copy_to_user(data, frame->data, length))
		length = -EFAULT;
	kvfree(frame);
	return length;
}

/* One frame from the chip, whole, of a kind the chip sends: anything else is refused. */
static ssize_t link_write(struct file *file, const char __user *data, size_t count,
			  loff_t *offset)
{
	struct buffer *frame;
	u32 length;
	u8 kind;

	if (count < HEADER || count > MAX_FRAME)
		return -EINVAL;
	frame = buffer_new(count, GFP_KERNEL);
	if (!frame)
		return -ENOMEM;
	if (copy_from_user(frame->data, data, count)) {
		kvfree(frame);
		return -EFAULT;
	}
	kind = frame->data[0];
	length = get_unaligned_le32(frame->data + 5);
	if (!from_chip(kind) || length != count - HEADER) {
		kvfree(frame);
		return -EPROTO;
	}
	deliver(kind, get_unaligned_le32(frame->data + 1), frame->data + HEADER, length);
	kvfree(frame);
	return count;
}

static __poll_t link_poll(struct file *file, poll_table *wait)
{
	poll_wait(file, &chip_readable, wait);
	return EPOLLOUT | EPOLLWRNORM | (chip_has_frames() ? EPOLLIN | EPOLLRDNORM : 0);
}

static const struct file_operations link_fops = {
	.owner = THIS_MODULE,
	.open = link_open,
	.release = link_release,
	.read = link_read,
	.write = link_write,
	.poll = link_poll,
	.llseek = no_llseek,
};

static struct miscdevice chip_link = {
	.minor = MISC_DYNAMIC_MINOR,
	.name = "nac-csr-link",
	.fops = &link_fops,
	.mode = 0600,
};

void nac_csr_reads_init(struct nac_csr_reads *reads)
{
	spin_lock_init(&reads->lock);
	INIT_LIST_HEAD(&reads->messages);
	reads->bytes = 0;
	reads->ended = false;
	init_waitqueue_head(&reads->readable);
}
EXPORT_SYMBOL_GPL(nac_csr_reads_init);

void nac_csr_reads_push(struct nac_csr_reads *reads, const u8 *data, size_t length)
{
	struct buffer *message;
	unsigned long flags;

	if (READ_ONCE(reads->bytes) + length > MAX_READS)
		return;
	message = kmalloc(struct_size(message, data, length), GFP_ATOMIC);
	if (!message)
		return;
	message->length = length;
	memcpy(message->data, data, length);
	spin_lock_irqsave(&reads->lock, flags);
	list_add_tail(&message->node, &reads->messages);
	reads->bytes += length;
	spin_unlock_irqrestore(&reads->lock, flags);
	wake_up_interruptible(&reads->readable);
}
EXPORT_SYMBOL_GPL(nac_csr_reads_push);

void nac_csr_reads_end(struct nac_csr_reads *reads)
{
	WRITE_ONCE(reads->ended, true);
	wake_up_interruptible(&reads->readable);
}
EXPORT_SYMBOL_GPL(nac_csr_reads_end);

/* The oldest message, NULL if none, or an error once the chip has gone and none is left. */
static struct buffer *reads_take(struct nac_csr_reads *reads)
{
	struct buffer *message;
	unsigned long flags;

	spin_lock_irqsave(&reads->lock, flags);
	message = list_first_entry_or_null(&reads->messages, struct buffer, node);
	if (message) {
		list_del(&message->node);
		reads->bytes -= message->length;
	} else if (reads->ended) {
		message = ERR_PTR(-EIO);
	}
	spin_unlock_irqrestore(&reads->lock, flags);
	return message;
}

static bool reads_ready(struct nac_csr_reads *reads)
{
	return !list_empty_careful(&reads->messages) || READ_ONCE(reads->ended);
}

ssize_t nac_csr_reads_read(struct nac_csr_reads *reads, struct file *file, char __user *data,
			   size_t count)
{
	struct buffer *message;
	ssize_t length;

	while (!(message = reads_take(reads))) {
		if (file->f_flags & O_NONBLOCK)
			return -EAGAIN;
		if (wait_event_interruptible(reads->readable, reads_ready(reads)))
			return -ERESTARTSYS;
	}
	if (IS_ERR(message))
		return PTR_ERR(message);
	length = min(count, message->length);
	if (copy_to_user(data, message->data, length))
		length = -EFAULT;
	kfree(message);
	return length;
}
EXPORT_SYMBOL_GPL(nac_csr_reads_read);

__poll_t nac_csr_reads_poll(struct nac_csr_reads *reads, struct file *file, poll_table *wait)
{
	poll_wait(file, &reads->readable, wait);
	return EPOLLOUT | EPOLLWRNORM | (reads_ready(reads) ? EPOLLIN | EPOLLRDNORM : 0);
}
EXPORT_SYMBOL_GPL(nac_csr_reads_poll);

void nac_csr_reads_free(struct nac_csr_reads *reads)
{
	struct buffer *message, *next;

	list_for_each_entry_safe(message, next, &reads->messages, node)
		kfree(message);
	INIT_LIST_HEAD(&reads->messages);
	reads->bytes = 0;
}
EXPORT_SYMBOL_GPL(nac_csr_reads_free);

/*
 * On the unit the chip's Wi-Fi sits on the i.MX6's first eSDHC, which stays registered across
 * Hydra driver unloads. On a kernel whose minor version is below 10, csr_chip_power.sh writes
 * to /sys/devices/platform/sdhci-esdhc-imx.0/scan on both power-up and power-down (after
 * unload_hydra.sh has removed csr_sdio_mmc). Keep this attribute on the persistent chip link.
 */
static ssize_t scan_store(struct device *dev, struct device_attribute *attr, const char *buf,
			  size_t count)
{
	return count;
}
static DEVICE_ATTR_WO(scan);

static struct attribute *sdio_host_attrs[] = {
	&dev_attr_scan.attr,
	NULL,
};
ATTRIBUTE_GROUPS(sdio_host);

static struct platform_device *sdio_host;

/*
 * On the unit the chip's second host interface sits on UART2 (/dev/ttymxc1) at 2 Mbit/s with
 * even parity, and load_hydra_extra.sh attaches uart.ko's line discipline (19) to it with
 * ldattach. Like the SDIO host, the SoC's UART stays registered across Hydra driver unloads.
 * The emulated chip carries all traffic over the chip link, so this tty is a sink that accepts
 * the line settings and line discipline and drops whatever is written to it.
 */
#define CSR_UART_NAME "ttymxc"
#define CSR_UART_LINE 1
#define CSR_UART_BAUD 2000000
#define CSR_UART_ROOM 4096

static struct tty_driver *csr_uart_driver;
static struct tty_port csr_uart_port;

static int csr_uart_open(struct tty_struct *tty, struct file *filp)
{
	return tty_port_open(tty->port, tty, filp);
}

static void csr_uart_close(struct tty_struct *tty, struct file *filp)
{
	tty_port_close(tty->port, tty, filp);
}

static void csr_uart_hangup(struct tty_struct *tty)
{
	tty_port_hangup(tty->port);
}

static ssize_t csr_uart_write(struct tty_struct *tty, const u8 *buf, size_t count)
{
	return count;
}

static unsigned int csr_uart_write_room(struct tty_struct *tty)
{
	return CSR_UART_ROOM;
}

/* Accept whatever termios the caller requests (in particular 2 Mbit/s 8E1 from ldattach). */
static void csr_uart_set_termios(struct tty_struct *tty, const struct ktermios *old)
{
}

static const struct tty_operations csr_uart_ops = {
	.open = csr_uart_open,
	.close = csr_uart_close,
	.hangup = csr_uart_hangup,
	.write = csr_uart_write,
	.write_room = csr_uart_write_room,
	.set_termios = csr_uart_set_termios,
};

static const struct tty_port_operations csr_uart_port_ops = {};

static int csr_uart_init(void)
{
	struct tty_driver *driver;
	struct device *uart;
	int err;

	tty_port_init(&csr_uart_port);
	csr_uart_port.ops = &csr_uart_port_ops;
	driver = tty_alloc_driver(1, TTY_DRIVER_REAL_RAW | TTY_DRIVER_DYNAMIC_DEV);
	if (IS_ERR(driver)) {
		err = PTR_ERR(driver);
		goto destroy_port;
	}
	driver->driver_name = "nac-csr-uart";
	driver->name = CSR_UART_NAME;
	driver->name_base = CSR_UART_LINE;
	driver->type = TTY_DRIVER_TYPE_SERIAL;
	driver->subtype = SERIAL_TYPE_NORMAL;
	driver->init_termios = tty_std_termios;
	driver->init_termios.c_cflag = B2000000 | CS8 | PARENB | CREAD | HUPCL | CLOCAL;
	driver->init_termios.c_ispeed = CSR_UART_BAUD;
	driver->init_termios.c_ospeed = CSR_UART_BAUD;
	tty_set_operations(driver, &csr_uart_ops);
	err = tty_register_driver(driver);
	if (err)
		goto put_driver;

	uart = tty_port_register_device(&csr_uart_port, driver, 0, NULL);
	if (IS_ERR(uart)) {
		err = PTR_ERR(uart);
		goto unregister_driver;
	}
	csr_uart_driver = driver;
	return 0;

unregister_driver:
	tty_unregister_driver(driver);
put_driver:
	tty_driver_kref_put(driver);
destroy_port:
	tty_port_destroy(&csr_uart_port);
	return err;
}

static void csr_uart_exit(void)
{
	tty_port_unregister_device(&csr_uart_port, csr_uart_driver, 0);
	tty_unregister_driver(csr_uart_driver);
	tty_driver_kref_put(csr_uart_driver);
	tty_port_destroy(&csr_uart_port);
	csr_uart_driver = NULL;
}

static int __init nac_csr_link_init(void)
{
	int err;

	sdio_host = platform_device_alloc("sdhci-esdhc-imx", 0);
	if (!sdio_host)
		return -ENOMEM;
	sdio_host->dev.groups = sdio_host_groups;
	err = platform_device_add(sdio_host);
	if (err) {
		platform_device_put(sdio_host);
		return err;
	}
	err = misc_register(&chip_link);
	if (err)
		goto unregister_sdio;
	/* Register the tty last so it can never be opened before a fallible init step. */
	err = csr_uart_init();
	if (err)
		goto deregister_link;
	return 0;

deregister_link:
	misc_deregister(&chip_link);
unregister_sdio:
	platform_device_unregister(sdio_host);
	return err;
}

static void __exit nac_csr_link_exit(void)
{
	csr_uart_exit();
	misc_deregister(&chip_link);
	platform_device_unregister(sdio_host);
}

module_init(nac_csr_link_init);
module_exit(nac_csr_link_exit);
MODULE_DESCRIPTION("The chip link of the emulated CSR9300: its functions in the guest to the host");
MODULE_LICENSE("GPL");
