// SPDX-License-Identifier: GPL-2.0-only
/*
 * hydra_core for the emulated CSR9300: the Hydra driver's packet tap, /dev/ptap.
 *
 * On the unit, Qualcomm's hydra_core manages the chip's services and gives user space the packet
 * tap: a program registers a driver for a class of service, enables a service, and moves data
 * through its queues, one request per write and one message per read. In the emulator the chip
 * runs on the host (the nac-csr crate). This module creates /dev/ptap when it loads, as the real
 * one does, and relays over the chip link (nac_csr_link.h): for each open of the device it passes
 * the opens, requests and closes to the chip and hands the chip's messages to the reader they
 * are for. What the requests mean is the chip's business. Loading the module resets the chip:
 * it powers up afresh. When the chip goes away, the opens' reads fail.
 */
#include <linux/atomic.h>
#include <linux/fs.h>
#include <linux/init.h>
#include <linux/miscdevice.h>
#include <linux/module.h>
#include <linux/moduleparam.h>
#include <linux/poll.h>
#include <linux/slab.h>

#include "nac_csr_link.h"

/*
 * The parameters the firmware's scripts and the original module know; the emulated chip needs
 * none of them.
 */
static int ConfigLayer = 2, IdleTimeout, PollWake, DisableCrashRecovery, UserSpaceFileServer,
	   DisableDeepsleep, mode, SDIOFrequency;
module_param(ConfigLayer, int, 0444);
module_param(IdleTimeout, int, 0444);
module_param(PollWake, int, 0444);
module_param(DisableCrashRecovery, int, 0444);
module_param(UserSpaceFileServer, int, 0444);
module_param(DisableDeepsleep, int, 0444);
module_param(mode, int, 0444);
module_param(SDIOFrequency, int, 0444);

/* An open of /dev/ptap. */
struct client {
	struct list_head node;
	u32 id;
	struct nac_csr_reads reads;
};

/* Guards the clients. */
static DEFINE_SPINLOCK(lock);
static LIST_HEAD(clients);
static atomic_t next_id;

/* A message from the chip for the open it names (dropped if that open has closed). */
static void receive(u8 kind, u32 id, const u8 *payload, size_t length)
{
	struct client *client;

	spin_lock(&lock);
	list_for_each_entry(client, &clients, node) {
		if (client->id == id) {
			nac_csr_reads_push(&client->reads, payload, length);
			break;
		}
	}
	spin_unlock(&lock);
}

/* The chip has gone: every open's reads fail. */
static void reset(void)
{
	struct client *client;

	spin_lock(&lock);
	list_for_each_entry(client, &clients, node)
		nac_csr_reads_end(&client->reads);
	spin_unlock(&lock);
}

static const struct nac_csr_function packet_tap = {
	.kinds = NAC_CSR_KIND(NAC_CSR_PTAP_MESSAGE),
	.receive = receive,
	.reset = reset,
};

static int ptap_open(struct inode *inode, struct file *file)
{
	struct client *client = kzalloc(sizeof(*client), GFP_KERNEL);
	int err;

	if (!client)
		return -ENOMEM;
	client->id = atomic_inc_return(&next_id);
	nac_csr_reads_init(&client->reads);
	spin_lock(&lock);
	list_add_tail(&client->node, &clients);
	spin_unlock(&lock);
	err = nac_csr_send(NAC_CSR_PTAP_OPENED, client->id, NULL, 0);
	if (err) {
		spin_lock(&lock);
		list_del(&client->node);
		spin_unlock(&lock);
		kfree(client);
		return err;
	}
	file->private_data = client;
	return nonseekable_open(inode, file);
}

static int ptap_release(struct inode *inode, struct file *file)
{
	struct client *client = file->private_data;

	spin_lock(&lock);
	list_del(&client->node);
	spin_unlock(&lock);
	nac_csr_reads_free(&client->reads);
	nac_csr_send(NAC_CSR_PTAP_CLOSED, client->id, NULL, 0);
	kfree(client);
	return 0;
}

static ssize_t ptap_read(struct file *file, char __user *data, size_t count, loff_t *offset)
{
	struct client *client = file->private_data;

	return nac_csr_reads_read(&client->reads, file, data, count);
}

/* One request per write. */
static ssize_t ptap_write(struct file *file, const char __user *data, size_t count,
			  loff_t *offset)
{
	struct client *client = file->private_data;
	int err;

	if (count > NAC_CSR_MAX_PAYLOAD)
		return -EINVAL;
	err = nac_csr_send_user(NAC_CSR_PTAP_REQUEST, client->id, data, count);
	return err ? err : count;
}

static __poll_t ptap_poll(struct file *file, poll_table *wait)
{
	struct client *client = file->private_data;

	return nac_csr_reads_poll(&client->reads, file, wait);
}

static const struct file_operations ptap_fops = {
	.owner = THIS_MODULE,
	.open = ptap_open,
	.release = ptap_release,
	.read = ptap_read,
	.write = ptap_write,
	.poll = ptap_poll,
	.llseek = no_llseek,
};

static struct miscdevice ptap = {
	.minor = MISC_DYNAMIC_MINOR,
	.name = "ptap",
	.fops = &ptap_fops,
	.mode = 0666,
};

static int __init hydra_core_init(void)
{
	int err = nac_csr_function_register(&packet_tap);

	if (err)
		return err;
	err = misc_register(&ptap);
	if (err) {
		nac_csr_function_unregister(&packet_tap);
		return err;
	}
	/* The chip powers up afresh with its driver (if nothing carries the link, it is down). */
	nac_csr_send(NAC_CSR_RESET, 0, NULL, 0);
	return 0;
}

static void __exit hydra_core_exit(void)
{
	misc_deregister(&ptap);
	nac_csr_function_unregister(&packet_tap);
}

module_init(hydra_core_init);
module_exit(hydra_core_exit);
MODULE_DESCRIPTION("hydra_core of the emulated CSR9300: /dev/ptap, relayed to the host's chip");
MODULE_LICENSE("GPL");
