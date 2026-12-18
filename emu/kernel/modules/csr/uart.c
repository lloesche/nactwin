// SPDX-License-Identifier: GPL-2.0-only
/*
 * uart for the emulated CSR9300. On the unit it is the Hydra driver's UART host interface, the
 * line discipline 19 that the firmware's scripts attach to the chip's UART with ldattach. The
 * emulated driver reaches the chip through hydra_core, so the discipline only takes the line:
 * what arrives on it is dropped.
 */
#include <linux/tty.h>
#include <linux/tty_ldisc.h>
#include <linux/init.h>
#include <linux/module.h>

/* The firmware's number for it (in the mainline kernel it is N_V253's). */
#define N_HCI_HYDRA 19

static int hydra_uart_open(struct tty_struct *tty)
{
	tty->receive_room = 65536;
	return 0;
}

static void hydra_uart_close(struct tty_struct *tty)
{
}

static void hydra_uart_receive(struct tty_struct *tty, const u8 *data, const u8 *flags,
			       size_t count)
{
}

static struct tty_ldisc_ops hydra_uart = {
	.owner = THIS_MODULE,
	.num = N_HCI_HYDRA,
	.name = "n_hci_hydra",
	.open = hydra_uart_open,
	.close = hydra_uart_close,
	.receive_buf = hydra_uart_receive,
};

static int __init hydra_uart_init(void)
{
	return tty_register_ldisc(&hydra_uart);
}

static void __exit hydra_uart_exit(void)
{
	tty_unregister_ldisc(&hydra_uart);
}

module_init(hydra_uart_init);
module_exit(hydra_uart_exit);
MODULE_DESCRIPTION("uart of the emulated CSR9300: line discipline 19");
MODULE_LICENSE("GPL");
MODULE_ALIAS_LDISC(N_HCI_HYDRA);
