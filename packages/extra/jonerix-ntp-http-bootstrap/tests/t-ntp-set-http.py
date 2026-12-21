#!/usr/bin/env python3
"""Tests for bin/ntp-set-http.

The clock is never touched: `date` is a stub that keeps a fake clock in
a file, and `curl` is either a stub with canned headers or the real curl
talking to HTTP servers on 127.0.0.1 that this test starts (an honest
pair, a liar, a server in the past). Run with mksh like the real thing.
"""
import calendar
import email.utils
import http.server
import json
import os
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path

PKG = Path(__file__).resolve().parent.parent
MKSH = os.environ.get("MKSH") or shutil.which("mksh") or "/bin/mksh"
PY = sys.executable
FLOOR = "2026-12-18"
FLOOR_EPOCH = calendar.timegm((2026, 12, 18, 0, 0, 0))
failures = 0
passed = 0


def check(desc, cond, extra=""):
    global failures, passed
    if cond:
        passed += 1
    else:
        failures += 1
        print(f"FAIL: {desc} {extra}".rstrip(), file=sys.stderr)


def imf(epoch):
    return email.utils.formatdate(epoch, usegmt=True)


DATE_STUB = r'''#!PY
import json, os, sys, time
st = os.environ["FAKE_CLOCK"]
def load():
    with open(st) as f:
        d = json.load(f)
    if d.get("running"):
        return d["epoch"] + (time.time() - d["real"])
    return d["epoch"]
def save(e):
    with open(st) as f:
        d = json.load(f)
    d["epoch"] = e; d["real"] = time.time()
    with open(st, "w") as f:
        json.dump(d, f)
a = sys.argv[1:]
with open(os.environ["DATE_LOG"], "a") as log:
    log.write(" ".join(a) + "\n")
if a[:1] == ["-u"]:
    a = a[1:]
if a[:1] == ["-s"] and len(a) == 2:
    if os.environ.get("DATE_SET_FAILS"):
        sys.stderr.write("date: cannot set date: Operation not permitted\n"); sys.exit(1)
    if not a[1].startswith("@") or not a[1][1:].isdigit():
        sys.stderr.write("date: bad date %s\n" % a[1]); sys.exit(1)
    if not os.environ.get("DATE_SET_IGNORED"):
        save(int(a[1][1:]))
    print(time.strftime("%a %b %e %H:%M:%S UTC %Y", time.gmtime(load()))); sys.exit(0)
if len(a) == 1 and a[0].startswith("+"):
    print(time.strftime(a[0][1:], time.gmtime(int(load())))); sys.exit(0)
if not a:
    print(time.strftime("%a %b %e %H:%M:%S UTC %Y", time.gmtime(int(load())))); sys.exit(0)
sys.stderr.write("date stub: unexpected arguments %r\n" % sys.argv[1:]); sys.exit(2)
'''

CURL_STUB = r'''#!PY
import json, os, sys
with open(os.environ["CURL_LOG"], "a") as log:
    log.write(" ".join(sys.argv[1:]) + "\n")
url = sys.argv[-1]
with open(os.environ["CURL_MAP"]) as f:
    m = json.load(f)
if url not in m:
    sys.exit(7)
sys.stdout.write(m[url])
'''


class Env:
    def __init__(self, tmp: Path, clock: float, running=False, real_curl=False):
        self.tmp = tmp
        stub = tmp / "stub"
        stub.mkdir()
        for name, body in (("date", DATE_STUB), ("curl", CURL_STUB)):
            if name == "curl" and real_curl:
                continue
            f = stub / name
            f.write_text(body.replace("#!PY", "#!" + PY, 1))
            f.chmod(0o755)
        self.clock = tmp / "clock.json"
        self.clock.write_text(json.dumps({"epoch": clock, "real": time.time(), "running": running}))
        self.rtc = tmp / "since_epoch"
        self.curl_map = tmp / "curl.json"
        self.curl_map.write_text("{}")
        for log in ("date.log", "curl.log"):
            (tmp / log).write_text("")
        script = tmp / "ntp-set-http"
        # the same substitution the recipe's build makes
        script.write_text((PKG / "bin/ntp-set-http").read_text().replace("@BUILD_FLOOR@", FLOOR))
        self.script = script
        self.env = dict(os.environ)
        path = self.env["PATH"]
        if real_curl:
            # the real curl, but nothing else of the host's that is called date
            self.env["PATH"] = f"{stub}:{path}"
        else:
            self.env["PATH"] = f"{stub}:{path}"
        self.env.update(FAKE_CLOCK=str(self.clock), DATE_LOG=str(tmp / "date.log"),
                        CURL_LOG=str(tmp / "curl.log"), CURL_MAP=str(self.curl_map),
                        NTP_SET_HTTP_RTC=str(self.rtc))

    def serve(self, mapping):
        self.curl_map.write_text(json.dumps(mapping))

    def run(self, *args, script=None, extra_env=None):
        env = dict(self.env)
        env.update(extra_env or {})
        r = subprocess.run([MKSH, str(script or self.script), *args], env=env,
                           capture_output=True, text=True, timeout=120)
        self.out = r.stdout + r.stderr
        return r.returncode

    def now(self):
        d = json.loads(self.clock.read_text())
        if d.get("running"):
            return d["epoch"] + (time.time() - d["real"])
        return d["epoch"]

    def sets(self):
        return [l.split()[-1] for l in (self.tmp / "date.log").read_text().splitlines()
                if " -s " in f" {l} "]

    def curl_calls(self):
        return (self.tmp / "curl.log").read_text().splitlines()


def hdr(date_value):
    return f"HTTP/1.1 301 Moved Permanently\r\nServer: x\r\nDate: {date_value}\r\nLocation: https://x/\r\n\r\n"


def case(name, clock=0, running=False, real_curl=False):
    d = tempfile.mkdtemp(prefix="ntp-test-")
    e = Env(Path(d), clock, running, real_curl)
    e.name = name
    return e, d


T = calendar.timegm((2026, 12, 20, 12, 34, 56))      # "the true time"
A, B, C = "http://a.test/", "http://b.test/", "http://c.test/"

# 1. a copy that the build did not stamp refuses to run
e, d = case("unstamped")
rc = e.run(script=PKG / "bin/ntp-set-http")
check("unstamped: exit 1", rc == 1, e.out)
check("unstamped: says why", "not built by its recipe" in e.out, e.out)
check("unstamped: clock untouched", e.sets() == [])
shutil.rmtree(d)

# 2. a clock at or after the floor is left alone: no network, no date -s
for clock in (FLOOR_EPOCH, FLOOR_EPOCH + 5 * 86400, calendar.timegm((2041, 3, 1, 0, 0, 0))):
    e, d = case("plausible", clock)
    e.rtc.write_text("0\n")
    e.serve({A: hdr(imf(FLOOR_EPOCH - 400 * 86400)), B: hdr(imf(FLOOR_EPOCH - 400 * 86400))})
    rc = e.run("cf=" + A, "g=" + B)
    check(f"plausible {clock}: exit 0", rc == 0, e.out)
    check(f"plausible {clock}: no-op", e.sets() == [] and e.curl_calls() == [], e.out)
    check(f"plausible {clock}: says so", "leaving it alone" in e.out, e.out)
    shutil.rmtree(d)

# 3. RTC at or after the floor sets the clock, no network
e, d = case("rtc", 0)
e.rtc.write_text(f"{T}\n")
e.serve({A: hdr(imf(T)), B: hdr(imf(T))})
rc = e.run("cf=" + A, "g=" + B)
check("rtc: exit 0", rc == 0, e.out)
check("rtc: set from the RTC", e.sets() == [f"@{T}"], f"{e.sets()} {e.out}")
check("rtc: no network", e.curl_calls() == [])
shutil.rmtree(d)

# 3b. an RTC past 2038 (more than 32 bits) is read exactly
far = calendar.timegm((2040, 1, 1, 0, 0, 7))
e, d = case("rtc-2040", 0)
e.rtc.write_text(f"{far}\n")
rc = e.run("cf=" + A)
check("rtc after 2038: exact", rc == 0 and e.sets() == [f"@{far}"], f"{e.sets()} {e.out}")
shutil.rmtree(d)

# 4. a flat RTC (before the floor) is ignored; two operators that agree win
e, d = case("http", 0)
e.rtc.write_text("86400\n")
e.serve({A: hdr(imf(T)), B: hdr(imf(T + 10))})
rc = e.run("cf=" + A, "g=" + B)
check("http: exit 0", rc == 0, e.out)
check("http: flat RTC reported", "RTC is before" in e.out, e.out)
check("http: set once", len(e.sets()) == 1, f"{e.sets()} {e.out}")
if e.sets():
    v = int(e.sets()[0][1:])
    check("http: set to the servers' time", T <= v <= T + 12, f"{v - T}")
shutil.rmtree(d)

# 5. a liar first, then two honest servers: the liar is outvoted
e, d = case("liar", 0)
e.serve({A: hdr(imf(calendar.timegm((2031, 6, 1, 0, 0, 0)))), B: hdr(imf(T)), C: hdr(imf(T + 2))})
rc = e.run("evil=" + A, "cf=" + B, "g=" + C)
check("liar: exit 0", rc == 0, e.out)
check("liar: honest time used", len(e.sets()) == 1 and T <= int(e.sets()[0][1:]) <= T + 4,
      f"{e.sets()} {e.out}")
shutil.rmtree(d)

# 6. a server in the past (before the floor) is ignored
e, d = case("past", 0)
e.serve({A: hdr(imf(calendar.timegm((2020, 1, 1, 0, 0, 0)))), B: hdr(imf(T)), C: hdr(imf(T))})
rc = e.run("old=" + A, "cf=" + B, "g=" + C)
check("past: exit 0", rc == 0, e.out)
check("past: reported", "before 2026-12-18: ignored" in e.out, e.out)
check("past: honest time used", e.sets() == [f"@{T}"], f"{e.sets()} {e.out}")
shutil.rmtree(d)

# 7. one operator alone is never enough: fallback to the floor
e, d = case("same-operator", 0)
e.serve({A: hdr(imf(T)), B: hdr(imf(T))})
rc = e.run("cf=" + A, "cf=" + B)
check("same operator: exit 0", rc == 0, e.out)
check("same operator: floor used", e.sets() == [f"@{FLOOR_EPOCH}"], f"{e.sets()} {e.out}")
shutil.rmtree(d)

# 8. two operators that disagree: fallback to the floor
e, d = case("disagree", 0)
e.serve({A: hdr(imf(T)), B: hdr(imf(T + 3600))})
rc = e.run("cf=" + A, "g=" + B)
check("disagree: floor used", rc == 0 and e.sets() == [f"@{FLOOR_EPOCH}"], f"{e.sets()} {e.out}")
check("disagree: reported", "no two servers" in e.out, e.out)
shutil.rmtree(d)

# 9. "within a minute": 60 s apart agree, 61 s apart do not (static clock)
for gap, agree in ((60, True), (61, False), (-60, True), (-61, False)):
    e, d = case(f"gap {gap}", 0)
    e.serve({A: hdr(imf(T)), B: hdr(imf(T + gap))})
    rc = e.run("cf=" + A, "g=" + B)
    want = [f"@{T + gap}"] if agree else [f"@{FLOOR_EPOCH}"]
    check(f"gap {gap}: {'agree' if agree else 'disagree'}", rc == 0 and e.sets() == want,
          f"{e.sets()} {e.out}")
    shutil.rmtree(d)

# 10. a day boundary between the two answers does not confuse the offsets
mid = calendar.timegm((2026, 12, 20, 23, 59, 50))
e, d = case("midnight", 0)
e.serve({A: hdr(imf(mid)), B: hdr(imf(mid + 20))})
rc = e.run("cf=" + A, "g=" + B)
check("midnight: agree across days", rc == 0 and e.sets() == [f"@{mid + 20}"], f"{e.sets()} {e.out}")
shutil.rmtree(d)

# 11. answers after 2038 are handled exactly
far = calendar.timegm((2045, 7, 4, 1, 2, 3))
e, d = case("2045", 0)
e.serve({A: hdr(imf(far)), B: hdr(imf(far))})
rc = e.run("cf=" + A, "g=" + B)
check("2045: exact", rc == 0 and e.sets() == [f"@{far}"], f"{e.sets()} {e.out}")
shutil.rmtree(d)

# 12. malformed or obsolete Date formats are ignored
bad = ["Sunday, 06-Nov-94 08:49:37 GMT", "Sun Nov  6 08:49:37 1994", "garbage",
       "Sat, 29 Feb 2027 10:00:00 GMT", "Sun, 20 Dec 2026 24:00:00 GMT",
       "Sun, 20 Dec 2026 12:34:56 UTC", "Sun, 20 Dec 2026 12:34:56 GMT extra", ""]
for i, v in enumerate(bad):
    e, d = case(f"bad {i}", 0)
    e.serve({A: hdr(v) if v else "HTTP/1.1 200 OK\r\nServer: x\r\n\r\n", B: hdr(imf(T))})
    rc = e.run("cf=" + A, "g=" + B)
    check(f"bad date {v!r}: not used", rc == 0 and e.sets() == [f"@{FLOOR_EPOCH}"],
          f"{e.sets()} {e.out}")
    shutil.rmtree(d)
leap = calendar.timegm((2028, 2, 29, 6, 0, 0))
e, d = case("leap day", 0)
e.serve({A: hdr(imf(leap)), B: hdr(imf(leap))})
rc = e.run("cf=" + A, "g=" + B)
check("29 Feb 2028 is a date", e.sets() == [f"@{leap}"], f"{e.sets()} {e.out}")
shutil.rmtree(d)

# 13. nothing answers: the floor, forward only
e, d = case("offline", calendar.timegm((2025, 3, 1, 0, 0, 0)))
rc = e.run("cf=" + A, "g=" + B)
check("offline: exit 0", rc == 0, e.out)
check("offline: floor used", e.sets() == [f"@{FLOOR_EPOCH}"], f"{e.sets()} {e.out}")
check("offline: clock moved forward", e.now() == FLOOR_EPOCH)
shutil.rmtree(d)

# 14. date cannot set the clock, or does not change it: exit 1
for var, why in (("DATE_SET_FAILS", "date fails"), ("DATE_SET_IGNORED", "clock does not move")):
    e, d = case(var, 0)
    rc = e.run("cf=" + A, extra_env={var: "1"})
    check(f"{why}: exit 1", rc == 1, e.out)
    shutil.rmtree(d)

# 15. options
e, d = case("options", 0)
check("--floor", e.run("--floor") == 0 and e.out.strip() == FLOOR, e.out)
check("--help", e.run("--help") == 0 and "usage: ntp-set-http" in e.out, e.out)
check("bad option", e.run("--bogus") == 2, e.out)
check("bad server", e.run("cf=https://x/") == 2, e.out)
check("no date -s by options", e.sets() == [])
shutil.rmtree(d)

# 16. the script itself
src = (PKG / "bin/ntp-set-http").read_text()
check("runs under mksh", src.startswith("#!/bin/mksh\n"))
check("no awk", not any("awk" in l.split("#")[0] for l in src.splitlines()))
code = "\n".join(l for l in src.splitlines() if not l.lstrip().startswith("#"))
check("sets the clock only with date -u -s @", code.count("date -u -s") == 2
      and code.count('date -u -s "@$e"') == 1 and code.count('warn "date -u -s @$e failed"') == 1)
check("no fixed fallback date left", "1775001600" not in src and "2026-04-01" not in src)


# 17. real curl against servers on 127.0.0.1 (honest pair, liar, past)
def start_server(skew):
    class H(http.server.BaseHTTPRequestHandler):
        def date_time_string(self, timestamp=None):
            return imf(time.time() + skew)

        def do_HEAD(self):
            self.send_response(301)
            self.send_header("Location", "https://example.invalid/")
            self.end_headers()

        def log_message(self, *a):
            pass
    s = http.server.ThreadingHTTPServer(("127.0.0.1", 0), H)
    threading.Thread(target=s.serve_forever, daemon=True).start()
    return s, f"http://127.0.0.1:{s.server_address[1]}/"


def closed_port_url():
    s = socket.socket()
    s.bind(("127.0.0.1", 0))
    port = s.getsockname()[1]
    s.close()
    return f"http://127.0.0.1:{port}/"


curl = None
for p in os.environ["PATH"].split(os.pathsep):
    if (Path(p) / "curl").is_file() and os.access(Path(p) / "curl", os.X_OK):
        curl = str(Path(p) / "curl")
        break
try:
    servers = {k: start_server(v) for k, v in
               (("honest1", 0), ("honest2", 1), ("liar", 4 * 365 * 86400), ("past", -7 * 365 * 86400))}
except OSError as ex:
    servers = None
    print(f"t-ntp-set-http.py: server part skipped (cannot listen on 127.0.0.1: {ex})")
if curl is None:
    print("t-ntp-set-http.py: server part skipped (no curl)")
elif servers:
    url = {k: v[1] for k, v in servers.items()}
    dead = closed_port_url()
    # running fake clock at 1970: the servers' offsets stay consistent
    e, d = case("servers", 0, running=True, real_curl=True)
    rc = e.run("x=" + dead, "evil=" + url["liar"], "old=" + url["past"],
               "cf=" + url["honest1"], "g=" + url["honest2"])
    check("servers: exit 0", rc == 0, e.out)
    check("servers: dead server skipped", f"{dead}: no answer" in e.out, e.out)
    check("servers: past server ignored", "ignored" in e.out, e.out)
    check("servers: clock set once", len(e.sets()) == 1, f"{e.sets()} {e.out}")
    check("servers: clock now right", abs(e.now() - time.time()) <= 3, f"{e.now() - time.time()}")
    shutil.rmtree(d)
    e, d = case("servers-liar-only", 0, running=True, real_curl=True)
    rc = e.run("evil=" + url["liar"], "cf=" + url["honest1"], "old=" + url["past"])
    check("liar and one honest: floor", rc == 0 and e.sets() == [f"@{FLOOR_EPOCH}"], f"{e.sets()} {e.out}")
    shutil.rmtree(d)
    e, d = case("servers-plausible", time.time(), running=True, real_curl=True)
    rc = e.run("evil=" + url["liar"], "evil2=" + url["liar"])
    check("plausible clock: two agreeing liars change nothing", rc == 0 and e.sets() == [], e.out)
    shutil.rmtree(d)
    for s, _ in servers.values():
        s.shutdown()

# 18. the hooks act on the root jpkg names when it is visible from here
# (a host-side run for another root) and never on this host's /etc
try:
    import tomllib
except ImportError:
    tomllib = None
if tomllib is None:
    print("t-ntp-set-http.py: hook part skipped (no tomllib)")
else:
    hooks = tomllib.loads((PKG / "recipe.toml").read_text())["hooks"]
    with tempfile.TemporaryDirectory() as d:
        root = Path(d)
        (root / "etc/runlevels/default").mkdir(parents=True)
        (root / "etc/runlevels/boot").mkdir(parents=True)
        env = {"PATH": os.environ["PATH"], "JPKG_ROOT": str(root)}
        r = subprocess.run([MKSH, "-c", hooks["post_install"]], env=env, capture_output=True, text=True)
        link = root / "etc/runlevels/default/ntp-bootstrap"
        check("post_install: exit 0", r.returncode == 0, r.stderr)
        check("post_install: link in the named root", link.is_symlink()
              and os.readlink(link) == "/etc/init.d/ntp-bootstrap")
        r = subprocess.run([MKSH, "-c", hooks["post_install"]], env=env, capture_output=True, text=True)
        check("post_install: second run fine", r.returncode == 0 and link.is_symlink(), r.stderr)
        (root / "etc/runlevels/boot/ntp-bootstrap").symlink_to("/etc/init.d/ntp-bootstrap")
        r = subprocess.run([MKSH, "-c", hooks["post_remove"]], env=env, capture_output=True, text=True)
        check("post_remove: links gone", r.returncode == 0 and not link.is_symlink()
              and not (root / "etc/runlevels/boot/ntp-bootstrap").is_symlink(), r.stderr)
    for name in ("post_install", "post_remove"):
        body = hooks[name]
        check(f"{name}: every path carries the root prefix",
              all('"$_r/etc/' in l for l in body.splitlines() if "/etc/runlevels" in l
                  and not l.lstrip().startswith("#")))

print(f"t-ntp-set-http.py: {passed} passed, {failures} failed")
sys.exit(1 if failures else 0)
