# Architecture

nactwin runs the original Continental NAC Wave 2 ARMv7 firmware unchanged inside a
hypervisor-accelerated virtual machine of the host's own architecture, replacing every piece of car
hardware with a self-contained emulated component. This document maps the real head unit onto
nactwin's layers, traces one request across the stack, catalogues every emulated component, walks
through the boot and power lifecycle, and shows what runs where.

Each emulated subsystem has its own topic document in `docs/` with wire formats, protocols, and
implementation details; this overview links to them rather than duplicating them.

## 1. The real car vs. nactwin

On the car, the head unit is an NXP i.MX6 Quad SoC running a vendor Linux 3.10 kernel with
Continental's drivers and ARMv7 user space, wired to its own peripherals and to the car's body
controller (BSI) and panoramic instrument cluster through a separate vehicle microcontroller (VUC).

In nactwin, the host desktop app (`nactwin.exe` on Windows) draws the cockpit — sidebar, both
screens, steering-wheel and panel controls — and launches QEMU's `q35` machine under hardware
virtualization (WHPX; the platform code keeps KVM on Linux possible). Our x86-64 Linux 6.6 kernel runs natively inside the
VM, while `qemu-arm` translates only the firmware's ARMv7 user-space processes. Each hardware
subsystem is replaced by a matching guest kernel driver, a native x86-64 guest daemon, or a
host-side Rust component.

```mermaid
flowchart TB
    subgraph car["Real car (Citroën C4 Grand Picasso II)"]
        direction TB
        car_user["Driver: displays, panel & wheel keys, roof SOS/assistance"]
        car_fw["ARMv7 NAC firmware (systemd, winston, Qt HMI, navigation, services)"]
        car_kern["Linux 3.10 i.MX BSP + vendor kernel modules"]
        car_soc["i.MX6 Quad SoC (4x Cortex-A9, Vivante GPU, CAAM, GPIOs, I2C, ESAI/SSI)"]
        car_lvds["7-inch LVDS touchscreen & 12-inch panoramic cluster (LVDS1/2 + touch UART)"]
        car_vuc["VUC (RH850 MCU, SPI + panel keys) <-> Car BSI (comfort CAN + wheel keys)"]
        car_board["Board chips: Dirana3 tuner/DSP, CSR9300 BT/Wi-Fi, SiRFstarV GNSS & gyro"]
        car_stor["Storage & USB: raw NAND (NBA/UBI), eMMC, USB4604 hub, ATB (roof buttons)"]

        car_user <--> car_lvds
        car_user --> car_vuc
        car_user --> car_stor
        car_fw <--> car_kern
        car_kern <--> car_soc
        car_soc <--> car_lvds
        car_soc <--> car_vuc
        car_vuc <--> car_lvds
        car_soc <--> car_board
        car_soc <--> car_stor
    end

    subgraph twin["nactwin (Host PC)"]
        direction TB
        subgraph twin_vm["QEMU q35 VM (WHPX on Windows / KVM on Linux)"]
            direction TB
            tfw["Unchanged ARMv7 NAC firmware (systemd, winston, Qt HMI, navigation, services)"]
            qarm["qemu-arm (binfmt_misc) + ARM shims (sw-output, soft-gpu/Mesa)"]
            gkern["Our x86-64 Linux 6.6 kernel & drivers (nac-nand, nac-audio, nac-i2c, nac-gpio, nac-positioning, caam-blob, vlow, CSR modules)"]
            gdaemons["Native x86-64 daemons: nac-vucd, nac-lvdsd, nac-diranad, nac-gnssd, nac-csrd"]

            tfw <--> qarm
            qarm <--> gkern
            gkern <--> gdaemons
        end

        subgraph twin_host["Host PC (Windows / Linux)"]
            direction TB
            h_io["QEMU devices: virtio-gpu (2D + virgl), virtio-sound, virtio-blk (NAND/maps), sdhci-pci (eMMC), qemu-xhci"]
            h_app["nactwin (sidebar, both screens, controls, BSI model, nac-cluster, car position)"]
            h_svcs["Host backends: nac-broadcast (FM/streams), nac-csr, nac-usb-hub, nac-atb, nac-usb"]

            h_io <--> h_app
            h_io <--> h_svcs
        end

        gdaemons <-->|"virtio-serial (vuc, lvds, position)"| h_app
        gdaemons <-->|"virtio-serial (radio, csr)"| h_svcs
        gkern <-->|"PCI / virtio / usb-redir"| h_io
    end
```

Key architectural choices reflected in this layout:

- **User-mode emulation inside a native VM:** System-emulating an ARM CPU spends most of its time
  in soft-MMU page faults and kernel context switches. Running our x86-64 Linux 6.6 kernel
  natively under WHPX or KVM and translating only ARMv7 user space through `qemu-arm` keeps the
  guest kernel fast while leaving every firmware binary untouched (see [usermode.md](usermode.md)).
- **Raw NAND with OOB semantics (`nac-nand`):** Rather than Linux's generic `block2mtd` (which
  models RAM-like MTD without out-of-band data), our guest kernel includes `nac-nand`, an
  MTD-over-block driver implementing the unit's 4 KiB page and 224-byte OOB flash geometry. Both
  UBI and the firmware's raw block manager (NBA) run unmodified on top of it (see
  [nand.md](nand.md)).
- **Self-contained, replaceable parts:** Each hardware system owns its own state and communicates
  across clean links (virtio-serial line protocols, `usb-redir`, or virtual buses). Digital PCM
  audio flows straight from `nac-audio` through QEMU's `virtio-sound-pci` to the host audio
  driver, while FM radio plays its live stream on the host through `nac-broadcast` controlled by
  `nac-diranad`'s tuner/DSP state (see [hardware.md](hardware.md), [emulator.md](emulator.md),
  [sound.md](sound.md), [broadcast.md](broadcast.md), and [dashboard.md](dashboard.md)).

## 2. Layer stack of one firmware process

Every firmware binary is a 32-bit ARMv7 soft-float ELF executable running under `qemu-arm`, which
is itself a 64-bit native x86-64 process inside the VM. When a firmware process makes a system
call, `qemu-arm` translates arguments, ioctl structures, and ABI-dependent read/write records
between 32-bit ARM and 64-bit x86-64 before invoking the native guest kernel.

The stack below traces a concrete interaction end to end: a finger touching the 7-inch touchscreen
in `nactwin` flowing up to `winston` and the Qt HMI, alongside `DispMgrDaemon` and
`NodeStateManager` issuing display-control ioctls down to `/dev/lvds_ts`.

```mermaid
flowchart TB
    l_fw["ARMv7 firmware: winston -> Qt HMI (touch), DispMgrDaemon & NodeStateManager (/dev/lvds_ts)"]
    l_qarm["qemu-arm: arm-records.patch (24-byte x86-64 to 16-byte ARM32 input_event) & arm-ioctl.patch"]
    l_kern["x86-64 Linux 6.6 kernel: uinput/evdev (/dev/input/localgestures0) & CUSE (/dev/lvds_ts)"]
    l_daemon["Native x86-64 guest daemon: nac-lvdsd (10 ms panel scan, 90 ms gesture look-ahead)"]
    l_qemu["QEMU q35: virtio-serial-pci port (nac-lvds) & loopback TCP touch link"]
    l_host["Host: nactwin cockpit pointer click on touchscreen"]

    l_fw <-->|"ARM32 input_event reads & /dev/lvds_ts ioctls"| l_qarm
    l_qarm <-->|"Native x86-64 read() / ioctl() syscalls"| l_kern
    l_kern <-->|"uinput event writes & CUSE ioctl dispatch"| l_daemon
    l_daemon <-->|"Virtio port handshake & touch lines"| l_qemu
    l_qemu <-->|"Touch link handshake & output pixel messages"| l_host
```

Three translation patterns cover every interface the firmware uses (details in
[usermode.md](usermode.md)):

- **Struct-converting translators in `qemu-arm`:** Standard Linux interfaces whose ABI differs
  between ARM32 and x86-64 — `evdev` `input_event` timestamps and ALSA timer records
  (`arm-records.patch`), ALSA PCM parameters, `I2C_RDWR`, legacy MTD OOB ioctls, `/dev/crypto`,
  wireless extensions (`WEXT`), and `iptables` netfilter sockets (`arm-ioctl.patch`,
  `nac-netfilter.patch`) — are converted by our `qemu-arm` patch series. Module loading and keyring
  system calls (`init_module`, `add_key`, `keyctl`) are forwarded by `nac-syscalls.patch`.
- **Raw fixed-width ioctl passthrough in `arm-ioctl.patch`:** Upstream `qemu-arm` rejects unknown
  ioctls with `ENOTTY`, so our own drivers (`/dev/gyro`, `/dev/pps_timestamp`, `/dev/vlow`,
  `nac-shm-access`) and CUSE `/dev/lvds_ts` are still registered in `arm-ioctl.patch` to lock and
  forward ARM32 buffers without struct conversion (also overriding mis-encoded sizes/directions for
  `/dev/lvds_ts`). Because `nac-defaults.patch` runs `qemu-arm` with guest base zero, embedded
  ARM32 pointers match numerically in the host process.
- **Plain `read`/`write` byte-framed devices:** Devices that exchange raw byte frames over ordinary
  `read` and `write` syscalls need no ioctl or record translation. For example, a BSI comfort-CAN
  update from `nactwin::bsi` crosses the VUC virtio-serial link to `nac-vucd`, which serves the
  channel frame on `/dev/vuc_can` through CUSE for `SensorFramework` to decode and publish to the
  HMI.

## 3. Emulated components

Every emulated part of the head unit and its surrounding vehicle systems, mapped from what the
firmware expects to the crates and topic documents that implement it:

| Unit part | What the firmware sees | Emulated with | Crate(s) | Doc |
|---|---|---|---|---|
| SoC CPU & ARMv7 userland | 4x Cortex-A9, ARMv7 soft-float EABI, `/proc/cpuinfo`, `/proc/device-tree` | QEMU `q35` under WHPX/KVM, x86-64 Linux 6.6, static `qemu-arm` (`binfmt_misc`) | `nac-emu`, `nac-init` | [usermode.md](usermode.md), [boot.md](boot.md) |
| Vehicle controller (VUC) & BSI | `/dev/vuc_*` channels (`vuc_sys`, `vuc_can`, `vuc_key`, `vuc_key2`, `vuc_aud`, `vuc_dia`, `vuc_swl`, `vuc_tra`, ...), `vuc` bus `sync_state` | `nac-vucd` (CUSE + virtio-serial `nac-vuc`), `nac-vuc-bus` kernel driver, host BSI state machine | `nac-vuc`, `nac-vucd`, `nac-cuse`, `nactwin` | [vuc.md](vuc.md) |
| Instrument cluster (12-inch) | Outgoing CAN frames on `/dev/vuc_can`, LVDS2 map pane (right half of `/dev/fb0`), cluster display-mode CAN requests | Pure host-side CAN decoder fed by VUC link, composited with LVDS2 feed in cockpit | `nac-cluster`, `nactwin` | [cluster.md](cluster.md), [dashboard.md](dashboard.md) |
| Displays & 2D/3D GPU | `/dev/fb0` (1600×480), `winston` output plugin, Vivante EGL/GLES & `GL_VIV_direct_texture` | `virtio-gpu-pci` (2D scanout) + optional `virtio-gpu-gl-pci` (3D `virgl`; omitted on `softpipe` fallback), `sw-output`, `soft-gpu` + Mesa | `sw-output`, `blit`, `fbdev`, `guest-runtime`, `soft-gpu`, `nac-emu` | [gpu-acceleration.md](gpu-acceleration.md), [winston-output-abi.md](winston-output-abi.md) |
| Touchscreen & LVDS back-channel | `/dev/lvds_ts` ioctls and `/dev/input/{localgestures0,globalgestures0,handwriting0}` | `nac-lvdsd` (CUSE + `uinput` + virtio-serial `nac-lvds`), host pointer input | `nac-lvds`, `nac-lvdsd`, `nac-cuse` | [lvds.md](lvds.md) |
| Dirana3 AM/FM tuners & audio DSP | I2C bus 2 (`/dev/i2c-2`), reset and handshake GPIOs, `avDiranaBoot` | `nac-diranad` (`/dev/nac-i2c-2`, `/dev/nac-gpio`, virtio-serial `nac-radio`), host transmitter/reception/stream engine | `nac-dirana`, `nac-diranad`, `nac-broadcast` | [dirana.md](dirana.md), [broadcast.md](broadcast.md) |
| Digital audio (ESAI & SSI) | ALSA cards `imxesai`, `soundbluetooth`, `soundtexttospee`, `soundsoundgener`, `snd-aloop` | `nac-audio` guest kernel driver backed by QEMU `virtio-sound-pci` | `nac-emu` | [sound.md](sound.md) |
| Bluetooth & Wi-Fi (CSR9300) | `/dev/ptap` (BCSP/BCCMD/HCI), `/dev/unifi0`, `/dev/unifiudi0`, `unifi0`/`unifi1` (WEXT), `/proc/driver/unifi0`, GPIOs | 9 Hydra/UniFi kernel modules (`hydra_core`, `unifi_sdio`, `nac_csr_link`, ...), `nac-csrd` (virtio-serial `nac-csr`), host idle chip | `nac-csr`, `nac-csrd`, `nac-emu` | [bluetooth-wifi-chip.md](bluetooth-wifi-chip.md) |
| GNSS receiver & inertial sensors | `/dev/ttymxc2` (SiRF binary), `/dev/pps_timestamp`, GNSS GPIOs, `/dev/gyro` & accelerometer on I2C bus 0 | `nac-positioning` guest kernel driver, `nac-gnssd` (virtio-serial `nac-position`), host position owner | `nac-gnss`, `nac-gnssd` | [positioning.md](positioning.md) |
| Raw NAND flash | `/dev/mtd0` (`nba`, 4 KiB + 224 B OOB), `/dev/mtd1` (`oops`), `/dev/mtd2` (`ubi`: rootfs, persist, rwdata, overlay) | `nac-nand` MTD-over-block kernel driver over `virtio-blk-pci` image + `nac-ubi-sysfs` | `nac-image`, `nac-emu`, `nac-init` | [nand.md](nand.md) |
| eMMC & navigation maps | `/dev/mmcblk1` (`/dev/emmc`: ImageIO raw, RO/RW datastores), `/media/datastore/nav` | QEMU `emmc` on second `sdhci-pci` host + read-only ext2 map image over `virtio-blk-pci` | `nac-image`, `nac-firmware`, `nac-emu`, `nac-init` | [emulator.md](emulator.md), [firmware-update.md](firmware-update.md) |
| Image I/O & exchange data | Factory boot records, hardware info, secured coding in NBA; `/proc/oip/ssw/shm_access` | Host NBA factory provisioning (`nac-image::factory`), `nac-init` handover to `nac-shm-access` driver | `nac-iio`, `nac-image`, `nac-init` | [imageio.md](imageio.md) |
| CAAM key sealing & EFS | `caam_blob` sysfs blob, `cbc(aes_blob)`, eCryptfs `blob_key`, `/dev/crypto` | Per-machine master key via QEMU `fw_cfg`, `caam-blob` & `ecryptfs-blob-key` kernel patches, `cryptodev` | `nac-emu` | [caam.md](caam.md) |
| SoC GPIOs & I2C buses | Seven GPIO banks via sysfs/gpiolib; four `/dev/i2c-*` buses and `/proc/device-tree/i2c-config` | `nac-gpio` (`/dev/nac-gpio` peripheral wire) and `nac-i2c` (`/dev/nac-i2c-*` user-space bus hosts) | `nac-gpio`, `nac-i2c`, `guest-daemon` | [gpio.md](gpio.md), [i2c.md](i2c.md) |
| Low-voltage detector & thermal | `/dev/vlow` (emergency flash page & supply events), thermal zone 0 (`imx_thermal_zone`) | `vlow_handler` kernel driver (driven from VUC link `supply` commands) and `nac-soc-thermal` driver (steady 45 °C) | `nac-vuc`, `nac-vucd` | [vlow.md](vlow.md), [thermal.md](thermal.md) |
| Continental kernel devices | `/dev/watchdog`, `/dev/conti_kmod_tracing`, `/dev/conti_usbdiag` | `conti_wdog` (lifesign watched by `nac-vucd`), `conti_kmod_tracing`, `conti_usbdiag` kernel drivers | `nac-vuc`, `nac-vucd` | [conti-devices.md](conti-devices.md) |
| Onboard USB hub & host USB | USB4604 hub & Hub Feature Controller on Bus 3; physical USB devices on Bus 1/2 (`usbmgr`) | Two `qemu-xhci` controllers; `nac-usb-hub` over `usb-redir`; `nac-usb` (`usbipd-win` + `usb-redir` QMP hot-plug on Windows) | `nac-usb-hub`, `nac-usb`, `nac-link`, `nac-emu` | [usb.md](usb.md) |
| Telematics box (ATB / BTA) | USB CDC Ethernet (`usb0`), private subnet, MQTT client to head-unit broker | Host `nac-atb` over QEMU `usb-redir`, gated slirp network, MQTT client, cockpit roof buttons | `nac-atb`, `nac-link`, `nac-emu`, `nactwin` | [atb.md](atb.md), [connectivity.md](connectivity.md) |
| Factory station & debug UART | Factory Ethernet (`usb0`) + FTP server (`ups-loader`); debug console (`/dev/ttymxc0`) | `nac-factory` (smoltcp + FTP over `virtio-net-pci` / QEMU `stream` netdev); QEMU 16550 `ttyS0` aliased to `ttymxc0` on cockpit laptop | `nac-factory`, `nac-link`, `nac-emu`, `nactwin` | [emulator.md](emulator.md), [dashboard.md](dashboard.md) |

## 4. Boot and lifecycle sequence

Just like the real unit, a brand-new machine progresses through three distinct boot modes chosen by
the host's bootloader logic (`nac-emu::bootloader`): **FactoryLoad** (once, to provision
persistence resource tables), **Update** (whenever the eMMC is blank or a new firmware image is
supplied), and **Normal** (production). QEMU runs with `-no-reboot`, so every guest reboot returns
control to the host, which picks the next boot mode and relaunches QEMU cleanly.

Once production boots, the simulated BSI (`nactwin::bsi`) and the emulated VUC power state machine
(`nac-vuc::power`) drive the firmware's application modes (`Booting` → `UserOn` / `VisualOff` →
`Shutdown` → `PowerOff`), matching the real vehicle's wake, ignition-off, economy-mode, and
standby transitions.

```mermaid
sequenceDiagram
    participant App as nactwin / nac-emu + BSI
    participant QEMU as QEMU q35 (WHPX/KVM)
    participant Init as nac-init (x86-64)
    participant FW as ARMv7 Firmware (qemu-arm)
    participant VUC as nac-vucd (VUC)

    App->>App: Probe hypervisor & GPU, prepare NAND/eMMC/DTB/initramfs

    opt Stage 1: Fresh unit (FactoryLoad)
        App->>QEMU: Start VM (BootMode::FactoryLoad) + nac-factory FTP station
        QEMU->>Init: Boot x86-64 Linux 6.6 kernel
        Init->>Init: Attach nac-nand/UBI, install rootfs/tsw volumes, unpack update system, register qemu-arm
        Init->>FW: Exec update /init (oip-cpi-usbboot.target)
        FW->>App: ups-loader fetches install.txt & installs persistence RCTs over usb0
        FW-->>App: Report factory success
        App->>App: Record factory-loaded
        App->>QEMU: Stop VM for next stage
    end

    opt Stage 2: Blank eMMC or new firmware (Update)
        App->>QEMU: Start VM (BootMode::Update) with update seed & medium
        QEMU->>Init: Boot x86-64 Linux 6.6 kernel
        Init->>Init: Update rootfs/tsw volumes if changed, unpack update system, register qemu-arm
        Init->>FW: Exec update /init
        FW->>FW: Partition/format eMMC (rebooting once if blank), unpack datastores, install opkg packages
        FW-->>App: Announce update complete & reboot (exits QEMU)
        App->>App: Write installed-firmware.stamp
    end

    Note over App,VUC: Stage 3: Production boot & VUC power lifecycle
    App->>QEMU: Start VM (BootMode::Normal) & attach host links
    QEMU->>Init: Boot x86-64 Linux 6.6 kernel
    Init->>Init: Attach nac-nand/UBI, reconcile overlay manifest, mount rootfs + overlayfs
    Init->>Init: Register qemu-arm in binfmt_misc (flag F), switch_root, run power-on programs, start avDiranaBoot
    Init->>FW: Exec /sbin/init (early-init -> systemd)
    FW->>VUC: Start native x86-64 daemons (nac-vucd, nac-lvdsd, nac-diranad, nac-gnssd, nac-csrd)
    App->>VUC: Send BSI comfort-CAN snapshot (ignition, phase, economy, language)
    Note over VUC: Power state: Booting
    FW->>VUC: NodeStateManager opens /dev/vuc_sys & sends ready
    VUC->>FW: Request UserOn (ignition on / knob) or VisualOff (door/unlock wake)
    FW-->>VUC: Acknowledge UserOn (HMI & LVDS active) or VisualOff (blank & muted)
    Note over VUC: Power state: UserOn (or VisualOff on silent wake)

    App->>VUC: Ignition off (START/STOP)
    VUC->>FW: Request VisualOff (or stay in UserOn when after-run option is on)
    FW-->>VUC: Acknowledge VisualOff (Linux stays running for instant resume)
    Note over VUC: Power state: VisualOff

    App->>VUC: BSI bus sleep timer expires (switch-to-standby -> standby)
    Note over VUC: Power state: Shutdown (normal 100 s + 13 s LVDS down, or fast 12 s)
    VUC->>FW: Request normal Shutdown (or fast shutdown when closing app)
    FW-->>VUC: Flush state, unmount writable volumes, acknowledge Shutdown
    Note over VUC: Power state: PowerOff
    VUC-->>App: Emit power off
    App->>QEMU: Sync guest storage & stop VM
```

Additional lifecycle details:

- **Instant resume & power cut:** Switching START/STOP back on before the BSI bus sleep timer
  expires moves the unit straight from `VisualOff` back to `UserOn` without rebooting. Holding
  START/STOP for three seconds after ignition off drops the supply line on `/dev/vlow` and cuts
  power immediately (see [vuc.md](vuc.md#ignition) and [vlow.md](vlow.md)).
- **Watchdog & automated verification:** If systemd stops petting `/dev/watchdog` or a VUC startup
  timer expires, the emulated VUC resets the unit just like the real car (configurable to log-only
  via `--watchdog log`). The `nac-check` tool (`make check-lifecycle`) exercises this entire
  fresh-unit sequence from `FactoryLoad` through `Update` to a sustained production HMI hold (see
  [emulator.md](emulator.md#running-it)).

## 5. What runs where

nactwin keeps a sharp boundary between what we build and what comes from the firmware update, and
between native execution and ARM translation:

```mermaid
flowchart LR
    subgraph host["Host PC (native Rust + QEMU)"]
        h_ours["Ours: nactwin, nac-emu, nac-image, nac-firmware, nac-broadcast, nac-csr, nac-atb, nac-usb-hub, nac-usb, nac-factory, nac-check, QEMU + ANGLE"]
    end

    subgraph vm_native["VM: x86-64 native (WHPX / KVM)"]
        direction TB
        k_ours["Ours (kernel): Linux 6.6 + custom drivers & CSR/cryptodev modules"]
        d_ours["Ours (daemons & init): nac-init, nac-vucd, nac-lvdsd, nac-diranad, nac-gnssd, nac-csrd"]
        q_ours["Ours (translator): static qemu-arm (ioctl, record, syscall & netfilter patches)"]
    end

    subgraph vm_arm["VM: ARMv7 user space (under qemu-arm)"]
        direction TB
        a_ours["Ours (shims & overlay): libwlxs-sw-output.so, soft-gpu + Mesa, systemd/udev overlay"]
        a_fw["Firmware (unchanged): early-init, systemd 204, GENIVI stack, winston, Qt HMI, TomTom nav, Cinemo, brsCore, Synergy BT/Wi-Fi"]
    end

    h_ours <-->|"QMP, VNC, virtio-serial, usb-redir, virtio-blk/sound/gpu"| k_ours
    k_ours <-->|"CUSE, uinput, nac-i2c, nac-gpio, virtio ports"| d_ours
    k_ours <-->|"Native x86-64 syscalls"| q_ours
    q_ours <-->|"ARMv7 syscalls, ioctls, evdev/ALSA, MTD"| a_fw
    q_ours <-->|"ARMv7 DRM & fbdev ioctls"| a_ours
    a_ours <-->|"EGL/GLES & Wayland output plugin ABI"| a_fw
```

| Execution zone | Ours (nactwin) | Firmware's (unchanged) |
|---|---|---|
| **Host PC** (Windows / Linux) | `nactwin` (cockpit UI, sidebar, BSI model, `nac-cluster`, car position owner), `nac-emu` (`nac-boot`), `nac-image`, `nac-firmware` (`nac-unpack`), `nac-broadcast`, `nac-csr`, `nac-atb`, `nac-usb-hub`, `nac-usb` (Windows), `nac-factory`, `nac-check`, bundled QEMU and ANGLE (Windows) | Decrypted update inputs on disk only (`rootfs.fsn`, `tsw.fsn`, update seed/medium, map image) |
| **VM — x86-64 kernel** (Linux 6.6) | Kernel config (`nac-x86.config`), all patches in `emu/kernel/series` (`nac-nand`, `nac-audio`, `nac-i2c`, `nac-gpio`, `nac-positioning`, `caam-blob`, `ecryptfs-blob-key`, `vlow_handler`, `nac-shm-access`, `nac-vuc-bus`, `nac-soc-thermal`, `conti_*`, `nac-ubi-sysfs`, `nac-wext`, `x86-dtb`, `qemu-setup-dtb`), CSR modules, and `cryptodev` | None (the unit's Linux 3.10 kernel and `.ko` binaries never run) |
| **VM — Native x86-64 user space** | `nac-init`, patched static `qemu-arm`, the five static musl hardware daemons (`nac-vucd`, `nac-lvdsd`, `nac-diranad`, `nac-gnssd`, `nac-csrd`), and x86-64 guest test tools (`nac-vlow-test`, `nac-gpio-test`) | None |
| **VM — ARMv7 user space** (under `qemu-arm`) | Two ARMv7 replacement shared libraries linked against the firmware's EGLIBC 2.11 (`sw-output` with `blit`/`fbdev`/`guest-runtime`, `soft-gpu` with `guest-runtime` + Mesa), ARMv7 tools (`nac-bench`, `probe`), and the overlayfs emulation units/udev rules (`nac-image::emulation`) | Everything from `rootfs.fsn`, eMMC datastores, and the update system: `early-init`, systemd 204, D-Bus, GENIVI services, `winston`, Qt 5 HMI, TomTom navigation (`GenKit`, `NavKitApp`), Cinemo media engine, `brsCore`, `avDiranaBoot`, Synergy BT/Wi-Fi stacks, `usbmgr`, `TelematicBoxManagerSvc`, ConnMan, `ups-loader` |

Two design rules explain why the boundary sits here:

- **Why the two graphics libraries are ARMv7 while the five daemons are x86-64:** `sw-output` and
  `soft-gpu` are shared libraries loaded directly into ARMv7 firmware processes (`winston`, Qt
  Quick, TomTom navigation), so they must match the firmware's ARMv7 soft-float EGLIBC ABI. The
  five hardware daemons are independent processes talking only to the kernel and virtio-serial
  ports, so running them as native x86-64 musl binaries avoids translation overhead completely.
- **Why the firmware image stays untouched:** Every emulator unit, udev rule, replacement library,
  and configuration override is applied in the overlayfs writable layer by `nac-image::emulation`
  and tracked by `installed.manifest` (see [emulator.md](emulator.md#overlay-manifest)). Removing
  an override from the overlay restores the firmware's original file cleanly on the next boot.
