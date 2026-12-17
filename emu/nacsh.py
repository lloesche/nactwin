#!/usr/bin/env python3
"""Run a shell command on the emulated NAC.

    nacsh.py --port <shell port> [--timeout 60] -- <command...>
    echo '<command>' | nacsh.py --port <shell port>

`nac-boot` (crates/nac-emu) serves a root shell on the guest's virtio console (hvc0) on a
loopback port it prints at the start, a channel nothing else in the guest writes to. The command
runs between two unique markers; only its output is printed, and its exit status becomes this
script's exit status.
"""
import argparse
import re
import socket
import sys
import time
import uuid


class Shell:
    def __init__(self, host: str, port: int, timeout: float):
        self.sock = socket.create_connection((host, port), timeout=timeout)
        self.timeout = timeout

    def send(self, text: str) -> None:
        self.sock.sendall(text.encode())

    def read_for(self, seconds: float) -> bytes:
        data, stop = b"", time.monotonic() + seconds
        self.sock.settimeout(0.2)
        while time.monotonic() < stop:
            try:
                chunk = self.sock.recv(65536)
            except socket.timeout:
                continue
            if not chunk:
                break
            data += chunk
        return data

    def wait_until(self, pattern: re.Pattern[bytes], resend: str | None = None) -> re.Match[bytes]:
        """Read until `pattern` matches, re-sending `resend` while the guest isn't answering."""
        output, deadline = b"", time.monotonic() + self.timeout
        while time.monotonic() < deadline:
            if resend is not None:
                self.send(resend)
            output += self.read_for(1.0)
            if match := pattern.search(output):
                return match
        raise TimeoutError(f"no answer from the guest within {self.timeout:.0f}s")

    def prepare(self) -> None:
        """Take over the shell: interrupt anything a previous session left running, silence
        echo and prompts, and let the shell prove it's ready by printing a marker."""
        self.send("\x03\n")
        ready = marker("ready")
        self.wait_until(line(ready), resend=f"stty -echo; PS1=; PS2=; echo {ready}\n")

    def run(self, command: str) -> tuple[str, int]:
        begin, end = marker("begin"), marker("end")
        self.send(f"echo {begin}\n{command}\necho {end}$?\n")
        match = self.wait_until(re.compile(rf"^{begin}\r?\n(.*?)^{end}(\d+)".encode(), re.S | re.M))
        return match.group(1).decode(errors="replace").replace("\r\n", "\n"), int(match.group(2))


def marker(kind: str) -> str:
    return f"__{kind}_{uuid.uuid4().hex[:8]}__"


def line(text: str) -> re.Pattern[bytes]:
    return re.compile(rf"^{text}\r?$".encode(), re.M)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--host", default="127.0.0.1")
    parser.add_argument("--port", type=int, required=True, help="the shell port nac-boot printed")
    parser.add_argument("--timeout", type=float, default=60)
    parser.add_argument("command", nargs=argparse.REMAINDER)
    args = parser.parse_args()
    words = args.command[1:] if args.command[:1] == ["--"] else args.command
    command = " ".join(words) or sys.stdin.read()

    try:
        shell = Shell(args.host, args.port, args.timeout)
        shell.prepare()
        output, status = shell.run(command)
    except (OSError, TimeoutError) as err:
        print(f"nacsh: {err}", file=sys.stderr)
        return 124
    sys.stdout.write(output)
    return status


if __name__ == "__main__":
    sys.exit(main())
