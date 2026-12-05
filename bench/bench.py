#!/usr/bin/env python3
"""Skratch large-library benchmark: drives the app in a running `Xvfb :79 -screen 0 1400x900x24`
and samples its memory and CPU through a fixed round of actions, the way the LinuxLinks player
reviews do. Memory is PSS (what ps_mem reports) summed over Skratch and its children (mpv), and
ps_mem itself (needs sudo). Xvfb draws in software, so its CPU figures are high; gpu.sh measures
CPU on the real GPU.

    bench.py <skratch binary> cold   # a fresh data folder: times the first scan of $BENCH/music
    bench.py <skratch binary> warm   # reuses it: start-up with the library already known"""
import os, subprocess, sys, time, json, sqlite3

BENCH = os.environ.get("BENCH", os.path.expanduser("~/skratch-bench"))
DATA = f"{BENCH}/data"
BIN = sys.argv[1]
LABEL = sys.argv[2]  # "cold" scans from scratch; anything else reuses the library
TICK = os.sysconf("SC_CLK_TCK")
ENV = dict(os.environ, DISPLAY=":79", LIBGL_ALWAYS_SOFTWARE="1", SKRATCH_DATA_DIR=DATA)
ENV.pop("WAYLAND_DISPLAY", None)
X = dict(ENV)
results = {}


def sh(*a):
    return subprocess.run(a, env=X, capture_output=True, text=True).stdout


def skratch_pid():
    for p in sh("pgrep", "-x", "skratch").split():
        try:
            if f"SKRATCH_DATA_DIR={DATA}".encode() in open(f"/proc/{p}/environ", "rb").read():
                return int(p)
        except OSError:
            pass


def tree(pid):
    out = [pid]
    for c in sh("pgrep", "-P", str(pid)).split():
        out += tree(int(c))
    return out


def pss_mb(pids):
    total = 0
    for p in pids:
        try:
            for line in open(f"/proc/{p}/smaps_rollup"):
                if line.startswith("Pss:"):
                    total += int(line.split()[1])
        except OSError:
            pass
    return round(total / 1024, 1)


def names(pids):
    return [open(f"/proc/{p}/comm").read().strip() for p in pids if os.path.exists(f"/proc/{p}/comm")]


def ps_mem(pids):
    out = subprocess.run(["sudo", "ps_mem", "-t", "-p", ",".join(map(str, pids))], capture_output=True, text=True).stdout.strip()
    return round(int(out) / 1024 / 1024, 1) if out.isdigit() else out


def cpu_ticks(pids):
    t = 0
    for p in pids:
        try:
            f = open(f"/proc/{p}/stat").read().rsplit(")", 1)[1].split()
            t += int(f[11]) + int(f[12])
        except OSError:
            pass
    return t


def measure(name, secs=20):
    pid = skratch_pid()
    pids = tree(pid)
    a = cpu_ticks(pids)
    time.sleep(secs)
    pids = tree(pid)
    cpu = (cpu_ticks(pids) - a) / TICK / secs * 100
    hwm = int([l for l in open(f"/proc/{pid}/status") if l.startswith("VmHWM")][0].split()[1]) // 1024
    results[name] = {"pss_mb": pss_mb(pids), "ps_mem_mb": ps_mem(pids), "cpu_pct_of_one_core": round(cpu, 1),
                     "skratch_peak_rss_mb": hwm, "processes": names(pids)}
    print(name, results[name], flush=True)


def click(x, y, wait=1.5):
    sh("xdotool", "mousemove", str(x), str(y), "click", "1")
    time.sleep(wait)


def shot(name):
    sh("ffmpeg", "-loglevel", "error", "-y", "-f", "x11grab", "-video_size", "1400x900", "-i", ":79", "-frames:v", "1", f"{BENCH}/{LABEL}-{name}.png")


def tracks():
    try:
        c = sqlite3.connect(f"file:{DATA}/library.sqlite3?mode=ro", uri=True, timeout=1)
        n = c.execute("SELECT count(*) FROM tracks").fetchone()[0]
        c.close()
        return n
    except sqlite3.Error:
        return -1


if LABEL == "cold":
    # a fresh data folder past the welcome page, sound at 0, with the bench library as its folder
    subprocess.run(["rm", "-rf", DATA])
    os.makedirs(DATA)
    json.dump({"setup_done": True, "volume": 0.0}, open(f"{DATA}/player.json", "w"))
    subprocess.Popen(["dbus-run-session", "--", BIN], env=ENV, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    sh("xdotool", "search", "--sync", "--name", "Skratch")
    time.sleep(2)
    os.kill(skratch_pid(), 15)
    time.sleep(1)
    c = sqlite3.connect(f"{DATA}/library.sqlite3")
    c.execute("INSERT INTO sources(path) VALUES (?)", (os.path.realpath(f"{BENCH}/music"),))
    c.commit()
    c.close()
    subprocess.run(["sh", "-c", "sync; echo 3 | sudo tee /proc/sys/vm/drop_caches >/dev/null"])

t0 = time.monotonic()
subprocess.Popen(["dbus-run-session", "--", BIN], env=ENV, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
sh("xdotool", "search", "--sync", "--name", "Skratch")
results["window_s"] = round(time.monotonic() - t0, 2)
pid = skratch_pid()
print("window after", results["window_s"], "s", flush=True)
peak = 0
while tracks() < 20000:
    peak = max(peak, pss_mb(tree(pid)))
    time.sleep(0.25)
    if time.monotonic() - t0 > 600:
        sys.exit("scan never finished")
results["library_ready_s"] = round(time.monotonic() - t0, 2)
results["pss_peak_while_loading_mb"] = peak
print("20000 tracks after", results["library_ready_s"], "s", flush=True)
time.sleep(3)
win = sh("xdotool", "search", "--name", "Skratch").split()[0]
sh("xdotool", "windowfocus", win)
click(77, 100, 3)
shot("tracks")
measure("idle_all_tracks")
# a fixed round of browsing: scroll the track list, every album cover, artists, a search
for _ in range(40):
    sh("xdotool", "mousemove", "700", "450", "click", "5")
    time.sleep(0.05)
click(70, 130, 2)
for _ in range(60):
    sh("xdotool", "mousemove", "700", "450", "click", "5")
    time.sleep(0.1)
shot("albums")
click(68, 160, 2)
click(1200, 80, 0.5)
sh("xdotool", "type", "--delay", "60", "Song 3 of album 150")
time.sleep(2)
shot("search")
sh("xdotool", "key", "Escape")
measure("after_browsing")
# playback in a fresh window, so the clicks land where the layout starts out
os.kill(pid, 15)
time.sleep(2)
subprocess.Popen(["dbus-run-session", "--", BIN], env=ENV, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
sh("xdotool", "search", "--sync", "--name", "Skratch")
time.sleep(3)
pid = skratch_pid()
sh("xdotool", "windowfocus", sh("xdotool", "search", "--name", "Skratch").split()[0])
click(77, 100, 2)
click(500, 212, 3)  # first track: starts playback (volume 0)
shot("playing-list")
measure("playing_on_track_list")
click(88, 220, 3)
shot("now-playing")
measure("playing_on_now_playing")
results["skratch_pid"] = pid
json.dump(results, open(f"{BENCH}/{LABEL}.json", "w"), indent=1)
os.kill(pid, 15)
