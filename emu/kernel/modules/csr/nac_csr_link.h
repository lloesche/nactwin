/* SPDX-License-Identifier: GPL-2.0-only */
/*
 * The chip link of the emulated CSR9300 (nac_csr_link.c): how the chip's functions in the guest
 * reach the chip on the host.
 *
 * The link carries frames: a kind byte, an id and the payload's length (little-endian 32-bit
 * words), then the payload. The kinds are the host's too (crates/nac-csr/src/link.rs, whose
 * tests read this file). A function of the chip (the Bluetooth side's hydra_core, the Wi-Fi
 * driver unifi_sdio) registers for the frames of its kinds from the chip and sends its own; both
 * load and unload with the firmware's scripts, while the link stays.
 */
#ifndef NAC_CSR_LINK_H
#define NAC_CSR_LINK_H

#include <linux/fs.h>
#include <linux/poll.h>
#include <linux/spinlock.h>
#include <linux/types.h>
#include <linux/wait.h>

enum nac_csr_frame_kind {
	/* The packet tap, /dev/ptap (hydra_core). */
	NAC_CSR_PTAP_OPENED = 1,
	NAC_CSR_PTAP_REQUEST = 2,
	NAC_CSR_PTAP_CLOSED = 3,
	NAC_CSR_PTAP_MESSAGE = 4,
	/* hydra_core loaded: the chip powers up. */
	NAC_CSR_RESET = 5,
	/* From the chip: it has started afresh, everything the functions had with it is gone. */
	NAC_CSR_CHIP_RESET = 6,
	/* The Wi-Fi driver (unifi_sdio). */
	NAC_CSR_WIFI_PROBED = 16,
	NAC_CSR_WIFI_REMOVED = 17,
	NAC_CSR_UNIFI_OPENED = 18,
	NAC_CSR_UNIFI_WRITE = 19,
	NAC_CSR_UNIFI_CLOSED = 20,
	NAC_CSR_UNIFI_READ = 21,
	NAC_CSR_WIFI_CALL = 22,
	NAC_CSR_WIFI_RETURN = 23,
	NAC_CSR_WIFI_INTERFACE = 24,
	/* The interfaces' data path and wireless events. */
	NAC_CSR_WIFI_TRANSMIT = 25,
	NAC_CSR_WIFI_RECEIVE = 26,
	NAC_CSR_WIFI_EVENT = 27,
};

#define NAC_CSR_KIND(kind) (1u << (kind))
/* The kinds the chip sends; the others are the guest's. */
#define NAC_CSR_FROM_CHIP                                                                      \
	(NAC_CSR_KIND(NAC_CSR_PTAP_MESSAGE) | NAC_CSR_KIND(NAC_CSR_CHIP_RESET) |              \
	 NAC_CSR_KIND(NAC_CSR_UNIFI_READ) | NAC_CSR_KIND(NAC_CSR_WIFI_RETURN) |               \
	 NAC_CSR_KIND(NAC_CSR_WIFI_INTERFACE) | NAC_CSR_KIND(NAC_CSR_WIFI_RECEIVE) |          \
	 NAC_CSR_KIND(NAC_CSR_WIFI_EVENT))

/* The most a frame's payload carries. */
#define NAC_CSR_MAX_PAYLOAD (64 * 1024)

/* A function of the chip. */
struct nac_csr_function {
	/* The kinds from the chip it takes (NAC_CSR_KIND bits). */
	u32 kinds;
	/*
	 * Called for each such frame, in the order the chip sent them, in atomic context with the
	 * link's lock held: it must not send. The payload is only valid during the call.
	 */
	void (*receive)(u8 kind, u32 id, const u8 *payload, size_t length);
	/* The chip has gone, or started afresh (same context as receive). */
	void (*reset)(void);
};

/*
 * Sends a frame of a guest's kind to the chip, its payload copied (process context): 0, or
 * -ENOTCONN while nothing carries the link to the chip, -ENOBUFS when too much waits, -ENOMEM
 * or -EINVAL.
 */
int nac_csr_send(u8 kind, u32 id, const void *payload, size_t length);
/* The same, callable from atomic / softirq context (e.g. ndo_start_xmit). */
int nac_csr_send_atomic(u8 kind, u32 id, const void *payload, size_t length);
/* The same, the payload from user space (-EFAULT if it can't be read). */
int nac_csr_send_user(u8 kind, u32 id, const void __user *payload, size_t length);
/* Gives function its kinds' frames from now on: 0, or -EBUSY if another takes one of them. */
int nac_csr_function_register(const struct nac_csr_function *function);
/* Ends the function's frames: no call of it is running or follows once this returns. */
void nac_csr_function_unregister(const struct nac_csr_function *function);

/*
 * What an open of a function's device reads: the chip's messages for it, one per read(2), as
 * datagrams (a read too short for one gets its beginning). Once the chip has gone, a read
 * finding nothing fails with -EIO.
 */
struct nac_csr_reads {
	spinlock_t lock;
	struct list_head messages;
	/* What they hold: bounded, a reader that doesn't read loses the newest. */
	size_t bytes;
	bool ended;
	wait_queue_head_t readable;
};

void nac_csr_reads_init(struct nac_csr_reads *reads);
/* Queues a copy of a message for the reader (any context). */
void nac_csr_reads_push(struct nac_csr_reads *reads, const u8 *data, size_t length);
/* The chip has gone: wakes the reader, whose reads fail once it has read what is queued. */
void nac_csr_reads_end(struct nac_csr_reads *reads);
ssize_t nac_csr_reads_read(struct nac_csr_reads *reads, struct file *file, char __user *data,
			   size_t count);
__poll_t nac_csr_reads_poll(struct nac_csr_reads *reads, struct file *file, poll_table *wait);
/* Drops what is queued (the open is closing). */
void nac_csr_reads_free(struct nac_csr_reads *reads);

#endif
