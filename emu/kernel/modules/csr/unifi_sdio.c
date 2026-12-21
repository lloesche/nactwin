// SPDX-License-Identifier: GPL-2.0-only
/*
 * unifi_sdio for the emulated CSR9300: the chip's Wi-Fi driver, UniFi.
 *
 * On the unit, CSR's UniFi driver runs the chip's Wi-Fi service and gives user space:
 * - /dev/unifi0, through which the SME (unifi_helper) drives it: once the SME has declared itself
 *   with an ioctl, each write is a Synergy primitive for the driver's router and each read one
 *   back; other ioctls configure the driver;
 * - /dev/unifiudi0, the same device for debugging clients (UDI);
 * - a network interface for each of the SME's interfaces (tags 0 to 2: the station, the P2P
 *   device, the hotspot), with wireless extensions, registered when the SME adds it and named
 *   unifi0, unifi1, ... in that order;
 * - /proc/driver/unifi0, the driver's, the chip's and its firmware's versions.
 *
 * In the emulator the driver's logic is the host's, with the chip (crates/nac-csr/src/wifi). This
 * module relays to it over the chip link (nac_csr_link.h):
 * - the opens, writes and closes of both devices, and the reads the host gives each open;
 * - the devices' ioctls, the interfaces' wireless extensions and reads of the proc file, as calls
 *   that wait for the host's return: a status and bytes;
 * - the interfaces' Ethernet frames (NAC_CSR_WIFI_TRANSMIT / NAC_CSR_WIFI_RECEIVE) and carrier /
 *   wireless extension events (NAC_CSR_WIFI_EVENT);
 * and registers and unregisters the interfaces when the host says so.
 */
#include <linux/etherdevice.h>
#include <linux/fs.h>
#include <linux/init.h>
#include <linux/miscdevice.h>
#include <linux/module.h>
#include <linux/moduleparam.h>
#include <linux/netdevice.h>
#include <linux/poll.h>
#include <linux/proc_fs.h>
#include <linux/seq_file.h>
#include <linux/slab.h>
#include <linux/uaccess.h>
#include <linux/wireless.h>
#include <linux/workqueue.h>
#include <net/iw_handler.h>
#include <asm/unaligned.h>

#include "nac_csr_link.h"

#ifndef CONFIG_WIRELESS_EXT
#error "the UniFi interfaces need the kernel's wireless extensions (CONFIG_WIRELESS_EXT)"
#endif

/* The parameters the firmware's scripts pass (load_hydra_extra.sh); the emulated chip needs none. */
static int sdio_clock;
module_param(sdio_clock, int, 0444);
MODULE_PARM_DESC(sdio_clock, "SDIO clock in kHz (no SDIO bus in the emulator)");
static int disable_power_control;
module_param(disable_power_control, int, 0444);
MODULE_PARM_DESC(disable_power_control, "Disable the chip's power control");

/*
 * How long a call waits for the host's return: an ioctl, and a wireless extension (which the
 * kernel runs holding the RTNL lock, so it waits less).
 */
#define CALL_TIMEOUT (5 * HZ)
#define WIRELESS_TIMEOUT (HZ / 2)
/* The SME's interface tags: 0 to 2. */
#define INTERFACES 3
/* Bounds for Ethernet frames and queued host-to-guest events/frames per interface. */
#define MAX_ETHER_FRAME 1536
#define MAX_RX_QUEUE 128
#define MAX_EVENT_QUEUE 32
/* NAC_CSR_WIFI_EVENT payload: carrier (u8), reserved (u8), wext_cmd (le16), iwreq_data (16 B). */
#define WIFI_EVENT_PAYLOAD 20

enum wifi_carrier {
	CARRIER_UNCHANGED = 0,
	CARRIER_OFF = 1,
	CARRIER_ON = 2,
};

enum wifi_item_kind {
	WIFI_ITEM_EVENT = 1,
	WIFI_ITEM_RX = 2,
};

/*
 * One host-to-guest carrier/WEXT event or RX Ethernet frame, kept in a single FIFO per interface
 * so carrier/association events never overtake or lag behind EAPOL/data frames.
 */
struct wifi_item {
	struct list_head node;
	enum wifi_item_kind kind;
	union {
		struct {
			u8 carrier;
			u16 wext_cmd;
			u8 data[sizeof(union iwreq_data)];
		} event;
		struct sk_buff *skb;
	};
};

/* What a call asks the host, its first byte. */
enum call_kind {
	/* An ioctl of a device: the open's id and the command (u32 each), then its argument. */
	CALL_IOCTL = 1,
	/* A wireless extension: the interface (u8), the command (u16), the request, extra data. */
	CALL_WIRELESS = 2,
	/* A read of /proc/driver/unifi0: nothing more. */
	CALL_PROC = 3,
};

/* The size of an ioctl call before its argument: its kind, the open's id and the command. */
#define IOCTL_HEADER 9

/* Which device an open is of, as the host is told. */
enum device_kind {
	DEVICE_UNIFI = 0,
	DEVICE_UDI = 1,
};

/* An open of /dev/unifi0 or /dev/unifiudi0. */
struct client {
	struct list_head node;
	u32 id;
	struct nac_csr_reads reads;
};

/* A call waiting for the host's return. */
struct call {
	struct list_head node;
	u32 id;
	bool returned;
	int status;
	u8 *reply;
	size_t reply_length;
};

/* An interface as the host has it: registered with this address, or not. */
struct interface {
	unsigned int index;
	/* The host's word and unified ordered event/RX inbox, under lock. */
	bool present;
	u8 address[ETH_ALEN];
	struct list_head inbox;
	size_t event_count;
	size_t rx_count;
	/* The registered device and host-assigned MAC; only interface_update changes them. */
	struct net_device *dev;
	u8 host_address[ETH_ALEN];
	struct work_struct work;
};

/* Guards the clients, the calls and the interfaces' word from the host. */
static DEFINE_SPINLOCK(lock);
static LIST_HEAD(clients);
static LIST_HEAD(calls);
static atomic_t next_client, next_call;
static DECLARE_WAIT_QUEUE_HEAD(returns);
static struct interface interfaces[INTERFACES];
/* Registers and unregisters the interfaces in the order the host says so. */
static struct workqueue_struct *interface_updates;

/*
 * Asks the host, waiting up to timeout: payload is the call, its kind first. Returns the host's
 * status (a negative errno or what the request returns), the host's bytes in *reply and
 * *reply_length when it isn't negative (kfree them). A call that times out is forgotten: a late
 * return finds no call and is dropped.
 */
static int ask_host(const void *payload, size_t length, long timeout, u8 **reply,
		    size_t *reply_length)
{
	struct call call = { .id = atomic_inc_return(&next_call) };
	long waited = -ETIMEDOUT;
	int err;

	spin_lock_bh(&lock);
	list_add_tail(&call.node, &calls);
	spin_unlock_bh(&lock);
	err = nac_csr_send(NAC_CSR_WIFI_CALL, call.id, payload, length);
	if (!err)
		waited = wait_event_interruptible_timeout(returns, READ_ONCE(call.returned), timeout);
	spin_lock_bh(&lock);
	list_del(&call.node);
	spin_unlock_bh(&lock);
	if (!call.returned) {
		if (err)
			return err;
		return waited < 0 ? waited : -ETIMEDOUT;
	}
	if (call.status < 0) {
		kfree(call.reply);
		return call.status;
	}
	*reply = call.reply;
	*reply_length = call.reply_length;
	return call.status;
}

/* Ends a call with status (and its bytes, copied); lock held. */
static void call_end(struct call *call, int status, const u8 *bytes, size_t length)
{
	call->status = status;
	if (length && status >= 0) {
		call->reply = kmemdup(bytes, length, GFP_ATOMIC);
		call->reply_length = length;
		if (!call->reply)
			call->status = -ENOMEM;
	}
	WRITE_ONCE(call->returned, true);
}

/* The host's return of a call: a status (s32), then its bytes. */
static void call_returned(u32 id, const u8 *payload, size_t length)
{
	struct call *call;

	spin_lock_bh(&lock);
	list_for_each_entry(call, &calls, node) {
		if (call->id != id || call->returned)
			continue;
		if (length < 4)
			call_end(call, -EPROTO, NULL, 0);
		else
			call_end(call, (s32)get_unaligned_le32(payload), payload + 4, length - 4);
		wake_up_all(&returns);
		break;
	}
	spin_unlock_bh(&lock);
}

/* Bytes from the host for an open to read (dropped if that open has closed). */
static void client_read(u32 id, const u8 *payload, size_t length)
{
	struct client *client;

	spin_lock_bh(&lock);
	list_for_each_entry(client, &clients, node) {
		if (client->id == id) {
			nac_csr_reads_push(&client->reads, payload, length);
			break;
		}
	}
	spin_unlock_bh(&lock);
}

/* Frees every queued event or RX frame in a detached list. */
static void items_free(struct list_head *items)
{
	struct wifi_item *item, *next;

	list_for_each_entry_safe(item, next, items, node) {
		list_del(&item->node);
		if (item->kind == WIFI_ITEM_RX && item->skb)
			kfree_skb(item->skb);
		kfree(item);
	}
}

/* Detaches every pending event/RX item for interface into dst; lock held. */
static void inbox_detach_locked(struct interface *interface, struct list_head *dst)
{
	list_splice_tail_init(&interface->inbox, dst);
	interface->event_count = 0;
	interface->rx_count = 0;
}

/* The host's word on an interface: present (u8) and its address. */
static void interface_word(u32 index, const u8 *payload, size_t length)
{
	struct interface *interface;
	LIST_HEAD(dropped);

	if (index >= INTERFACES || length != 1 + ETH_ALEN)
		return;
	interface = &interfaces[index];
	spin_lock_bh(&lock);
	if (!payload[0] || !ether_addr_equal(interface->address, payload + 1))
		inbox_detach_locked(interface, &dropped);
	interface->present = payload[0];
	ether_addr_copy(interface->address, payload + 1);
	spin_unlock_bh(&lock);
	items_free(&dropped);
	queue_work(interface_updates, &interface->work);
}

/* An Ethernet frame from the host for an interface (queued in FIFO order for interface_update). */
static void interface_receive(u32 index, const u8 *payload, size_t length)
{
	struct interface *interface;
	struct wifi_item *item;
	struct sk_buff *skb;
	bool queued = false;

	if (index >= INTERFACES || length < ETH_HLEN || length > MAX_ETHER_FRAME)
		return;
	item = kmalloc(sizeof(*item), GFP_ATOMIC);
	if (!item)
		return;
	skb = alloc_skb(length + NET_IP_ALIGN, GFP_ATOMIC);
	if (!skb) {
		kfree(item);
		return;
	}
	skb_reserve(skb, NET_IP_ALIGN);
	skb_put_data(skb, payload, length);
	item->kind = WIFI_ITEM_RX;
	item->skb = skb;
	interface = &interfaces[index];
	spin_lock_bh(&lock);
	if (interface->present && interface->rx_count < MAX_RX_QUEUE) {
		list_add_tail(&item->node, &interface->inbox);
		interface->rx_count++;
		queued = true;
	}
	spin_unlock_bh(&lock);
	if (queued) {
		queue_work(interface_updates, &interface->work);
	} else {
		kfree_skb(skb);
		kfree(item);
	}
}

/* A carrier and/or wireless extension event from the host (queued in FIFO order). */
static void interface_event(u32 index, const u8 *payload, size_t length)
{
	struct interface *interface;
	struct wifi_item *item;
	u8 carrier;
	u16 wext_cmd;
	bool queued = false;

	if (index >= INTERFACES || length != WIFI_EVENT_PAYLOAD)
		return;
	carrier = payload[0];
	wext_cmd = get_unaligned_le16(payload + 2);
	if (carrier > CARRIER_ON ||
	    (wext_cmd != 0 && wext_cmd != SIOCGIWSCAN && wext_cmd != SIOCGIWAP))
		return;
	item = kmalloc(sizeof(*item), GFP_ATOMIC);
	if (!item)
		return;
	item->kind = WIFI_ITEM_EVENT;
	item->event.carrier = carrier;
	item->event.wext_cmd = wext_cmd;
	memcpy(item->event.data, payload + 4, sizeof(item->event.data));
	interface = &interfaces[index];
	spin_lock_bh(&lock);
	if (interface->present && interface->event_count < MAX_EVENT_QUEUE) {
		list_add_tail(&item->node, &interface->inbox);
		interface->event_count++;
		queued = true;
	}
	spin_unlock_bh(&lock);
	if (queued)
		queue_work(interface_updates, &interface->work);
	else
		kfree(item);
}

static void receive(u8 kind, u32 id, const u8 *payload, size_t length)
{
	switch (kind) {
	case NAC_CSR_UNIFI_READ:
		client_read(id, payload, length);
		break;
	case NAC_CSR_WIFI_RETURN:
		call_returned(id, payload, length);
		break;
	case NAC_CSR_WIFI_INTERFACE:
		interface_word(id, payload, length);
		break;
	case NAC_CSR_WIFI_RECEIVE:
		interface_receive(id, payload, length);
		break;
	case NAC_CSR_WIFI_EVENT:
		interface_event(id, payload, length);
		break;
	}
}

/* The chip has gone: the opens' reads and the waiting calls fail, the interfaces go. */
static void reset(void)
{
	struct client *client;
	struct call *call;
	LIST_HEAD(dropped);
	unsigned int i;

	spin_lock_bh(&lock);
	list_for_each_entry(client, &clients, node)
		nac_csr_reads_end(&client->reads);
	list_for_each_entry(call, &calls, node)
		if (!call->returned)
			call_end(call, -EIO, NULL, 0);
	for (i = 0; i < INTERFACES; i++) {
		interfaces[i].present = false;
		inbox_detach_locked(&interfaces[i], &dropped);
	}
	spin_unlock_bh(&lock);
	items_free(&dropped);
	wake_up_all(&returns);
	for (i = 0; i < INTERFACES; i++)
		queue_work(interface_updates, &interfaces[i].work);
}

static const struct nac_csr_function wifi = {
	.kinds = NAC_CSR_KIND(NAC_CSR_UNIFI_READ) | NAC_CSR_KIND(NAC_CSR_WIFI_RETURN) |
		 NAC_CSR_KIND(NAC_CSR_WIFI_INTERFACE) | NAC_CSR_KIND(NAC_CSR_WIFI_RECEIVE) |
		 NAC_CSR_KIND(NAC_CSR_WIFI_EVENT),
	.receive = receive,
	.reset = reset,
};

static struct miscdevice unifi_device, udi_device;

static int device_open(struct inode *inode, struct file *file)
{
	u8 device = file->private_data == &udi_device ? DEVICE_UDI : DEVICE_UNIFI;
	struct client *client = kzalloc(sizeof(*client), GFP_KERNEL);
	int err;

	if (!client)
		return -ENOMEM;
	client->id = atomic_inc_return(&next_client);
	nac_csr_reads_init(&client->reads);
	spin_lock_bh(&lock);
	list_add_tail(&client->node, &clients);
	spin_unlock_bh(&lock);
	err = nac_csr_send(NAC_CSR_UNIFI_OPENED, client->id, &device, sizeof(device));
	if (err) {
		spin_lock_bh(&lock);
		list_del(&client->node);
		spin_unlock_bh(&lock);
		kfree(client);
		return err;
	}
	file->private_data = client;
	return nonseekable_open(inode, file);
}

static int device_release(struct inode *inode, struct file *file)
{
	struct client *client = file->private_data;

	spin_lock_bh(&lock);
	list_del(&client->node);
	spin_unlock_bh(&lock);
	nac_csr_reads_free(&client->reads);
	nac_csr_send(NAC_CSR_UNIFI_CLOSED, client->id, NULL, 0);
	kfree(client);
	return 0;
}

static ssize_t device_read(struct file *file, char __user *data, size_t count, loff_t *offset)
{
	struct client *client = file->private_data;

	return nac_csr_reads_read(&client->reads, file, data, count);
}

/* One write, one primitive (or signal) for the host. */
static ssize_t device_write(struct file *file, const char __user *data, size_t count,
			    loff_t *offset)
{
	struct client *client = file->private_data;
	int err;

	if (count > NAC_CSR_MAX_PAYLOAD)
		return -EINVAL;
	err = nac_csr_send_user(NAC_CSR_UNIFI_WRITE, client->id, data, count);
	return err ? err : count;
}

static __poll_t device_poll(struct file *file, poll_table *wait)
{
	struct client *client = file->private_data;

	return nac_csr_reads_poll(&client->reads, file, wait);
}

/*
 * The host runs the ioctl: it gets the argument the command's direction and size say it writes
 * (or the plain argument of a command without one) and returns what it reads.
 */
static long device_ioctl(struct file *file, unsigned int command, unsigned long argument)
{
	struct client *client = file->private_data;
	void __user *user = (void __user *)argument;
	size_t size = _IOC_SIZE(command), in_size, reply_length = 0;
	unsigned int direction = _IOC_DIR(command);
	u8 *in, *reply = NULL;
	long status;

	in_size = direction & _IOC_WRITE ? size : direction == _IOC_NONE ? sizeof(u32) : 0;
	in = kmalloc(IOCTL_HEADER + in_size, GFP_KERNEL);
	if (!in)
		return -ENOMEM;
	in[0] = CALL_IOCTL;
	put_unaligned_le32(client->id, in + 1);
	put_unaligned_le32(command, in + 5);
	if (direction == _IOC_NONE) {
		put_unaligned_le32(argument, in + IOCTL_HEADER);
	} else if ((direction & _IOC_WRITE) && copy_from_user(in + IOCTL_HEADER, user, size)) {
		kfree(in);
		return -EFAULT;
	}
	status = ask_host(in, IOCTL_HEADER + in_size, CALL_TIMEOUT, &reply, &reply_length);
	kfree(in);
	if (status >= 0 && (direction & _IOC_READ) &&
	    copy_to_user(user, reply, min(size, reply_length)))
		status = -EFAULT;
	kfree(reply);
	return status;
}

static const struct file_operations device_fops = {
	.owner = THIS_MODULE,
	.open = device_open,
	.release = device_release,
	.read = device_read,
	.write = device_write,
	.poll = device_poll,
	.unlocked_ioctl = device_ioctl,
	.llseek = no_llseek,
};

static struct miscdevice unifi_device = {
	.minor = MISC_DYNAMIC_MINOR,
	.name = "unifi0",
	.fops = &device_fops,
	.mode = 0666,
};

static struct miscdevice udi_device = {
	.minor = MISC_DYNAMIC_MINOR,
	.name = "unifiudi0",
	.fops = &device_fops,
	.mode = 0666,
};

/*
 * The most extra data a wireless extension command carries (iw_point commands, as the kernel's
 * wireless extension core sizes them), or -1 for commands whose request holds all.
 */
static int point_max(unsigned int command)
{
	switch (command) {
	case SIOCGIWRANGE:
		return sizeof(struct iw_range);
	case SIOCSIWSCAN:
		return sizeof(struct iw_scan_req);
	case SIOCGIWSCAN:
		return IW_SCAN_MAX_DATA;
	case SIOCSIWESSID:
	case SIOCGIWESSID:
		return IW_ESSID_MAX_SIZE;
	case SIOCSIWENCODE:
	case SIOCGIWENCODE:
		return IW_ENCODING_TOKEN_MAX;
	case SIOCSIWGENIE:
	case SIOCGIWGENIE:
		return IW_GENERIC_IE_MAX;
	case SIOCSIWENCODEEXT:
	case SIOCGIWENCODEEXT:
		return sizeof(struct iw_encode_ext) + IW_ENCODING_TOKEN_MAX;
	case SIOCSIWPMKSA:
		return sizeof(struct iw_pmksa);
	case SIOCSIWMLME:
		return sizeof(struct iw_mlme);
	default:
		return -1;
	}
}

/*
 * The host speaks the unit's 32-bit ARM layout for union iwreq_data (16 bytes). Every arm of the
 * union is fixed-width except struct iw_point, whose user pointer is 4 bytes on ARM32 (length at
 * offset 4, flags at offset 6) and 8 bytes on this 64-bit kernel (offsets 8 and 10). Pack and
 * unpack iw_point at the ARM32 offsets.
 */
#define ARM_IW_POINT_LENGTH 4
#define ARM_IW_POINT_FLAGS 6

static_assert(sizeof(union iwreq_data) == 16);
static_assert(sizeof(struct iw_range) == 568);
static_assert(offsetof(struct iw_range, we_version_compiled) == 280);
static_assert(offsetof(struct iw_range, enc_capa) == 564);

/*
 * Every wireless extension of the interfaces, run by the host: it gets the interface, the
 * command, the request in the unit's ARM32 layout and the extra data set; it returns the request
 * and the extra data got. Of an iw_point request only the length and the flags are the host's.
 */
static int interface_wireless(struct net_device *dev, struct iw_request_info *info,
			      union iwreq_data *request, char *extra)
{
	unsigned int index = *(unsigned int *)netdev_priv(dev);
	int max = point_max(info->cmd);
	size_t extra_in = 0, reply_length = 0, header = 4 + sizeof(*request);
	u8 *in, *reply = NULL;
	int status;

	if (max >= 0 && IW_IS_SET(info->cmd))
		extra_in = min_t(size_t, request->data.length, max);
	in = kmalloc(header + extra_in, GFP_KERNEL);
	if (!in)
		return -ENOMEM;
	in[0] = CALL_WIRELESS;
	in[1] = index;
	put_unaligned_le16(info->cmd, in + 2);
	if (max >= 0) {
		memset(in + 4, 0, sizeof(*request));
		put_unaligned_le16(request->data.length, in + 4 + ARM_IW_POINT_LENGTH);
		put_unaligned_le16(request->data.flags, in + 4 + ARM_IW_POINT_FLAGS);
	} else {
		memcpy(in + 4, request, sizeof(*request));
	}
	if (extra_in)
		memcpy(in + header, extra, extra_in);
	status = ask_host(in, header + extra_in, WIRELESS_TIMEOUT, &reply, &reply_length);
	kfree(in);
	if (status >= 0 && reply_length >= sizeof(*request)) {
		if (max < 0) {
			memcpy(request, reply, sizeof(*request));
		} else if (IW_IS_GET(info->cmd)) {
			size_t length = min_t(size_t, reply_length - sizeof(*request), max);

			memcpy(extra, reply + sizeof(*request), length);
			request->data.length = length;
			request->data.flags = get_unaligned_le16(reply + ARM_IW_POINT_FLAGS);
		}
	}
	kfree(reply);
	return status;
}

static const iw_handler wireless_handlers[] = {
	IW_HANDLER(SIOCSIWCOMMIT, interface_wireless),
	IW_HANDLER(SIOCGIWNAME, interface_wireless),
	IW_HANDLER(SIOCSIWFREQ, interface_wireless),
	IW_HANDLER(SIOCGIWFREQ, interface_wireless),
	IW_HANDLER(SIOCSIWMODE, interface_wireless),
	IW_HANDLER(SIOCGIWMODE, interface_wireless),
	IW_HANDLER(SIOCGIWRANGE, interface_wireless),
	IW_HANDLER(SIOCSIWAP, interface_wireless),
	IW_HANDLER(SIOCGIWAP, interface_wireless),
	IW_HANDLER(SIOCSIWMLME, interface_wireless),
	IW_HANDLER(SIOCSIWSCAN, interface_wireless),
	IW_HANDLER(SIOCGIWSCAN, interface_wireless),
	IW_HANDLER(SIOCSIWESSID, interface_wireless),
	IW_HANDLER(SIOCGIWESSID, interface_wireless),
	IW_HANDLER(SIOCSIWRATE, interface_wireless),
	IW_HANDLER(SIOCGIWRATE, interface_wireless),
	IW_HANDLER(SIOCSIWRTS, interface_wireless),
	IW_HANDLER(SIOCGIWRTS, interface_wireless),
	IW_HANDLER(SIOCSIWFRAG, interface_wireless),
	IW_HANDLER(SIOCGIWFRAG, interface_wireless),
	IW_HANDLER(SIOCSIWENCODE, interface_wireless),
	IW_HANDLER(SIOCGIWENCODE, interface_wireless),
	IW_HANDLER(SIOCSIWPOWER, interface_wireless),
	IW_HANDLER(SIOCGIWPOWER, interface_wireless),
	IW_HANDLER(SIOCSIWGENIE, interface_wireless),
	IW_HANDLER(SIOCGIWGENIE, interface_wireless),
	IW_HANDLER(SIOCSIWAUTH, interface_wireless),
	IW_HANDLER(SIOCGIWAUTH, interface_wireless),
	IW_HANDLER(SIOCSIWENCODEEXT, interface_wireless),
	IW_HANDLER(SIOCGIWENCODEEXT, interface_wireless),
	IW_HANDLER(SIOCSIWPMKSA, interface_wireless),
};

static const struct iw_handler_def wireless = {
	.standard = wireless_handlers,
	.num_standard = ARRAY_SIZE(wireless_handlers),
};

static int interface_open(struct net_device *dev)
{
	netif_start_queue(dev);
	return 0;
}

static int interface_stop(struct net_device *dev)
{
	netif_stop_queue(dev);
	return 0;
}

/* Relays an Ethernet frame from the interface to the host chip over the chip link. */
static netdev_tx_t interface_transmit(struct sk_buff *skb, struct net_device *dev)
{
	unsigned int index = *(unsigned int *)netdev_priv(dev);
	int err;

	if (skb->len < ETH_HLEN || skb->len > MAX_ETHER_FRAME || skb_linearize(skb)) {
		dev->stats.tx_dropped++;
		dev_kfree_skb_any(skb);
		return NETDEV_TX_OK;
	}
	err = nac_csr_send_atomic(NAC_CSR_WIFI_TRANSMIT, index, skb->data, skb->len);
	if (err) {
		dev->stats.tx_dropped++;
	} else {
		dev->stats.tx_packets++;
		dev->stats.tx_bytes += skb->len;
	}
	dev_kfree_skb_any(skb);
	return NETDEV_TX_OK;
}

static const struct net_device_ops interface_ops = {
	.ndo_open = interface_open,
	.ndo_stop = interface_stop,
	.ndo_start_xmit = interface_transmit,
	.ndo_set_mac_address = eth_mac_addr,
	.ndo_validate_addr = eth_validate_addr,
};

/*
 * The network interface of the SME's interface index with address, registered (as the driver's
 * are: the next free unifi<n>); or NULL.
 */
static struct net_device *interface_register(unsigned int index, const u8 *address)
{
	struct net_device *dev;

	dev = alloc_netdev(sizeof(index), "unifi%d", NET_NAME_ENUM, ether_setup);
	if (!dev)
		return NULL;
	*(unsigned int *)netdev_priv(dev) = index;
	dev->netdev_ops = &interface_ops;
	dev->wireless_handlers = &wireless;
	eth_hw_addr_set(dev, address);
	/* The station interface starts with carrier off until associated with a network. */
	if (index == 0)
		netif_carrier_off(dev);
	if (register_netdev(dev)) {
		free_netdev(dev);
		return NULL;
	}
	return dev;
}

static void interface_purge_queues(struct interface *interface)
{
	LIST_HEAD(dropped);

	spin_lock_bh(&lock);
	inbox_detach_locked(interface, &dropped);
	spin_unlock_bh(&lock);
	items_free(&dropped);
}

static void interface_unregister(struct interface *interface)
{
	if (!interface->dev)
		return;
	unregister_netdev(interface->dev);
	free_netdev(interface->dev);
	interface->dev = NULL;
}

static void deliver_event(struct net_device *dev, const struct wifi_item *item)
{
	union iwreq_data wrqu;

	if (item->event.carrier == CARRIER_OFF)
		netif_carrier_off(dev);
	else if (item->event.carrier == CARRIER_ON)
		netif_carrier_on(dev);
	if (!item->event.wext_cmd)
		return;
	memset(&wrqu, 0, sizeof(wrqu));
	if (item->event.wext_cmd == SIOCGIWAP)
		memcpy(&wrqu.ap_addr, item->event.data, sizeof(wrqu.ap_addr));
	wireless_send_event(dev, item->event.wext_cmd, &wrqu, NULL);
}

static void deliver_rx(struct net_device *dev, struct sk_buff *skb)
{
	if (!netif_running(dev)) {
		kfree_skb(skb);
		return;
	}
	skb->dev = dev;
	skb->protocol = eth_type_trans(skb, dev);
	dev->stats.rx_packets++;
	dev->stats.rx_bytes += skb->len;
	netif_rx(skb);
}

/* Brings the interface's device in line with the host's word, then drains its inbox in FIFO order. */
static void interface_update(struct work_struct *work)
{
	struct interface *interface = container_of(work, struct interface, work);
	LIST_HEAD(pending);
	struct wifi_item *item, *next;
	u8 address[ETH_ALEN];
	bool present;

	spin_lock_bh(&lock);
	present = interface->present;
	ether_addr_copy(address, interface->address);
	inbox_detach_locked(interface, &pending);
	spin_unlock_bh(&lock);
	if (interface->dev && (!present || !ether_addr_equal(interface->host_address, address)))
		interface_unregister(interface);
	if (present && !interface->dev) {
		interface->dev = interface_register(interface->index, address);
		if (interface->dev)
			ether_addr_copy(interface->host_address, address);
		else
			pr_err("unifi_sdio: interface %u could not be registered\n", interface->index);
	}
	if (interface->dev) {
		list_for_each_entry_safe(item, next, &pending, node) {
			list_del(&item->node);
			if (item->kind == WIFI_ITEM_EVENT)
				deliver_event(interface->dev, item);
			else
				deliver_rx(interface->dev, item->skb);
			kfree(item);
		}
	}
	items_free(&pending);
}

static int proc_show(struct seq_file *file, void *unused)
{
	u8 kind = CALL_PROC, *reply = NULL;
	size_t reply_length = 0;
	int status = ask_host(&kind, sizeof(kind), CALL_TIMEOUT, &reply, &reply_length);

	if (status < 0)
		return status;
	seq_write(file, reply, reply_length);
	kfree(reply);
	return 0;
}

#define PROC_NAME "driver/unifi0"

static int __init unifi_init(void)
{
	unsigned int i;
	int err;

	for (i = 0; i < INTERFACES; i++) {
		interfaces[i].index = i;
		INIT_LIST_HEAD(&interfaces[i].inbox);
		INIT_WORK(&interfaces[i].work, interface_update);
	}
	interface_updates = alloc_ordered_workqueue("unifi_interfaces", 0);
	if (!interface_updates)
		return -ENOMEM;
	err = nac_csr_function_register(&wifi);
	if (err)
		goto free_workqueue;
	err = misc_register(&unifi_device);
	if (err)
		goto unregister_function;
	err = misc_register(&udi_device);
	if (err)
		goto deregister_unifi;
	if (!proc_create_single(PROC_NAME, 0444, NULL, proc_show)) {
		err = -ENOMEM;
		goto deregister_udi;
	}
	/* The chip's Wi-Fi comes up afresh with its driver. */
	nac_csr_send(NAC_CSR_WIFI_PROBED, 0, NULL, 0);
	return 0;

deregister_udi:
	misc_deregister(&udi_device);
deregister_unifi:
	misc_deregister(&unifi_device);
unregister_function:
	nac_csr_function_unregister(&wifi);
free_workqueue:
	destroy_workqueue(interface_updates);
	return err;
}

static void __exit unifi_exit(void)
{
	unsigned int i;

	remove_proc_entry(PROC_NAME, NULL);
	misc_deregister(&udi_device);
	misc_deregister(&unifi_device);
	nac_csr_function_unregister(&wifi);
	destroy_workqueue(interface_updates);
	for (i = 0; i < INTERFACES; i++) {
		interface_purge_queues(&interfaces[i]);
		interface_unregister(&interfaces[i]);
	}
	nac_csr_send(NAC_CSR_WIFI_REMOVED, 0, NULL, 0);
}

module_init(unifi_init);
module_exit(unifi_exit);
MODULE_DESCRIPTION("unifi_sdio of the emulated CSR9300: the Wi-Fi driver, relayed to the host's chip");
MODULE_LICENSE("GPL");
