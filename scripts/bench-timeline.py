"""Run isolated Release timeline replays. Only Linux requires psutil."""
import argparse
import csv
import ctypes
import json
import hashlib
import math
import os
from pathlib import Path
import platform
import statistics
import subprocess
import sys
import threading
import time

ROOT = Path(__file__).resolve().parents[1]
TARGET = ROOT / "desktop/target"
if sys.platform == "darwin":
    libc = ctypes.CDLL(None)
    ratio = (ctypes.c_uint32 * 2)()
    libc.mach_timebase_info(ctypes.byref(ratio))

    def sample(pid):
        # rusage_info_v0. User and system time are in Mach ticks.
        info = (ctypes.c_uint64 * 12)()
        if libc.proc_pid_rusage(pid, 0, ctypes.byref(info)):
            raise ProcessLookupError(pid)
        return (info[2]+info[3])*ratio[0]/ratio[1]/1e9, info[8], info[9]
elif sys.platform == "win32":
    from ctypes import wintypes as wt

    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    kernel.OpenProcess.restype = wt.HANDLE
    kernel.OpenProcess.argtypes = [wt.DWORD, wt.BOOL, wt.DWORD]
    kernel.CloseHandle.argtypes = [wt.HANDLE]

    class ProcessMemoryCounters(ctypes.Structure):
        _fields_ = [("cb", wt.DWORD), ("faults", wt.DWORD)] + [
            (name, ctypes.c_size_t) for name in ("peak", "rss", "peak_paged", "paged",
                                                "peak_nonpaged", "nonpaged", "pagefile", "peak_pagefile")]

    def sample(pid):
        # PROCESS_QUERY_INFORMATION | PROCESS_VM_READ. Working set is NOT private WS.
        handle = kernel.OpenProcess(0x410, False, pid)
        if not handle:
            raise ProcessLookupError(pid)
        try:
            times = [ctypes.c_ulonglong() for _ in range(4)]
            mem = ProcessMemoryCounters()
            mem.cb = ctypes.sizeof(mem)
            if not kernel.GetProcessTimes(wt.HANDLE(handle), *(ctypes.byref(t) for t in times)):
                raise ProcessLookupError(pid)
            if not kernel.K32GetProcessMemoryInfo(wt.HANDLE(handle), ctypes.byref(mem), mem.cb):
                raise ProcessLookupError(pid)
            return (times[2].value + times[3].value) / 1e7, mem.rss, None
        finally:
            kernel.CloseHandle(handle)
else:
    import psutil

    def sample(pid):
        try:
            p = psutil.Process(pid)
            t = p.cpu_times()
            return t.user+t.system, p.memory_info().rss, None
        except psutil.NoSuchProcess as exc:
            raise ProcessLookupError(pid) from exc


def display_mode():
    if sys.platform == "win32":
        class DisplayMode(ctypes.Structure):
            # DEVMODEW display union, followed by the form name and display fields.
            _fields_ = [("device", wt.WCHAR * 32), ("spec", wt.WORD), ("driver", wt.WORD),
                        ("size", wt.WORD), ("extra", wt.WORD), ("fields", wt.DWORD),
                        ("settings", ctypes.c_byte * 26), ("form", wt.WCHAR * 32),
                        ("dpi", wt.WORD), ("bits", wt.DWORD), ("width", wt.DWORD),
                        ("height", wt.DWORD), ("flags", wt.DWORD), ("hz", wt.DWORD),
                        ("tail", wt.DWORD * 8)]
        mode = DisplayMode()
        mode.size = ctypes.sizeof(mode)
        if not ctypes.windll.user32.EnumDisplaySettingsW(None, -1, ctypes.byref(mode)):
            raise RuntimeError("Cannot query primary display mode")
        return f"{mode.width}x{mode.height} @ {mode.hz}Hz"
    if sys.platform != "darwin":
        return None
    info = subprocess.check_output(["system_profiler", "SPDisplaysDataType"], text=True)
    return " / ".join(line.strip() for line in info.splitlines()
                      if "Hz" in line or "Resolution:" in line)


def run(args, scene, renderer, rep, *, launch=subprocess.Popen, on_start=None):
    if sys.platform == "darwin":
        session = subprocess.check_output(["ioreg", "-n", "Root", "-d1"])
        if b'"CGSSessionScreenIsLocked"=Yes' in session:
            raise SystemExit("macOS session locked. Stopping before launching the next replay.")
    before = display_mode()
    env = {k: v for k, v in os.environ.items() if not k.startswith(("TUKA_BENCH_", "GPUI_KIT_DRIVER"))}
    env.update(TUKA_BENCH_SCENE=scene, TUKA_TIMELINE_RENDERER=renderer,
               TUKA_BENCH_SCALE=str(args.scale))
    if args.soak:
        env["TUKA_BENCH_SOAK"] = "1"
    if args.idle_probe:
        env["TUKA_BENCH_IDLE_PROBE"] = "1"
    if args.ax:
        env["TUKA_BENCH_AX"] = "1"
    if args.steady_caret:
        env["TUKA_BENCH_STEADY_CARET"] = "1"
    if args.steady_scrollbar:
        env["TUKA_BENCH_STEADY_BAR"] = "1"
    if args.neutral_focus:
        env["TUKA_BENCH_NEUTRAL"] = "1"
    if args.workspace:
        env["TUKA_BENCH_WORKSPACE"] = "1"
    if args.manual:
        env["TUKA_BENCH_MANUAL"] = "1"
        print(f"{scene} {renderer} – scroll manually when START appears", flush=True)
    with launch([args.binary, "--timeline-bench"], env=env,
                stdin=subprocess.PIPE if scene == "S10" else subprocess.DEVNULL,
                stdout=subprocess.PIPE, text=True, encoding="utf8") as p:
        if scene=="S10":
            p.stdin.write(args.events)
            p.stdin.close()
        events = {}
        def collect():
            for line in p.stdout:
                if line.startswith("START "):
                    events["begin"] = time.monotonic()
                    if args.manual:
                        print(f"START – scroll for {40*args.scale:g}s", flush=True)
                if line.startswith("IDLE "):
                    events["idle_probe"] = json.loads(line[5:])
                if line.startswith("RESULT "):
                    events["end"] = time.monotonic()
                    events["result"] = json.loads(line[7:])
        reader = threading.Thread(target=collect, daemon=True)
        reader.start()
        samples = []
        start = last = time.monotonic()
        try:
            if on_start:
                on_start(p)
            cpu, _, _ = sample(p.pid)
            while p.poll() is None:
                if time.monotonic()-start > 90+70*args.scale:
                    raise TimeoutError(scene)
                try:
                    p.wait(timeout=.25)
                    break
                except subprocess.TimeoutExpired:
                    pass
                try:
                    new, rss, footprint = sample(p.pid)
                except ProcessLookupError:
                    break
                now = time.monotonic()
                samples.append([now, 100*(new-cpu)/(now-last), rss, footprint, now-last])
                last, cpu = now, new
        finally:
            if p.poll() is None:
                p.kill()
            p.wait()
            reader.join()
    if p.returncode or "result" not in events or "begin" not in events:
        raise RuntimeError(f"{scene} {renderer} failed: {p.returncode}")
    result = events["result"]
    if args.ax and not result["ax"]:
        raise RuntimeError("AccessKit not active")
    result.update(display_before=before, display_after=display_mode())
    begin, end = events["begin"], events["end"]
    for row in samples:
        row[0] -= begin
    active = [r for r in samples if r[0] >= r[4] and r[0] <= end-begin]
    if not active or not result["frames"] or not result["distance"]:
        raise RuntimeError(f"No scroll samples for {scene}, check window visibility")
    usage = sorted(r[1] for r in active)
    idle = [r[1] for r in samples if r[0]-r[4] >= end-begin+2]
    if args.idle_probe:
        probe = events["idle_probe"]
        result["idle_probe"] = probe
        if not probe["foreground"] or probe["focused"] != (not args.neutral_focus):
            result["excluded_reason"] = "idle focus mismatch"
        # Keep the original 2–5 s idle window separate from the extended observation.
        idle = [v for t,v,_,_,dt in samples if t-dt >= end-begin+2 and t <= end-begin+5]
        for lo, hi in ((0,1), (2,3), (3,5), (5,15)):
            weights = [(v, max(0, min(t, end-begin+hi)-max(t-dt,end-begin+lo)))
                       for t,v,_,_,dt in samples]
            duration = sum(w for _,w in weights)
            result[f"cpu_{lo}_{hi}"] = sum(v*w for v,w in weights)/duration if duration else None
            result[f"paints_{lo}_{hi}"] = sum(lo <= t < hi for t in probe["paints"])
    result.update(scene=scene, renderer=renderer, repeat=rep, samples=samples,
                  cpu=sum(r[1]*r[4] for r in active)/sum(r[4] for r in active),
                  peak=max(usage), cpu95=usage[math.ceil(.95*len(usage))-1],
                  rss_mb=statistics.median(r[2] for r in active)/2**20,
                  footprint_mb=statistics.median(r[3] for r in active)/2**20 if active[0][3] else None,
                  idle=statistics.mean(idle) if idle else None,
                  fps=result["frames"]/result["duration"],
                  rows_frame=result["rows"]/result["frames"],
                  blocks_frame=result["blocks"]/result["frames"])
    return result


def plot(path, title, lines, limits=()):
    xmax = max((x for _, _, pts in lines for x, _ in pts), default=1) or 1
    ymax = max([1, *limits, *(y for _, _, pts in lines for _, y in pts)])
    def xy(x, y):
        return f"{65+745*x/xmax:.2f},{355-290*y/ymax:.2f}"
    with path.open("w", encoding="utf8") as out:
        def write(s):
            print(s, file=out)
        write('<svg xmlns="http://www.w3.org/2000/svg" width="860" height="410" font-family="sans-serif" font-size="13">')
        write(f'<rect width="100%" height="100%" fill="white"/><text x="25" y="25">{title}</text>')
        for i in range(6):
            y = 355-58*i
            write(f'<path d="M65 {y}H810" stroke="#ddd"/><text x="8" y="{y}">{ymax*i/5:.1f}</text>')
            write(f'<text x="{65+149*i}" y="377">{xmax*i/5:.1f}</text>')
        for y in limits:
            write(f'<polyline points="{xy(0,y)} {xy(xmax,y)}" stroke="#b91c1c" stroke-dasharray="5 4"/>')
        for i, (label, color, pts) in enumerate(lines):
            write(f'<text x="{65+i*190}" y="49" fill="{color}">{label}</text>')
            points = " ".join(xy(x,y) for x,y in pts)
            write(f'<polyline points="{points}" stroke="{color}" stroke-width="2" fill="none"/>')
        write('</svg>')


def report(out, data):
    paired = len({r["renderer"] for r in data}) == 2
    issues = {}
    reference = data[0].get("display_before")
    for r in data:
        pair = issues.setdefault((r["scene"], r["repeat"]), [])
        if any(r.get(k) != reference for k in ("display_before", "display_after")):
            pair.append(r["renderer"] + " display changed")
        if r.get("excluded_reason"):
            pair.append(r["excluded_reason"])
        if r["hidden_s"] > 0 or r["inactive_s"] > .05:
            pair.append(r["renderer"] + " background")
        pre = [v for t, v, _, _, dt in r["samples"] if -min(4, r["duration"]/10) <= t-dt and t <= 0]
        r["idle_before"] = statistics.mean(pre) if pre else None
    for key, reasons in issues.items():
        pair = [r for r in data if (r["scene"], r["repeat"]) == key]
        if paired and len(pair) != 2:
            reasons.append("incomplete")
        if len({(r["ax"], r["turns"], r["size"]) for r in pair}) != 1:
            reasons.append("environment mismatch")
        for r in pair:
            r["excluded"] = ", ".join(reasons)
    keys = list(dict.fromkeys(k for r in data for k in r if k not in ("samples", "bins", "cache_samples", "idle_probe")))
    with (out/"runs.csv").open("w", newline="") as f:
        w = csv.DictWriter(f, keys, extrasaction="ignore")
        w.writeheader()
        w.writerows(data)
    with (out/"conditions.md").open("w", encoding="utf8") as f:
        f.write("# Replay conditions by pair\n\n")
        for (scene, rep), reasons in issues.items():
            f.write(f"- {scene} run {rep} — {', '.join(reasons) or 'included'}\n")
        for r in data:
            if r["duration"] < 590:
                continue
            f.write(f"\n## {r['renderer']} memory by minute (MiB)\n\n")
            f.write("|Minute|RSS|Footprint|Decoded cache (last)|Cumulative image loads|\n")
            f.write("|---|---:|---:|---:|---:|\n")
            for i in range(10):
                samples = [x for x in r["samples"] if i*60 <= x[0] < (i+1)*60]
                def mib(index):
                    vals = [x[index] for x in samples if x[index] is not None]
                    return f"{statistics.median(vals)/2**20:.1f}" if vals else "—"
                points = [v for v in r.get("cache_samples", []) if i * 6 < v[0] <= (i + 1) * 6]
                cache = f"{points[-1][1]:.2f}|{points[-1][2]}" if points else "—|—"
                f.write(f"|{i+1}|{mib(2)}|{mib(3)}|{cache}|\n")
    data = [r for r in data if not r["excluded"]]
    if not data:
        (out/"summary.md").write_text("No valid runs. See conditions.md.\n", encoding="utf8")
        for plot_name in ("length.svg", "frames.svg", "cpu.svg"):
            (out/plot_name).unlink(missing_ok=True)
        return
    metrics = ["cpu","cpu95","peak","fps","draw50","draw95","draw99","over8","over16","over33",
               "latency95","interval95","paint_interval95","max_paint_gap","inactive_s","hidden_s","distance","first_ms","rss_mb","footprint_mb",
               "rows_frame","blocks_frame","invalidated","idle_before","idle"]
    scenes = sorted(set(r["scene"] for r in data))
    groups = {}
    for s in scenes:
        for mode in ("legacy","virtual"):
            rows = [r for r in data if (r["scene"],r["renderer"]) == (s,mode)]
            if rows:
                groups[s,mode] = rows
    def med(rows, k):
        return statistics.median(r[k] for r in rows)
    with (out/"summary.md").open("w", encoding="utf8") as f:
        f.write("# Tuka timeline replay\n\nMedian (worst), CPU in % of one core, times in ms, over-budget as fractions. FPS counts GPUI draws, not display scans. See [exclusions](conditions.md).\n\n")
        f.write("|Scene|Metric|Legacy|Virtual|Change|\n|---|---|---:|---:|---:|\n")
        for s in scenes:
            for k in metrics:
                values, cell = [], []
                for mode in ("legacy","virtual"):
                    vals = [r[k] for r in groups.get((s,mode),[]) if r[k] is not None]
                    if vals:
                        value = statistics.median(vals)
                        values.append(value)
                        cell.append(f"{value:.3f} ({(min if k=='fps' else max)(vals):.3f})")
                    else:
                        cell.append("—")
                delta = f"{values[1]/values[0]-1:+.1%}" if len(values)==2 and values[0] else "—"
                f.write(f"|{s}|{k}|{cell[0]}|{cell[1]}|{delta}|\n")
        for s in scenes:
            if (s,"legacy") not in groups or (s,"virtual") not in groups:
                continue
            a,b = groups[s,"legacy"],groups[s,"virtual"]
            checks = {"distance":abs(med(b,"distance")/med(a,"distance")-1)<=.02,
                      "fps":med(b,"fps")>=med(a,"fps"),"draw95":med(b,"draw95")<=8.333,
                      "draw99":med(b,"draw99")<=16.667}
            if s in ("S3","S4","S5"):
                checks.update(cpu=med(b,"cpu")<=min(30,.4*med(a,"cpu")))
            if s=="S1":
                checks.update(short=all(med(b,k)<=1.1*med(a,k) for k in ("draw95","first_ms")))
            if s=="S5" and ("S2","virtual") in groups:
                checks.update(growth=med(b,"cpu")<=1.3*med(groups["S2","virtual"],"cpu"))
            checks.update(accessibility=len({r["ax"] for r in a+b})==1,
                          no_stalls=all((r["max_paint_gap"] or 0)<500 for r in a+b))
            if all(r["idle"] is not None and r["idle_before"] is not None for r in b):
                checks.update(idle=max(med(b,"idle"), med(b,"idle_before"))<=.5)
            else:
                checks.update(idle_measured=False)
            f.write(f"\n{s} ({len(a)} pairs) failed gates: {', '.join(k for k,v in checks.items() if not v) or 'none'}\n")
    lengths,series,frames=[],[],[]
    focus="S3" if "S3" in scenes else scenes[0]
    for mode,color in [("legacy","#ce531d"),("virtual","#05759c")]:
        lengths.append((mode,color,[(n,med(groups[s,mode],"cpu")) for s,n in
                                    [("S1",10),("S2",100),("S3",173),("S4",500),("S5",2000)] if (s,mode) in groups]))
        if (focus,mode) in groups:
            runs=groups[focus,mode]
            row=sorted(runs,key=lambda r:r["cpu"])[len(runs)//2]
            series.append((mode,color,[(r[0],r[1]) for r in row["samples"] if 0<=r[0]<=row["duration"]]))
            points=[]
            count=0
            for ns,n in row["bins"]:
                count+=n
                points.append((100*count/row["frames"],ns/1e6))
            frames.append((mode,color,points))
    plot(out/"length.svg","Turns vs CPU (%) — scene mix varies",lengths)
    plot(out/"cpu.svg",focus+" elapsed seconds vs CPU (%)",series)
    plot(out/"frames.svg",focus+" draw percentile (%) vs milliseconds — 8.33 / 16.67 ms",frames,[8.333,16.667])


def main():
    ap=argparse.ArgumentParser()
    ap.add_argument("--renderer",choices=["legacy","virtual","both"],default="both")
    ap.add_argument("--repeat",type=int,default=5)
    ap.add_argument("--scenes",nargs="+",default=[f"S{i}" for i in range(1,10)])
    ap.add_argument("--scale",type=float,default=1,help="Phase time factor for smoke tests only")
    ap.add_argument("--binary",type=Path,default=TARGET/"release"/("tuka.exe" if os.name=="nt" else "tuka"))
    ap.add_argument("--out",type=Path,default=TARGET/"timeline-bench"/time.strftime("%Y%m%d-%H%M%S"))
    ap.add_argument("--ax", action="store_true", help="Request the macOS replay window’s own accessibility tree")
    ap.add_argument("--steady-scrollbar", action="store_true", help="Always show replay scrollbars for a separate idle diagnostic")
    ap.add_argument("--steady-caret", action="store_true", help="Keep the focused replay caret visible without blinking")
    ap.add_argument("--idle-probe", action="store_true", help="Observe the workspace for 15 real seconds after scrolling")
    ap.add_argument("--neutral-focus", action="store_true", help="Focus the workspace instead of the composer for a separate idle diagnostic")
    ap.add_argument("--workspace", action="store_true", help="Include real chat chrome and composer without starting services")
    ap.add_argument("--manual", action="store_true", help="Use actual wheel/trackpad input")
    ap.add_argument("--report", type=Path, help="Regenerate reports from an existing raw.json")
    ap.add_argument("--soak",action="store_true",help="10 minutes scrolling, switching S4/S8 every 10s")
    ap.add_argument("--events-stdin",action="store_true",help="S10 only. Read a local JSON EventView array from stdin")
    args=ap.parse_args()
    if args.ax and sys.platform != "darwin":
        ap.error("--ax requires macOS")
    if args.report:
        report(args.report.parent, json.loads(args.report.read_text(encoding="utf8"))["runs"])
        return
    if args.idle_probe or args.steady_caret or args.soak or args.neutral_focus or args.steady_scrollbar:
        args.workspace = True
    if args.soak and args.manual:
        ap.error("choose either manual input or soak")
    if not set(args.scenes) <= {f"S{i}" for i in range(1,11)} or len(set(args.scenes)) != len(args.scenes):
        ap.error("choose distinct scenes S1 to S10")
    if args.soak:
        args.scale=15
        args.scenes=["S4"]
        args.repeat=1
    if "S10" in args.scenes:
        if not args.events_stdin:
            ap.error("S10 needs --events-stdin")
        args.events=sys.stdin.read()
        if not isinstance(json.loads(args.events),list):
            ap.error("S10 needs an array")
    if args.repeat<1 or not math.isfinite(args.scale) or args.scale<.05:
        ap.error("invalid scale or repeat")
    args.out.mkdir(parents=True,exist_ok=True)
    print(args.out, flush=True)
    meta={"platform":platform.platform(),"commit":subprocess.check_output(["git","rev-parse","HEAD"],cwd=ROOT,text=True).strip(),
          "dirty":bool(subprocess.check_output(["git","status","--porcelain"],cwd=ROOT)),
          "scale":args.scale,"soak":args.soak,"daemon":"not started","repeat":args.repeat}
    meta["display"] = display_mode()
    meta.update(steady_caret=args.steady_caret, idle_probe=args.idle_probe, manual=args.manual, workspace=args.workspace, ax_requested=args.ax, neutral_focus=args.neutral_focus, steady_scrollbar=args.steady_scrollbar, sha256=hashlib.sha256(args.binary.read_bytes()).hexdigest())
    data=[]
    for rep in range(args.repeat):
        for s in args.scenes:
            modes=["legacy","virtual"] if args.renderer=="both" else [args.renderer]
            for mode in (modes[::-1] if rep%2 else modes):
                row=run(args,s,mode,rep+1)
                data.append(row)
                print(s,mode,*(f"{k}={row[k]:.2f}" for k in ("cpu","fps","draw95","distance")),flush=True)
                report(args.out,data)
                (args.out/"raw.json").write_text(json.dumps(dict(meta=meta,runs=data)),encoding="utf8")


if __name__=="__main__":
    main()
