# The devices of the emulated x86-64 machine: what crates/nac-emu gives QEMU on its command line,
# and what the machine type itself needs.
CONFIG_Q35=y
CONFIG_HPET=y

CONFIG_VIRTIO_PCI=y
CONFIG_VIRTIO_BLK=y
CONFIG_VIRTIO_GPU=y
CONFIG_VIRTIO_NET=y
CONFIG_VIRTIO_RNG=y
CONFIG_VIRTIO_SERIAL=y
CONFIG_VIRTIO_SND=y

CONFIG_SDHCI_PCI=y
CONFIG_USB_XHCI_PCI=y
