#!/usr/bin/env python3
"""Save the emulated head unit's display as a PNG.

    screenshot.py --port <QMP port> <file.png>

Talks QMP to the QEMU started by `nac-boot` (on the QMP port it prints at the start) and asks it
for a `screendump`. QEMU writes the file itself, so the path is resolved on the machine QEMU runs
on.
"""
import argparse
import json
import os
import socket
import sys


class Qmp:
    def __init__(self, host: str, port: int):
        self.sock = socket.create_connection((host, port), timeout=30)
        self.reader = self.sock.makefile("r")
        self.receive()  # greeting
        self.execute("qmp_capabilities")

    def receive(self) -> dict:
        while True:
            message = json.loads(self.reader.readline())
            if "event" not in message:  # asynchronous events aren't answers
                return message

    def execute(self, command: str, **arguments) -> dict:
        request = {"execute": command, **({"arguments": arguments} if arguments else {})}
        self.sock.sendall(json.dumps(request).encode() + b"\n")
        reply = self.receive()
        if "error" in reply:
            raise RuntimeError(f"{command}: {reply['error'].get('desc', reply['error'])}")
        return reply.get("return", {})


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--host", default="127.0.0.1")
    parser.add_argument("--port", type=int, required=True, help="the QMP port nac-boot printed")
    parser.add_argument("file")
    args = parser.parse_args()
    try:
        Qmp(args.host, args.port).execute("screendump", filename=os.path.abspath(args.file), format="png")
    except (OSError, RuntimeError) as err:
        print(f"screenshot: {err}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
