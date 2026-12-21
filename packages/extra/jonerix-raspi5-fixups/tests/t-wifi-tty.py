#!/usr/bin/env python3
"""pi5-wifi-connect on a (pseudo) terminal: the passphrase is not echoed,
and the terminal gets its echo back, also after Ctrl-C at the prompt.
All external commands except stty are stubs; nothing real is configured."""
import os
import pty
import select
import shutil
import signal
import sys
import tempfile
import termios
import time
from pathlib import Path

PKG = Path(__file__).resolve().parent.parent
MKSH = os.environ.get("MKSH") or shutil.which("mksh") or "/bin/mksh"
failures = 0


def check(desc, cond):
    global failures
    if not cond:
        failures += 1
        print(f"FAIL: {desc}", file=sys.stderr)


def make_env(tmp: Path, stty_restore_fails=False) -> dict:
    stub = tmp / "stub"
    stub.mkdir()
    scripts = {
        "id": "echo 0",
        "wpa_supplicant": "exit 0", "rc-service": "exit 0", "dhcpcd": "exit 0",
        "ip": "exit 0", "sleep": "exit 0",
        "wpa_cli": 'case "$*" in *status) echo wpa_state=COMPLETED ;; esac',
        "wpa_passphrase": 'IFS= read -r p; printf "%s\\n" "$p" > "$GOT"; '
                          'printf "network={\\n\\tssid=\\"%s\\"\\n\\tpsk=00\\n}\\n" "$1"',
    }
    if stty_restore_fails:
        # Like toybox stty on a pseudo-terminal: a saved state (an argument
        # with ':') is applied, but the exit status is 1.
        real = shutil.which("stty")
        scripts["stty"] = (f'"{real}" "$@"; rc=$?\n'
                           'case "$1" in *:*) echo "stty: unable to perform all requested operations" >&2; exit 1 ;; esac\n'
                           'exit $rc')
    for name, body in scripts.items():
        f = stub / name
        f.write_text("#!/bin/sh\n" + body + "\n")
        f.chmod(0o755)
    root = tmp / "root"
    (root / "sys/class/net/wlan0").mkdir(parents=True)
    (root / "etc").mkdir()
    env = dict(os.environ)
    env.update(PATH=f"{stub}:{env['PATH']}", PI5_WIFI_ROOT=str(root), GOT=str(tmp / "got"))
    return env


def echo_on(fd) -> bool:
    return bool(termios.tcgetattr(fd)[3] & termios.ECHO)


def read_until(fd, needle: bytes, timeout=20.0) -> bytes:
    buf = b""
    end = time.time() + timeout
    while needle not in buf and time.time() < end:
        r, _, _ = select.select([fd], [], [], 0.2)
        if r:
            try:
                chunk = os.read(fd, 4096)
            except OSError:
                break
            if not chunk:
                break
            buf += chunk
    return buf


def drain(fd, pid, timeout=20.0):
    """Read until the child exits; returns (output, exit status)."""
    buf = b""
    end = time.time() + timeout
    status = None
    while time.time() < end:
        r, _, _ = select.select([fd], [], [], 0.2)
        if r:
            try:
                chunk = os.read(fd, 4096)
                buf += chunk
            except OSError:
                pass
        done, st = os.waitpid(pid, os.WNOHANG)
        if done:
            status = st
            break
    if status is None:
        os.kill(pid, signal.SIGKILL)
        _, status = os.waitpid(pid, 0)
    return buf, status


def run(case: str):
    with tempfile.TemporaryDirectory() as d:
        tmp = Path(d)
        env = make_env(tmp, stty_restore_fails=case.endswith("+stty-fails"))
        pid, fd = pty.fork()
        if pid == 0:
            os.execve(MKSH, [MKSH, str(PKG / "bin/pi5-wifi-connect"), "Test Net"], env)
        out = read_until(fd, b"will not echo")
        check(f"{case}: prompt shown", b"Passphrase for Test Net" in out)
        # wait for the script to switch echo off
        for _ in range(100):
            if not echo_on(fd):
                break
            time.sleep(0.05)
        check(f"{case}: echo is off while the passphrase is typed", not echo_on(fd))
        if case.startswith("typed"):
            os.write(fd, b"s3cret-passphrase\n")
            out2, status = drain(fd, pid)
            check(f"{case}: exit status 0", os.WIFEXITED(status) and os.WEXITSTATUS(status) == 0)
            check(f"{case}: passphrase not echoed", b"s3cret-passphrase" not in out + out2)
            got = (tmp / "got").read_text() if (tmp / "got").exists() else ""
            check(f"{case}: passphrase reached wpa_passphrase", got == "s3cret-passphrase\n")
            conf = tmp / "root/etc/wpa_supplicant/wpa_supplicant-wlan0.conf"
            check(f"{case}: network stored", conf.exists() and 'ssid="Test Net"' in conf.read_text())
        else:
            os.write(fd, b"half-typ")
            time.sleep(0.2)
            os.write(fd, b"\x03")           # Ctrl-C
            out2, status = drain(fd, pid)
            check(f"{case}: script stopped with a failure status",
                  (os.WIFEXITED(status) and os.WEXITSTATUS(status) != 0) or os.WIFSIGNALED(status))
            conf = tmp / "root/etc/wpa_supplicant/wpa_supplicant-wlan0.conf"
            check(f"{case}: no network stored",
                  not conf.exists() or "Test Net" not in conf.read_text())
        check(f"{case}: echo is back on afterwards", echo_on(fd))
        os.close(fd)


try:
    _m, _s = os.openpty()
    os.close(_m)
    os.close(_s)
except OSError as e:
    # a build container without /dev/pts: nothing to test against
    print(f"t-wifi-tty.py: skipped (no pseudo-terminal: {e})")
    sys.exit(0)
run("typed")
run("interrupt")
run("typed+stty-fails")
run("interrupt+stty-fails")
print(f"t-wifi-tty.py: {'ok' if not failures else str(failures) + ' failed'}")
sys.exit(1 if failures else 0)
