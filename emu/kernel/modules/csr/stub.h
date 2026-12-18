/* SPDX-License-Identifier: GPL-2.0-only */
/*
 * A module of the Hydra driver that the emulated chip needs no counterpart for: the firmware's
 * scripts load and unload it, and that is all it has to allow.
 */
#ifndef NAC_CSR_STUB_H
#define NAC_CSR_STUB_H

#include <linux/init.h>
#include <linux/module.h>

#define NAC_CSR_STUB(description)                               \
	static int __init stub_init(void) { return 0; }         \
	static void __exit stub_exit(void) {}                   \
	module_init(stub_init);                                 \
	module_exit(stub_exit);                                 \
	MODULE_DESCRIPTION(description);                        \
	MODULE_LICENSE("GPL")

#endif
