"""Cross-check the subset of driver commands forwarded by qemu-arm."""

from pathlib import Path
import re
import sys


# Only forward the commands observed in the firmware. Every new driver
# command needs a deliberate decision here or a row in the interpreter.
REFUSED = {
    "SetSupply",
    "SetDisplayPower",
    "SetEmiCalibration",
    "PrbsTest",
    "GetInfoTactileState",
    "SetMessageSupervision",
    "StopMessageSupervision",
    "StopLineFaultCheck",
    "SetLineFaults2",
    "GetAbsentCount",
    "WaitMissingSlave",
    "SetDriverAlive",
    "GetGatewayState",
    "AddTraceFilter",
    "RemoveTraceFilter",
    "GetTraceFilters",
}


def check_lvds(rows):
    source = (Path(__file__).resolve().parents[3] / "crates/nac-lvds/src/device/command.rs")
    text = source.read_text(encoding="utf-8")
    constants = dict(re.findall(r"const (\w+): usize = (\d+);", text))
    commands = {
        name: (int(number, 16), argument)
        for name, number, argument in re.findall(r"(\w+) = (0x[\da-f_]+), ([^;]+);", text)
    }
    obsolete = REFUSED - commands.keys()
    if obsolete:
        sys.exit(f"LVDS unknown refusals: {sorted(obsolete)}")
    forwarded = {number for name, (number, _) in commands.items() if name not in REFUSED}
    if forwarded != rows.keys():
        changed = sorted(hex(n) for n in forwarded ^ rows.keys())
        sys.exit(f"LVDS command coverage changed: {changed}")
    for name, (number, argument) in commands.items():
        if name in REFUSED:
            continue
        actual = rows[number]
        if argument == "Argument::Value":
            expected = ("value", 0)
        else:
            match = re.fullmatch(r"(reads|writes)\((\w+)\)", argument)
            if not match:
                sys.exit(f"LVDS {number:#x}: unexpected argument {argument}")
            direction, size = match.groups()
            expected = (direction, int(constants.get(size, size)))
        if expected != actual:
            sys.exit(f"LVDS {number:#x}: driver {expected}, interpreter {actual}")


check_lvds({
    int(number, 16): (direction, int(size))
    for number, direction, size in (line.split() for line in sys.stdin)
})
