#!/usr/bin/env python3
"""Static checks of the install hooks in recipe.toml.

The hooks run as root with absolute paths, so they are not executed
here. What is checked: they parse; each one first leaves when it runs on the
installing host for another root (JPKG_ROOT names a directory that
exists here), and goes on in a chroot and on the live system; every command that acts
on the running machine sits behind the `_live` test, which is false in
a chroot. (Installing into a throwaway root exercises them for real.)"""
import re
import shutil
import subprocess
import sys
from pathlib import Path

RECIPE = Path(__file__).resolve().parent.parent / "recipe.toml"
text = RECIPE.read_text()
failures = 0


def check(desc, cond):
    global failures
    if not cond:
        failures += 1
        print(f"FAIL: {desc}", file=sys.stderr)


def hook(name):
    m = re.search(r'^%s = """(.*?)"""$' % name, text, re.S | re.M)
    check(f"{name} found", m is not None)
    return m.group(1) if m else ""


GUARD = 'if [ "${JPKG_ROOT:-/}" != / ] && [ -d "$JPKG_ROOT" ]; then exit 0; fi'
# Commands that change the running machine rather than files in the root.
LIVE_CMDS = {"rc-service", "insmod", "modprobe", "modprobe-shim", "sysctl", "mount",
             "umount", "kill", "disable-eee", "apply-pi5-boot-settings",
             "pi5-wake-on-power", "pi5-rtc-battery-check", "$MP", '"$MP"'}
LIVE_WRITE = re.compile(r">\s*(/proc/sys/|/sys/)")


def acts_live(line):
    """True when a simple command of the line is one of LIVE_CMDS (by its
    first word) or redirects into /proc/sys or /sys."""
    if LIVE_WRITE.search(line):
        return True
    for part in re.split(r"&&|\|\||;|\||\bthen\b|\bdo\b|\{|\(", line):
        words = part.split()
        while words and re.match(r"[A-Za-z_]+=", words[0]):
            words = words[1:]
        if words and (words[0].rsplit("/", 1)[-1] in LIVE_CMDS or words[0] in LIVE_CMDS):
            return True
    return False


mksh = shutil.which("mksh") or shutil.which("sh")

for name in ("pre_install", "post_install", "post_remove"):
    body = hook(name)
    r = subprocess.run([mksh, "-n"], input=body, text=True, capture_output=True)
    check(f"{name} parses: {r.stderr.strip()}", r.returncode == 0)
    code = [l for l in body.splitlines() if l.strip() and not l.lstrip().startswith("#")]
    check(f"{name} leaves first when JPKG_ROOT names another root", code and code[0] == GUARD)
    if code:
        # The guard in the three situations jpkg runs a hook in.
        for desc, env_root, goes_on in (
                ("live system, JPKG_ROOT unset", None, True),
                ("live system, JPKG_ROOT=/", "/", True),
                ("chroot for --root X (X is a host path, absent inside)",
                 "/nonexistent/jpkg-root-" + name, True),
                ("on the host for another root (JPKG_HOST_HOOKS=1)",
                 str(RECIPE.parent), False)):
            env = {"PATH": "/usr/bin:/bin"}
            if env_root is not None:
                env["JPKG_ROOT"] = env_root
            r = subprocess.run([mksh, "-c", code[0] + "\necho went-on"], env=env,
                               text=True, capture_output=True)
            check(f"{name} guard, {desc}: {'goes on' if goes_on else 'stops'}",
                  ("went-on" in r.stdout) == goes_on and r.returncode == 0)
    check(f"{name} has no fixed /tmp path", not any("/tmp/" in l for l in code))
    check(f"{name} has no awk, xzcat or sed -i on new lines", not any(
        re.search(r"\bawk\b|\bxzcat\b", l) for l in code))

    stack = []          # conditions of the enclosing if-blocks
    for n, line in enumerate(body.splitlines(), 1):
        s = line.strip()
        if not s or s.startswith("#"):
            continue
        m = re.match(r"(if|elif) (.*); then$", s)
        if m and m.group(1) == "if":
            stack.append(m.group(2))
            continue
        if m:
            # an elif inherits the gate when the branch before it took the
            # not-live case
            prev = stack.pop()
            gate = ' _live ' if re.search(r'-z "\$_live"', prev) else ''
            stack.append(m.group(2) + gate)
            continue
        if s == "else":
            continue
        if s == "fi":
            check(f"{name}:{n} unbalanced fi", bool(stack))
            if stack:
                stack.pop()
            continue
        if acts_live(s):
            gated = "_live" in s or any("_live" in c for c in stack)
            check(f"{name}:{n} acts on the running system outside the _live test: {s[:70]}", gated)
    check(f"{name} if/fi balanced", not stack)

post = hook("post_install")
check("_live needs OpenRC running", "[ -e /run/openrc/softlevel ]" in post)
check("_live needs / to be init's root", "stat -L -c %d:%i /proc/1/root" in post)
check("_live is empty by default", "\n_live=\n" in post)


# --- Run two file-editing parts of post_install on copies -------------
# The text is what jpkg hands to the shell: the bytes between the quotes,
# backslashes included as written. Absolute paths are moved into a
# temporary directory; _live stays empty, so nothing is mounted.
import tempfile


def block(body, start, end_marker):
    lines = body.splitlines()
    i = next((n for n, l in enumerate(lines) if l.startswith(start)), None)
    check(f"block {start!r} found", i is not None)
    if i is None:
        return ""
    j = next((n for n in range(i + 1, len(lines)) if lines[n].startswith(end_marker)), None)
    check(f"block {start!r} ends", j is not None)
    return "\n".join(lines[i:j]) + "\n"


def run_block(code, root, **subst):
    for old, new in subst.items():
        code = code.replace(old, new)
    return subprocess.run([mksh, "-c", "_live=\n" + code], text=True, capture_output=True,
                          env={"PATH": "/usr/bin:/bin"}, cwd=root)


fstab_code = block(post, "if [ -f /etc/fstab ]; then", "# --- pi5-cold-shutdown cleanup")
with tempfile.TemporaryDirectory() as tmp:
    fstab = Path(tmp) / "fstab"
    base = ("/dev/mmcblk0p2  /      ext4  defaults,noatime  0 1\n"
            "\\n# --- a header line broken by 1.4.0 ---\n"
            "/dev/mmcblk0p1  /boot  vfat  defaults          0 2\n")
    fstab.write_text(base)
    r = run_block(fstab_code, tmp, **{"/etc/fstab": str(fstab)})
    out = fstab.read_text()
    check(f"fstab block runs: {r.stderr.strip()}", r.returncode == 0 and r.stderr == "")
    check("fstab: line starting with a backslash removed", "\\n#" not in out)
    check("fstab: root entry gets errors=remount-ro",
          "/dev/mmcblk0p2  /      ext4  defaults,noatime,errors=remount-ro  0 1\n" in out)
    check("fstab: /boot entry untouched", "/dev/mmcblk0p1  /boot  vfat  defaults          0 2\n" in out)
    for kind in ("devpts   /dev/pts", "sysfs    /sys", "tmpfs    /run", "tmpfs    /tmp"):
        check(f"fstab: {kind.split()[1]} added once", out.count(kind) == 1)
    check("fstab: says what it did", "added errors=remount-ro" in r.stdout)
    check("fstab: backup of the original", (Path(str(fstab) + ".pre-raspi5-fixups")).read_text() == base)
    r = run_block(fstab_code, tmp, **{"/etc/fstab": str(fstab)})
    check("fstab: second run changes nothing", fstab.read_text() == out and r.returncode == 0)
    check("fstab: no temporary file left", not Path(str(fstab) + ".raspi5-fixups.new").exists())
    # a root entry that already has errors= is left as it is
    fstab.write_text("/dev/sda2 / ext4 rw,errors=panic 0 1\n")
    run_block(fstab_code, tmp, **{"/etc/fstab": str(fstab)})
    check("fstab: existing errors= kept", "/dev/sda2 / ext4 rw,errors=panic 0 1\n" in fstab.read_text()
          and "remount-ro" not in fstab.read_text().split("\n")[0])

net_code = block(post, "if [ -e /etc/init.d/networking ]", "# --- reboot command")
for owned in (True, False):
    with tempfile.TemporaryDirectory() as tmp:
        t = Path(tmp)
        (t / "etc/init.d").mkdir(parents=True)
        (t / "etc/runlevels/default").mkdir(parents=True)
        (t / "etc/init.d/networking").write_text("#!/bin/sh\n")
        (t / "etc/runlevels/default/networking").symlink_to("/etc/init.d/networking")
        db = t / "var/db/jpkg/installed/somepkg"
        db.mkdir(parents=True)
        lines = "0" * 64 + " 000755 etc/init.d/networking-extra\n"
        if owned:
            lines += "a" * 64 + " 000755 etc/init.d/networking\n"
        (db / "files").write_text(lines)
        r = run_block(net_code, tmp, **{"/etc/": f"{tmp}/etc/", "/var/db/": f"{tmp}/var/db/"})
        there = (t / "etc/init.d/networking").exists()
        check(f"networking script {'owned by a package: kept' if owned else 'orphan: removed'}"
              f" {r.stderr.strip()}", there == owned and r.returncode == 0)


# --- post_remove on a copy: the links this package took over ----------
# Absolute paths of the hook are moved into a temporary root (relative
# link targets such as ../bin/toybox stay as they are). /run/openrc is
# absent there, so _live stays empty. jpkg runs post_remove after it has
# removed the package's files, so /bin/adduser, /bin/addgroup,
# /bin/reboot and /bin/poweroff are gone when it starts.
ABS = re.compile(r"(?<![\w.~/-])/(etc|bin|sbin|usr/sbin|run|proc|var)(?=/)")
LINKS = ("adduser", "addgroup", "reboot", "poweroff")
OWN = {"adduser": "adduser-safe", "addgroup": "addgroup-safe",
       "reboot": "reboot-openrc", "poweroff": "poweroff-openrc"}


def remove_root(tmp, prev):
    """A root as jpkg leaves it before post_remove: toybox (which still
    has every applet), shadow's useradd, the /sbin aliases post_install
    made, and the .prev records given."""
    t = Path(tmp)
    for d in ("bin", "sbin", "usr/sbin", "etc/jpkg/raspi5-fixups", "etc/runlevels/boot"):
        (t / d).mkdir(parents=True, exist_ok=True)
    (t / "bin/toybox").write_text("#!/bin/sh\n")
    (t / "bin/toybox").chmod(0o755)
    (t / "bin/shadow-useradd").write_text("#!/bin/sh\n")
    (t / "bin/useradd").symlink_to("shadow-useradd")
    for n in ("reboot", "poweroff"):
        (t / "sbin" / n).symlink_to(f"/bin/{n}-openrc")
        (t / "usr/sbin" / n).symlink_to(f"/bin/{n}-openrc")
    for n, target in prev.items():
        (t / f"etc/jpkg/raspi5-fixups/{n}.prev").write_text(target + "\n")
    return t


def state(t):
    out = {}
    for d in ("bin", "sbin", "usr/sbin"):
        for n in LINKS:
            f = t / d / n
            out[f"{d}/{n}"] = (f"-> {os.readlink(f)}" if f.is_symlink()
                               else "file" if f.exists() else None)
    return out


import os
remove_code = ABS.sub(lambda m: "@ROOT@/" + m.group(1), hook("post_remove"))
check("post_remove: every absolute path moved", "@ROOT@/etc/jpkg/raspi5-fixups" in remove_code
      and "@ROOT@/bin/reboot" in remove_code)

# 1. records as 1.6.35 and earlier wrote them (toybox in every form):
#    nothing is pointed at toybox, the /sbin aliases go
with tempfile.TemporaryDirectory() as tmp:
    t = remove_root(tmp, {"adduser": "toybox", "addgroup": "toybox",
                          "reboot": "toybox", "poweroff": "/bin/toybox"})
    r = run_block(remove_code.replace("@ROOT@", tmp), tmp)
    st = state(t)
    check(f"post_remove runs: {r.stderr.strip()}", r.returncode == 0)
    for k, v in st.items():
        check(f"post_remove with toybox records: {k} is absent (got {v})", v is None)
    check("post_remove: records removed", not (t / "etc/jpkg/raspi5-fixups").exists())
    check("post_remove: says how to reboot without /bin/reboot", "openrc-shutdown -r now" in r.stdout)
    check("post_remove: names useradd", "useradd" in r.stdout)
    check("post_remove: shadow's useradd untouched", os.readlink(t / "bin/useradd") == "shadow-useradd")

# 2. no records at all (1.6.36 writes none): the same
with tempfile.TemporaryDirectory() as tmp:
    t = remove_root(tmp, {})
    r = run_block(remove_code.replace("@ROOT@", tmp), tmp)
    check(f"post_remove without records: all absent {state(t)}",
          r.returncode == 0 and all(v is None for v in state(t).values()))

# 3. a recorded target that is not toybox and still exists comes back;
#    one that is gone, is toybox by another name or is this package's
#    own does not; a path someone else filled is left alone
with tempfile.TemporaryDirectory() as tmp:
    t = remove_root(tmp, {"adduser": "my-adduser", "addgroup": "gone-addgroup",
                          "reboot": f"{tmp}/bin/my-reboot", "poweroff": "poweroff-openrc"})
    (t / "bin/my-adduser").write_text("#!/bin/sh\n")
    (t / "bin/my-reboot").write_text("#!/bin/sh\n")
    (t / "bin/poweroff").write_text("#!/bin/sh\n# the admin's\n")
    r = run_block(remove_code.replace("@ROOT@", tmp), tmp)
    st = state(t)
    check(f"post_remove: existing recorded adduser target restored ({st['bin/adduser']})",
          st["bin/adduser"] == "-> my-adduser")
    check(f"post_remove: vanished recorded target not linked ({st['bin/addgroup']})",
          st["bin/addgroup"] is None)
    check(f"post_remove: absolute recorded reboot target restored ({st['bin/reboot']})",
          st["bin/reboot"] == f"-> {tmp}/bin/my-reboot")
    check("post_remove: a file in place of /bin/poweroff kept",
          (t / "bin/poweroff").read_text().endswith("the admin's\n"))
with tempfile.TemporaryDirectory() as tmp:
    t = remove_root(tmp, {"adduser": "busybox-ish"})
    (t / "bin/busybox-ish").symlink_to("toybox")
    r = run_block(remove_code.replace("@ROOT@", tmp), tmp)
    check(f"post_remove: a recorded link to toybox is not followed ({state(t)['bin/adduser']})",
          state(t)["bin/adduser"] is None)

# --- post_install records no toybox target any more --------------------
check("post_install does not record toybox as the previous adduser/addgroup",
      not re.search(r"echo toybox\s*>", post))
check("post_install records no previous link target",
      not re.search(r"raspi5-fixups/[a-z]+\.prev", "\n".join(
          l for l in post.splitlines() if not l.lstrip().startswith("#"))))

print(f"t-hooks.py: {'ok' if not failures else str(failures) + ' failed'}")
sys.exit(1 if failures else 0)
