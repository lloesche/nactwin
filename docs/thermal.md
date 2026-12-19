# SoC temperature

The head unit's i.MX6 measures its die temperature; Linux's i.MX thermal driver presents it as
thermal zone 0, type `imx_thermal_zone`, at `/sys/devices/virtual/thermal/thermal_zone0/temp`
(decimal millidegrees Celsius).

## Who reads it

Only the lifecycle manager (NodeStateManager, `libNodeStateMachine.so`), from firmware
21.08.90.52 (disassembly):

- Once a second it reads the zone's `temp`: it opens the file once, keeps it open and rereads it
  from the start. While the file can't be opened it tries again every second, logging
  `LC: Error Temp driver not opened` each time.
- It takes up to 7 characters as a decimal number of millidegrees and truncates to whole degrees;
  a negative value counts as 0 °C, 200 °C and above as a broken sensor (`Temp>200`, ignored).
- It passes the temperature to the vehicle controller over `/dev/vuc_sys` as `c1 0c <°C>`
  ([vuc.md](vuc.md)): every 30 s, every 5 s from 50 °C, every second from 70 °C. Any reaction to
  heat is the VUC's; the firmware itself does nothing else with it, apart from showing it in the
  engineering mode's system error memory ("Temperature value:045").

No other thermal file is read: not the zone's type, trip points or mode, nor other zones.

## In the emulator

QEMU's `q35` machine exposes no i.MX temperature sensor (and the x86-64 kernel configuration leaves
ACPI/package thermal drivers disabled). A small kernel driver,
[`emu/kernel/soc-thermal.patch`](../emu/kernel/soc-thermal.patch) (`CONFIG_NAC_SOC_THERMAL`),
registers a thermal zone of the unit's type, with the unit's trip points (passive at 85 °C,
critical at 125 °C, an automotive-grade part's), that reports a steady temperature: 45 °C by
default, a healthy unit's, below the 50 °C from which the firmware reports more often. It is the
board's only zone, so it is zone 0, under the unit's path.

The temperature is a parameter of the driver, in millidegrees: on the kernel command line
`nac_soc_thermal.temperature=60000`, at run time
`echo 60000 > /sys/module/nac_soc_thermal/parameters/temperature`.
