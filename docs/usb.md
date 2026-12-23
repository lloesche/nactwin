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
`UsbBackend` and `AttachedEndpoint` — for listing host USB devices and what can be done with each
(attaching, sharing, a setup), sharing or unsharing a device, running optional setup or firewall
actions, and opening an attached device as a loopback `usb-redir` TCP endpoint for QEMU. The `usb-redir` wire codec in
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
  backend, so the app the user works with has no administrator rights. An iPhone's setup and its
  undoing are `nactwin` itself, started once more as administrator for that step alone
  ([what that means](#the-elevated-part)).
- **iPhones that are set up for CarPlay** don't go through `usbipd-win` but through Windows' own
  WinUSB driver ([below](#an-iphone-on-windows)). They can be used without it being installed.
- **Attach check:** before every attach through `usbipd-win`, the backend asks the hub the device is
  on for its device descriptor, which claims nothing and needs no administrator privileges, and
  refuses a device with more than four configurations, or one whose number of configurations can't
  be found out. The driver `usbipd-win` puts on an attached device, `VBoxUSB`, copies all of them
  into a table of four in kernel memory without checking their number. An iPhone has four; in its
  CarPlay mode it has six until it is unplugged.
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
commands are required, and the app itself runs without administrator rights. Only the single
privileged step displays a Windows UAC prompt.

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
   An attached device that is unplugged stays in the list and goes back to the head unit by itself
   when it is plugged in again, at the same port or another, until you click **Detach** or the head
   unit is switched off. The same brings back a device that leaves the bus on its own, as a phone
   does to change its configurations. The device is known by its serial number; one without comes
   back at the same port only. One that leaves again and again, never staying for ten seconds, is
   given up after five attempts; the time an iPhone and the unit take to be connected for CarPlay
   doesn't count as staying. A failure of the connection to `usbipd-win` is no unplugging: the
   device is detached. Nothing of this is saved: the app forgets it when it closes.
5. **Set an iPhone up for CarPlay (one-time per iPhone):** the row of an iPhone says what the setup
   changes and has **Set up for CarPlay**, and once that is done, **Undo CarPlay setup**
   ([below](#an-iphone-on-windows)). Each prompts once for UAC. Both are there without
   `usbipd-win`, and when it fails. An iPhone that is set up can be attached without being shared;
   one that isn't can be shared and attached like any other device, without CarPlay.
6. **Stop sharing:** click **Stop sharing** next to any shared device to unbind it via elevated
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

## Wired CarPlay: the USB role switch

For wired CarPlay the unit gives up being the USB host. `ipod-player` asks the iPhone whether it can
do CarPlay (vendor request `0x53`), opens its gadget (FunctionFS at `/dev/ffs-conti`), asks the
iPhone to become the host (`0x51`), waits up to two seconds for it to leave the bus, writes `1` to
`/sys/bus/platform/devices/ci_hdrc.0/inputs/usbmode`, and gives its new host four seconds to
configure the gadget: iAP2 on two bulk endpoints of a vendor interface (class `ff/f0`), and an NCM
network function. None of the firmware's programs makes the unit a host again, so the controller has
to do that when the cable is pulled.

**It is on when an iPhone is set up for it** (see [below](#an-iphone-on-windows)). The backend says
so (`UsbBackend::keeps_carplay_mode`) whenever a machine starts, and only then the machine gets an
OTG port (`/dev/usbotg1`). Without the port, the firmware never asks an iPhone to switch roles: an
iPhone is a USB device like any other. In a machine that has the port, an iPhone that isn't set up is
still attached through `usbipd-win`, which can't take it over in its CarPlay mode; `nac-usb` refuses
the request `0x53` then, as an iPhone without CarPlay does. The request `0x52`, which brings that
mode about, `nac-usb` refuses for every iPhone `usbipd-win` has, with or without the port: the
iPhone would come back with more configurations than `usbipd-win`'s driver can take.

A PC's USB port is always the host, so an iPhone on it can't become one.
[`nac-iphone`](../crates/nac-iphone) stands between the two. It leaves the iPhone a device, as other
CarPlay receivers do, and is the host of both:

```text
unit's gadget ── usbip-vudc ── nac-usbd ── gadget link ── nac-iphone ── USB/IP server ── iPhone
  iAP2 (FunctionFS)                                       iAP2 bytes      usbmux → lockdown → carkit
  network (NCM)                                           Ethernet        two networks (NCM)
```

The USB/IP server is the backend's own on Windows; it hands over one iPhone and never touches its
port. Any program on the PC can connect to its loopback port, so it gives the iPhone only to a client
that names a random token in place of the bus id. A client that stops reading is given up after two
seconds.

- **In the guest.** The kernel's `usbip-vudc` is the device controller the emulated board lacks.
  `nac-usb-device.patch` adds the role input `ci_hdrc.0` and gives `g_ffs` the unit's
  configuration, FunctionFS with NCM. While the role is "device" and a host is on the link,
  [`nac-usbd`](../guest/crates/nac-usbd) connects the controller to the virtio serial port
  `nac-usb-gadget` (`nac_link::gadget_link`), and it takes the role back when the cable is
  pulled, or when no host has come within ten seconds. `mms-device-monitor` lets an iPhone switch
  roles only on the unit's OTG port, which it knows by the link `/dev/usbotg1`: in a machine with
  an OTG port (`MachineConfig::usb_otg`, `nac-boot --usb-otg present`), a udev rule gives it to the
  devices on the primary USB controller other than hubs and the telematics box.
- **The gadget's network.** The firmware's udev rule for the OTG port brings the NCM interface up
  (`usb1` beside the telematics box's `usb0`) when it appears below a device named `gadget`, the
  gadget's name in the unit's kernel. Later kernels number gadgets, so `nac-usb-device.patch` gives
  the first one the old name. `ipod-player` runs `carplay_ncm.sh` only to take the interface down
  and up again around a suspend, on `SIGHUP` and `SIGUSR2`. Once the interface has its link-local
  IPv6 address, the CarPlay library (`libNmeCarPlay.so`) announces `_airplay._tcp`, port 5000, on it
  by mDNS; it needs two calls QEMU didn't know ([usermode.md](usermode.md#status)). IPv6 is closed
  by the firewall until the CarPlay service opens it for `usb+` (`Dipo.rules`).
- **Before the switch** the unit sees the iPhone as a USB device with the descriptors its hub has
  and the answers it gives itself, such as that to `0x53`; its functions stay Windows'. `nac-usb`
  answers the request `0x51` itself, takes the iPhone off the unit's bus and hands over to
  `nac-iphone`. No other device is treated differently.
- **The iPhone's side.** The vendor request `0x52` (value 0, index 4) makes it leave the bus and
  come back with two more configurations, 5 and 6, which have NCM functions besides the
  multiplexor. iAP2 with a car is the service `com.apple.carkit.service`, which lockdown starts for
  a paired host over TLS. The first time, the iPhone asks its user to trust the computer; it does
  so again only if it has forgotten the pairing (`InvalidHostID`). While it is locked, the bridge
  waits for up to two minutes. The pairing's keys are made at random for each iPhone and kept in the
  app's data folder (`pairings/`), readable by their owner only where the platform has such
  permissions. In TLS, the iPhone has to show the certificate the pairing made for it
  (`DeviceCertificate`). That it does is untested on a real iPhone.
- **The iPhone's two networks.** Each of the configurations 5 and 6 has two NCM functions, and which
  of them CarPlay uses isn't known. The bridge starts both and passes on what comes from either. It
  remembers on which one a sender's Ethernet address was last seen and sends the unit's frames for
  that address there; frames for a group or an unknown address go to both. The log names the
  interfaces of a network when it first carries data (`the iPhone's network 5/6 carries data`).
- **What the bridge doesn't do.** It carries iAP2 and Ethernet frames without looking into them, but for
  the frames' addresses. The CarPlay authentication is between the unit's software and the iPhone.

### An iPhone on Windows

**`usbipd-win` ends the iPhone's CarPlay mode.** It cycles the hub's port whenever it attaches or
detaches a device, which is an unplugging to the device, and an iPhone then forgets the
configurations `0x52` gave it. Measured with an iPhone and `usbipd-win` 5.3.0: after `0x52` it is
back after about 1.5 s with six configurations, and the next attach finds it with four. If it kept
all six, `VBoxUSB` would write beyond its table of four, and it can't select configuration 5 or 6
anyway. An iPhone in its CarPlay mode is therefore never taken by it.

Instead, Windows' own drivers keep the iPhone, and `nac-usb` uses the interfaces CarPlay needs
through WinUSB, the driver Windows has for programs that speak to a USB device themselves
([`windows/iphone`](../crates/nac-usb/src/windows/iphone)). No driver is added to Windows.

What Windows has to be told for that is the **setup**, once for each iPhone, with administrator
rights ([the elevated part](#the-elevated-part)).

| Setting | Before (with Apple's driver package) | Set up |
|---|---|---|
| Lower filter of the iPhone's device | `AppleLowerFilter`, which selects configurations itself | taken off; others stay |
| `OriginalConfigurationValue` in its `Device Parameters`: the index (from 0) of the configuration `usbccgp`, Windows' driver for devices with several functions, selects | 0: photos only | 2: the first with the multiplexor |
| `AltConfigurationValue`: the index if that fails | none | 0 |
| Access to that key | users read | whoever is logged on may set its values, not those of the keys below it |
| Driver of the interfaces 1 (multiplexor) and 3 to 6 (the control and data interfaces of two networks) | Apple's, Windows' `UsbNcm` or none | WinUSB (`winusb.inf`), with an interface class of nactwin's own in `DeviceInterfaceGUIDs` |

The interfaces 3 to 6 exist only in configuration 6, so the setup puts the iPhone into its CarPlay
mode once; it disconnects a few times meanwhile. What was there before is saved below the iPhone's
`Device Parameters`, in the key `nactwin`, before anything changes. A setup that fails is undone at
once. **Undo CarPlay setup** puts back those settings that differ from the saved ones, checks them by
reading them again, has Windows forget the choice of the five drivers so that it chooses by itself
again, deletes the key and restarts the iPhone's port. If a part of that fails, the others are done
all the same, the port is restarted too, and the key stays: unplug the iPhone, plug it in again and
press **Undo CarPlay setup** again. Of the access list, only the setup's own entry has to be gone,
as Windows doesn't always give a list back the way it was written.

While an iPhone is set up, Apple's own apps on the PC will probably not find it: they look for the
multiplexor under Apple's own interface class. Photos can still be copied in Explorer.

**The switch.** `usbccgp` reads the index when the iPhone comes to the bus. The app sets it to 5
(configuration 6) right before it sends `0x52`, and back to 2 as soon as the iPhone is back and has
its configuration, before anything else is done with it; also if the iPhone doesn't come back within
15 seconds, or the app stops or detaches it. The switch has worked once Windows has selected
configuration 6: having six configurations isn't enough, as an iPhone keeps them when Windows takes
it back and selects the first. An error of the hub says neither that the iPhone has left nor that the switch has failed; the
app asks again. The index must not stay at 5: Windows can't start an iPhone that has only four
configurations then, and reports problem 10 until the index is changed and the iPhone plugged in
again. After a crash in these seconds the app puts it back at its next start.

`0x52` goes through WinUSB on the multiplexor's interface, as a request to the device; Windows passes
such requests on from any of a device's interfaces. The iPhone stays in its CarPlay mode until it is
unplugged, and is taken up as it is when it is attached again.

#### The elevated part

After the UAC prompt, `nactwin` runs a second time, as administrator, for the setup or its undoing
alone, and ends with it. It reports to the app over a loopback connection, and the app's log has what
it did.

- **Which iPhone:** it gets the port and a digest of the iPhone's instance id, and leaves an iPhone
  alone that doesn't match both. The id itself, which contains the serial number, isn't on its
  command line.
- **One at a time:** while it runs, no other one starts, in any user's session, and no app attaches
  an iPhone or puts Windows' choice of its configuration back.
- **Its end:** the app waits for about as long as all its steps may take together, a quarter of an
  hour at most. Closing the app doesn't wait for it, and doesn't end it. If it ends without saying
  how, or is still running, the app says so and reads the iPhone's settings again. An installation
  of a driver that hangs can't be interrupted; restarting the PC ends it, and what was saved is
  still there.
- **DLLs** it loads by name while it runs come from Windows' `System32` folder only.

**A risk remains.** `nactwin.exe` is a single file without an installer, usually in a folder its user
can write to. Any program that runs as that user can replace it, or put a DLL beside it that Windows
loads at its start, before the program can say anything about that; approving the prompt then gives
that program administrator rights. The prompt gives no sign of it, as `nactwin.exe` has no signature
that would be missing then. To rule it out, keep `nactwin.exe` in a folder only administrators can
write to, such as one below `C:\Program Files`, while you set an iPhone up or undo it.

#### Undoing the setup without the app

**Untested:** the steps follow from what the setup changes, and nobody has undone one this way yet.
Everything it changes belongs to Windows' entries for the iPhone and its interfaces. Without them,
Windows should treat the iPhone as one it has never seen, and find its drivers by itself. In an
elevated PowerShell, with the iPhone unplugged:

```powershell
# What Windows knows of iPhones: each iPhone and its interfaces (this only lists them)
Get-PnpDevice -InstanceId 'USB\VID_05AC&PID_12A8*'

# Has Windows forget them all, also those of other iPhones; no driver is uninstalled
Get-PnpDevice -InstanceId 'USB\VID_05AC&PID_12A8*' |
  ForEach-Object { pnputil /remove-device $_.InstanceId }
```

Then restart the PC and plug the iPhone in. The same can be done in Device Manager (**View** → **Show
hidden devices**, then **Uninstall device** for each, without removing the driver).

If Windows only reports problem 10 for the iPhone, one value should be enough: in Registry Editor, as
administrator, open the key `Device Parameters` below the one with the iPhone's serial number in
`HKEY_LOCAL_MACHINE\SYSTEM\CurrentControlSet\Enum\USB\VID_05AC&PID_12A8`, set
`OriginalConfigurationValue` to `0`, and plug the iPhone in again. The key `nactwin` in there has
what was saved before the setup; leave it, so that the app can still undo the rest.

To run the firmware's own role switch with a simulated iPhone, start a machine with
`nac-boot --usb-otg present --qmp-port <a> --usb-gadget-port <b>` and, once the unit is up:

```sh
NAC_QMP_PORT=<a> NAC_GADGET_PORT=<b> cargo test --release -p nac-usb booted_unit -- --ignored
```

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
  - Wired CarPlay's USB side with a simulated iPhone: loopback tests of the whole bridge (role
    switch, re-enumeration, usbmux, pairing, TLS, iAP2 bytes and Ethernet both ways, both ends'
    leaving), and the same against the firmware on a booted unit: `ipod-player` asks for the role
    switch, its gadget is configured by the bridge, its first iAP2 bytes reach the simulated
    iPhone's carkit service, and pings pass over its NCM interface.
  - The gadget's network on the same unit: the firmware brings `usb1` up by itself and its CarPlay
    library claims its host name there. With the rules of `Dipo.rules` entered by hand, a neighbour
    on the simulated iPhone's network finds `_airplay._tcp` by mDNS, connects to port 5000 over
    IPv6 and gets an answer to `GET /info`; `/auth-setup` waits for the iAP2 authentication, which
    the simulated iPhone doesn't have.
  - With a real, locked iPhone through `usbipd-win`: the answer to `0x53` (CarPlay), the
    configurations `0x52` brings, their loss at the next attach, and the opening of usbmux and of a
    connection to lockdown. On a booted unit, the firmware asks it for the role switch and becomes a
    USB device; the bridge then ends as described above.
  - The path through WinUSB, except WinUSB itself, with the simulated iPhone on a pretended PC whose
    settings are in a scratch registry key: the setup and its undoing, a failure and a panic at each
    step of the setup, an access list that can't be written or comes back in another form, an undoing
    that fails and is repeated, the recovery after a crash, the switch, an iPhone that doesn't
    switch, that is unplugged or detached on its way; and the same iPhone with the firmware on a
    booted unit (role switch, iAP2, pings). With a real iPhone, read only: its place,
    configurations and interfaces as the setup needs them.
  - By trial on a real iPhone, with programs of their own: `usbccgp` selects configuration 6 by the
    index; WinUSB starts on the interfaces 3 to 6; a user without administrator rights opens them,
    reads the NCM parameters and receives Ethernet frames, in 12 seconds from the second network
    (interfaces 5 and 6) only.
  - An unplugged device's return to the unit at another port, but not its twin's; Detach reaching it
    there or ending the wait for it; giving up on a device that leaves after each attach; and the
    refusal of a device with more than four configurations: unit tests with a simulated host.
  - Without administrator rights: one elevated part at a time, and the end of the app's wait for one
    that hangs, says nothing or is still running, with stand-ins for its process.
- **Open:** with a real iPhone, the setup as a whole, its undoing (by the app and by hand), the
  elevated part as an administrator's process, WinUSB on the multiplexor and `0x52` through it,
  pairing, `com.apple.carkit.service` and everything after it; which of the two networks CarPlay
  uses, and the bridge's use of both at once; other USB device classes (e.g. Android Auto / MTP
  phones, HID input devices across unplug/replug); and Linux / macOS backends.
