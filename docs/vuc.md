# Vehicle controller (VUC)

The VUC is a microcontroller on the head unit's main board, between the car's CAN bus and Linux
(see [hardware.md](hardware.md)). It tells the firmware what the vehicle does — ignition, keys,
signals — and switches the unit's power. The firmware reaches it over SPI through Continental's
`ntw.ko`, which presents one character device per channel, `/dev/vuc_<channel>`.

## The firmware's channels

From the root filesystem of firmware 21.08.90.52 (strings and disassembly of the users):

| Device | Used by | What is known |
|---|---|---|
| `vuc_sys` | `libNodeStateMachine.so` in NodeStateManager (`node-state-manager.service`) | the lifecycle channel, see below |
| `vuc_key` | `libHMIMasterLib` (the HMI master process's `CommandReader`) | panel and steering-wheel keys |
| `vuc_key2`, `vuc_aud` | `AudioSystemAdapter` | audio keys and rotary events, audio control; polled (`poll`) |
| `vuc_can` | `libCanPlugIn.so` (sensor framework) | vehicle signals; reads up to 255 bytes, writes 6-byte requests |
| `vuc_dia` | `diagMgrProcess` | diagnosis |
| `vuc_rad` | `RadioApp` | tuner |
| `vuc_engsnd` | `SoundGenerator` | engine sound |
| `vuc_canspy`, `vuc_tra` | `sem_dm_server` | error memory: CAN trace and transport |
| `vuc_spy` | `rtp_tracer` | trace |
| `vuc_swl` | `MotherboardLoader` | software loading of the VUC |
| `vuc_dab` | the DAB stack (`rtprouter.cfg`) | DAB module |
| `vuc_lvds` | `lvds_ts.ko` | the displays' back-channel |

`ntw.ko` registers further channels nothing in the root filesystem opens by name (`vuc_test`,
`vuc_pers`, `vuc_blu`, `vuc_err`, `vuc_sel`, `vuc_pro`, `vuc_dabserv`, `vuc_ecnr`, `vuc_key3`,
`vuc_usbvbus`, `vuc_amp`, `vuc_lcevent`) and a `vuc_sim` device.

### `vuc_sys`: the lifecycle

NodeStateManager opens `/dev/vuc_sys` read-write once, at its start, and never again. A thread
reads it in a loop, one frame per `read` of up to 251 bytes; it ignores frames shorter than three
bytes. Byte 0 names the channel (`byte & 0x3f` is 1), byte 1 is the type, byte 2 on the
parameters. The frames are listed in [`nac-vuc`'s `sys` module](../crates/nac-vuc/src/sys.rs);
the one that matters is the **application mode** (type 2) the VUC asks for:

| Mode | Code | The firmware |
|---|---|---|
| shutdown | 1 | stops its applications, runs its shutdown scripts (unmounting the writable filesystems), acknowledges with `c1 03 01` and waits for the power to go |
| user-on | 2 | runs fully: the session `ProductLcSession` becomes 32 (user on), the application framework starts the HMI applications (`APS_START`), the backlight goes on |
| visual-off | 3 | switches screens and sound off, applications keep running |
| software loading | `0x30` | update mode |

It acknowledges every mode it reaches with `c1 03 <mode>`. Without a mode the lifecycle stays at
its start (`ProductLcSession` 1), and the application framework tells every HMI application to
stop.

A unit asked to shut down before it is *fully operational* waits up to 70 s for that first.

## In the emulator

The emulated VUC has three parts, each replaceable on its own:

| Part | Where | What |
|---|---|---|
| devices | `nac-vucd`, a guest daemon ([`guest/crates/nac-vucd`](../guest/crates/nac-vucd)) | serves `/dev/vuc_sys` with CUSE: a real character device, one frame per read and per write, blocking reads, `poll`; started by `nac-emu-vuc.service` before NodeStateManager, which it reports ready to once the device exists ([`nac-image::emulation`](../crates/nac-image/src/emulation/lifecycle.rs)) |
| behaviour | [`nac_vuc::controller`](../crates/nac-vuc/src/controller.rs) | turns the vehicle's state into the application mode and follows the unit through its shutdown |
| the vehicle | the host, over the **VUC link** | a virtio serial port (`nac-vuc`) served by QEMU on a loopback TCP port, carrying a line protocol ([`nac_vuc::protocol`](../crates/nac-vuc/src/protocol.rs)) |

The daemon is a static Rust binary (musl), like `nac-init`: it shares nothing with the firmware's
processes. It logs every frame and message (`journalctl -u nac-emu-vuc`).

### The VUC link

Text lines, one message each; both sides start with `hello 1` and ignore what they don't know.
The host sends `ignition on` and `ignition off`, and the supply voltage, `supply low` and
`supply normal`, which goes to the board's [low-voltage detector](vlow.md) rather than the VUC;
the VUC reports the mode it asks for
(`mode user-on`), the modes the firmware reaches (`reached visual-off`), other frames the firmware
wrote (`wrote sys c10f01`) and, at the end of a shutdown, `power off`. Any raw TCP client can
drive it (`nac-boot` prints the port):

```text
$ ncat 127.0.0.1 <VUC port>
hello 1
hello 1
mode user-on
ignition off
mode visual-off
reached visual-off
mode shutdown
power off
```

The dashboard app is one such host; a bridge to a real car's CAN bus could be another. Keys and
vehicle signals will be further messages (`key …`, `signal …`) for the devices that carry them.

### Ignition

- **Boot:** the ignition is on — it is what powers the unit — so the VUC asks for user-on from the
  start, with or without a host.
- **Off:** visual-off; once the firmware has reached it (at once), shutdown; once the firmware
  acknowledges the shutdown, `power off`, and the host cuts the power (it syncs the guest's
  filesystems and stops QEMU). Each step has a time limit (10 s, 20 s): today's emulated unit
  never becomes fully operational, so its shutdown would take two minutes and more, and its
  unmount script overruns its time, after which it doesn't acknowledge.
- **On again** before the power is cut: user-on.

The dashboard's START/STOP is the ignition: STOP switches it off over the link and waits for the
`power off` (at most 35 s) before it stops the machine; a machine without a running VUC is
stopped at once. Without that shutdown the power just goes; the undervoltage a car's failing
supply would report first is to come ([vlow.md](vlow.md#when-the-power-goes)).

The firmware's node health monitor would restart the whole unit when a service fails for good,
which happens in the emulator for every piece of missing hardware (Bluetooth, Wi-Fi, …): the
emulation overlay rejects node restarts requested by the recovery handler
(`no_restart_apps = recovery.exe`).
