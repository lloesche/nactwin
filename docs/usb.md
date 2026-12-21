# USB

The emulated head unit attaches two PCI xHCI host controllers (`qemu-xhci`) at pinned PCI slots
so Linux always probes them in fixed order regardless of optional PCI devices:

- a primary controller (`usb.0`, PCI slot `0x18`, five USB 2.0 ports on Bus 1 and four SuperSpeed
  USB 3.0 ports on Bus 2) for the telematics box and hot-plugged physical host USB devices;
- a dedicated onboard-hub controller (`usb-onboard.0`, PCI slot `0x19`, two USB 2.0 ports on
  Bus 3 and one unused USB 3.0 root port on Bus 4) carrying the unit's emulated Microchip USB4604
  hub and Hub Feature Controller on Bus 3.

## Emulated USB topology

| Port | Device | Purpose |
|---|---|---|
| `usb.0`, `port=1` | Telematics box (`nac-atb`, [`atb`](../crates/nac-emu/src/atb.rs)) | Attached when the car has a telematics box (the default), enumerating as Bus 1, device address 2 (`usb0`). |
| `usb.0`, remaining ports | Physical USB passthrough ([`nac-usb`](../crates/nac-usb)) | Four free USB 2.0 ports (Bus 1) and four SuperSpeed USB 3.0 ports (Bus 2) for hot-plugging host flash drives or phones over QMP (`usb-redir`). |
| `usb-onboard.0`, `port=1` | Onboard USB 2.0 hub (`0x0424:0x4604`, [`nac-usb-hub`](../crates/nac-usb-hub)) | Emulates the Wave 2 unit's four-port SMSC/Microchip USB4604 hub (High-Speed Single-TT) over `usb-redir`, enumerating as Bus 3, device address 2. |
| `usb-onboard.0`, `port=2` | Hub Feature Controller (`0x0424:0x2530`, [`nac-usb-hub`](../crates/nac-usb-hub)) | Emulates the USB4604's integrated vendor configuration function (`bInterfaceClass = 0xff`) over `usb-redir`, enumerating as Bus 3, device address 3. |

### Onboard USB4604 hub (`0x0424:0x4604`) and Hub Feature Controller (`0x0424:0x2530`)

On the real Wave 2 unit, the i.MX6's third USB bus connects to a four-port Microchip USB4604
compound hub whose downstream ports serve the external USB sockets and the telematics box (port 3).
The chip presents two USB functions on Bus 3, and the sensor framework's USB plug-in monitors both
through libusb:

- **Hub function (`0x0424:0x4604`, Bus 3, device address 2):** the plug-in locates the external hub
  specifically at Bus 3, device address 2 (`bDeviceClass = 0x09`) to fetch its USB 2.0 hub
  descriptor (`GET_DESCRIPTOR`, descriptor type `0x29`) and poll per-port status
  (`GET_PORT_STATUS`, `bmRequestType = 0xa3`), while its charge-manager thread opens
  `0x0424:0x4604` by VID:PID to check user-port device presence;
- **Hub Feature Controller (`0x0424:0x2530`, Bus 3, device address 3):** the over-current monitor
  thread opens `0x0424:0x2530` (retrying once a second while absent) and reads Microchip vendor
  registers (`bmRequestType = 0xc1`, `bRequest = 0x04`): register `0x0936` (PIO43, telematics box
  VBUS high on bit 3) and register `0x0839` (PIO19, telematics box over-current active-low, bit 3
  high when healthy).

[`nac-usb-hub`](../crates/nac-usb-hub) emulates both functions as a pure state machine on the host
over `usb-redir` via `nac-link`'s shared `UsbRedirLink` runner (owned by each machine start in
`nac-emu`). Both functions match the car's USB string descriptors: the hub (`0x0424:0x4604`)
exposes no manufacturer or product strings, and the Hub Feature Controller (`0x0424:0x2530`)
exposes no manufacturer string and product string `"Bridge device"`. The hub function answers
standard USB 2.0 hub class requests (accepting both `wValue = 0x2900` and `0x0000` for
`GET_DESCRIPTOR`, tracking per-port power state, and reporting no over-current), while the HFC
function exposes a vendor-specific interface (`0xff`) answering Microchip sequential register reads
and writes (`0xc1`/`0x41`, `0x04`/`0x03`) with healthy VBUS and over-current defaults. The primary
controller keeps four SuperSpeed ports (`p3=4`) for USB 3.0 passthrough, and the onboard-hub
controller keeps one unused SuperSpeed port (`p3=1`) so Linux's xHCI hub driver does not log a
zero-port configuration error.

In the real car, the Hub Feature Controller (`0x0424:0x2530`) sits internally behind the hub on
port 5 (`/sys/bus/usb/devices/3-1.5`), whereas QEMU's `usb-redir` cannot parent child devices
behind a redirected hub, so the emulator attaches it on the same bus as a sibling
(`/sys/bus/usb/devices/3-2`, Bus 3 device 3). An audit of the firmware's udev rules,
`libUsbPlugIn.so`, `usbmgr_main`, `USBManagerApplication`, `libAfwUSBFrameworkService.so` and
`conti_usbdiag` confirmed that nothing depends on the `3-1.5` parent-child path: `libUsbPlugIn.so`
locates `0x0424:0x4604` by `(bus 3, device 2, class 0x09)` and opens `0x0424:0x2530` by VID:PID
(`libusb_open_device_with_vid_pid`), while `conti_usbdiag` matches `0x0424:0x2530` by VID:PID and
interface class `ff/ff/ff`.

## USB passthrough

Physical USB devices plugged into the host computer (a USB flash drive, a phone) can be passed
through to the emulated head unit's USB host controller (`qemu-xhci`, bus `usb.0`), where the guest
Linux USB stack and firmware USB manager (`usbmgr`) see them on the emulated USB bus.

### Architecture and platform backends

The host crate [`nac-usb`](../crates/nac-usb) exposes a small platform-neutral interface —
`UsbBackend` and `AttachedEndpoint` — for listing host USB devices (not shared / shared /
attached), sharing or unsharing a device, running optional setup or firewall actions, and opening
an attached device as a loopback `usb-redir` TCP endpoint for QEMU. The `usb-redir` wire codec in
`nac-link`, the QMP hot-plug calls in `nac-emu`, and `nactwin`'s sidebar worker and view talk only
to this interface. Today Windows is the only implemented backend (bridging `usbipd-win` into
`usb-redir`); other platforms compile and run with `UnsupportedBackend`, displaying `"No USB
backend on this platform yet."` in the sidebar. Planned backends behind the same interface are
Linux — QEMU's `usb-host` with a polkit-installed udev rule, which is the simpler and more faithful
choice on Linux because QEMU drives libusb natively without a separate USB/IP bridge while the udev
rule grants device access without running the app as root — and macOS (a small setuid-root
`usb-redir` server set up once).

On Windows, the backend bridges physical devices served by
[`usbipd-win`](https://github.com/dorssel/usbipd-win) into QEMU's `usb-redir` device:

```text
Physical USB device (Windows)
  ↕  VBoxUSBMon / VBoxUSB (usbipd-win service, captures only while attached)
127.0.0.1:3240  (USB/IP v1.1.1 TCP server)
  ↕  nac-usb Windows backend (pure Rust protocol bridge, host side)
127.0.0.1:<ephemeral>  (usb-redir v0.7 TCP socket)
  ↕  QEMU usb-redir device (hot-plugged via QMP onto qemu-xhci bus usb.0)
Guest Linux xhci-pci → udev / libusb → firmware usbmgr
```

- **Enumeration:** runs `usbipd state` (JSON, no administrator privileges) to list connected
  physical USB devices with their bus id, vendor and product ids, description, and sharing state.
- **One-shot elevation:** sharing, stopping sharing, and the opt-in firewall restriction run single
  commands elevated through a thin Win32 `ShellExecuteExW` (`"runas"`) FFI layer inside the Windows
  backend so `nactwin` itself never runs as administrator.
- **Protocol bridge:** imports the chosen bus id via USB/IP `OP_REQ_IMPORT`, fetches the device's
  USB configuration descriptors, binds an ephemeral loopback TCP listener, and translates
  `usb-redir` packets (`Control`, `Bulk`, `Interrupt`, `Reset`, `SetConfiguration`,
  `SetAltSetting`, `StartInterruptReceiving`, `CancelDataPacket`) into asynchronous USB/IP URBs
  (`USBIP_CMD_SUBMIT`, `USBIP_CMD_UNLINK`).
- **Hot-plug (`nac_emu::qmp`):** `nactwin` attaches and detaches devices on a running machine
  through QMP `chardev-add` + `device_add` (`driver=usb-redir`, `bus=usb.0`) and `device_del`
  (QEMU's `usb-redir` unrealize removes the backing chardev itself). Stopping or switching off the
  head unit, or closing the app, closes the endpoint immediately and returns every device to the
  host.
- **No guest changes:** the guest kernel needs neither `vhci-hcd` nor any network access to the
  host, preserving the emulator's network isolation.

### Why `usbipd-win` + `usb-redir` on Windows

Three Windows USB passthrough routes were evaluated:

| Route | Host driver | Reversible without manual driver restore? | Status on Windows 11 |
|---|---|---|---|
| QEMU `usb-host` (WinUSB / Zadig) | Replaces each device's driver with WinUSB/libusbK | No: breaks native Windows drivers (Explorer, iTunes / Apple Devices) until restored in Device Manager | Works, but breaks normal host use |
| `usb-redir` + Daynix `UsbDk` | `UsbDk.sys` hub filter driver | Yes (dynamic redirect) | Last upstream release is [v1.0.22 (2020)](https://github.com/daynix/UsbDk/releases); Windows 11 24H2 boot hangs / USB lockouts reported in [daynix/UsbDk#134](https://github.com/daynix/UsbDk/issues/134) |
| **`usbipd-win` + `nac-usb` (`usb-redir`)** | VirtualBox `VBoxUSBMon` / `VBoxUSB` drivers shipped by `usbipd-win` | **Yes:** normal `bind` leaves the Windows driver active while detached; closing the socket returns the device at once | Actively maintained ([dorssel/usbipd-win](https://github.com/dorssel/usbipd-win)) |

In upstream QEMU (`hw/usb/host-libusb.c`), `usb_host_init` only calls
`libusb_set_option(ctx, LIBUSB_OPTION_LOG_LEVEL, loglevel)` and never selects
`LIBUSB_OPTION_USE_USBDK`. QEMU's `usb-host` device therefore uses libusb's WinUSB backend on
Windows rather than `UsbDk`.

### Using USB passthrough in `nactwin`

All setup and day-to-day actions happen in the **USB** section of the sidebar — no terminal
commands are required, and `nactwin` itself never runs as administrator. Only the single privileged
step displays a Windows UAC prompt.

1. **Install `usbipd-win` (one-time):** if `usbipd-win` is not installed, the USB section explains
   that it is required and shows **Install usbipd-win**. Clicking it runs:

   ```powershell
   winget install --id dorssel.usbipd-win --exact --accept-package-agreements --accept-source-agreements
   ```

   This accepts the winget package and source agreements automatically (the MSI installer prompts
   for elevation) and refreshes the device list when finished.
2. **Local-network exposure notice:** `usbipd-win` listens on all interfaces (`[::]:3240`) and its
   installer creates an inbound Windows Defender Firewall rule named `usbipd` allowing TCP port
   `3240` from `LocalSubnet` on **Any** firewall profile. Because USB/IP has no authentication, any
   shared device can be attached by another machine on the same local network. `nactwin` checks
   this rule read-only; if it allows connections beyond loopback, the USB section explains the
   exposure and offers **Restrict to this PC**. Clicking it runs elevated
   `Set-NetFirewallRule -DisplayName usbipd -RemoteAddress 127.0.0.1,::1` (never changed unasked;
   note that restricting to loopback prevents WSL 2 from reaching `usbipd-win` over the virtual
   switch).
3. **Share a device (one-time per device):** click **Share** next to an unshared device. That
   prompts once for UAC and runs `usbipd bind --busid <id>` (never `--force`), leaving the device's
   Windows driver active while detached. Declining the UAC prompt shows a quiet `"Not shared"` note
   rather than an error. Sharing persists across replugs and reboots, so you only confirm once per
   device. (Devices previously bound externally with `--force` are flagged with a `driver replaced`
   warning in the sidebar.)
4. **Attach and detach (no elevation):** with the head unit running, click **Attach** next to any
   shared device. Click **Detach** — or switch off the head unit / close `nactwin` — to return the
   device to Windows immediately.
5. **Stop sharing:** click **Stop sharing** next to any shared device to unbind it via elevated
   `usbipd unbind --busid <id>`.

### Manual fallback and uninstall

If you prefer the command line, or want to remove `usbipd-win` completely (all commands below
except `usbipd list` require an elevated Administrator PowerShell):

```powershell
# Install or check devices (accepts the winget package and source agreements)
winget install --id dorssel.usbipd-win --exact --accept-package-agreements --accept-source-agreements
usbipd list

# Share / stop sharing one device (without --force)
usbipd bind --busid <BUSID>
usbipd unbind --busid <BUSID>

# Restrict inbound firewall rule to loopback only
Set-NetFirewallRule -DisplayName usbipd -RemoteAddress 127.0.0.1,::1

# Unbind every device (required before uninstall, especially any force-bound device) and uninstall
usbipd unbind --all
winget uninstall dorssel.usbipd-win
```

You can also uninstall **usbipd-win** from Windows Settings → Installed apps after running
`usbipd unbind --all`. The uninstaller removes the `usbipd` firewall rule; verify with
`Get-NetFirewallRule -DisplayName usbipd`.

### Supported transfers and limits

- **Supported:** Control, Bulk, and Interrupt transfers (including continuous Interrupt IN streams,
  URB cancellation, and USB device reset), configuration and alternate setting changes, and
  hot-plug / hot-unplug (clicking Detach or stopping the head unit is verified live; physical
  unplug cleanup is currently covered by the loopback bridge test).
- **Isochronous transfers (not implemented):** `nac-usb` does not bridge isochronous endpoints;
  `StartIsoStream` and `StopIsoStream` requests are answered with `Invalid` cleanly so the guest
  does not wedge.

## Open questions

- **iPhone wired CarPlay USB role switch:** During wired CarPlay negotiation, an iPhone switches
  its USB role/configuration and disconnects/re-enumerates on the bus. How `usbipd-win` and the
  guest handle that disconnect and re-enumeration is untested and may break or prevent wired
  CarPlay passthrough over USB/IP. Live testing with an iPhone is still open.

## Status

- **Verified:**
  - Unit and loopback tests for the emulated onboard Microchip USB4604 hub (`0x0424:0x4604`) and
    Hub Feature Controller (`0x0424:0x2530`): USB 2.0 device/configuration/string/hub descriptors,
    per-port power and status, sequential vendor registers, background `usb-redir` handshakes
    (including paused-start attach after resume and timeout retries), cancellation via
    `Deadline`/`Stop`, and teardown; plus the platform-neutral `UsbBackend`
    interface and `UnsupportedBackend` fallback, `usbipd state` JSON parsing, elevated argument validation and
    `SHELLEXECUTEINFOW` ABI layout, read-only Windows Firewall exposure parsing, USB configuration
    descriptor parsing, USB/IP v1.1.1 and `usb-redir` v0.7 wire codecs, the byte-bounded pure
    bridge state machine, QMP `chardev-add`/`device_add`/`device_del` hot-plug, and the `nactwin`
    worker's share/unshare/install/notice/attach/detach lifecycle.
  - End-to-end live verification on Windows with `usbipd-win` v5.3.0 and a physical SuperSpeed
    USB 3.0 flash drive hot-plugged onto a full production NAC firmware boot (`qemu-xhci`, bus
    `usb.0`): read-only Windows Firewall inspection detected the default LAN-open rule without
    modifying it, the one-shot `ShellExecuteExW` (`"runas"`) elevation path shared and unshared
    the drive without replacing its Windows driver, `nac-usb` imported the device, QEMU attached it
    over `usb-redir`, the guest kernel enumerated it at SuperSpeed (`xhci_hcd` + `usb-storage` /
    `sda1`), the firmware's udev and media stack detected and mounted the FAT partition under
    `/media` while `usbmgr` stayed active, files were read directly from the mounted drive,
    detaching cleanly disconnected and unmounted it inside the guest, and unsharing returned the
    drive to `Not shared` on Windows with its native `USBSTOR` / `disk` drivers intact.
  - Live headless boot verification on Windows (WHPX x86-64 `q35` VM, `--atb present`): both
    pinned PCI xHCI controllers enumerate cleanly at `0000:00:18.0` (Bus 1/2) and `0000:00:19.0`
    (Bus 3/4) with zero PCI collisions and zero kernel USB errors; the telematics box enumerates
    on Bus 1, device 2 (`cdc_ether` → `usb0`), the emulated USB4604 four-port hub
    (`0x0424:0x4604`) enumerates on Bus 3, device 2 (`/dev/bus/usb/003/002`), and its Hub Feature
    Controller (`0x0424:0x2530`) on Bus 3, device 3 (`/dev/bus/usb/003/003`); `/sys/class/net`
    contains only `lo` and `usb0`.
- **Open:** live testing with an iPhone (wired CarPlay USB role switch) and other USB device
  classes (e.g. Android Auto / MTP phones, HID input devices across unplug/replug), and Linux /
  macOS backends.
