#!/usr/bin/env python3
"""Post-session telemetry analyzer for Obsidian-7 standalone rack JSONL logs.

Zero third-party dependencies (Python 3 stdlib only).

Usage:
  python3 scripts/analyze_telemetry.py                       # auto-pick latest log
  python3 scripts/analyze_telemetry.py path/to/telemetry.jsonl
  python3 scripts/analyze_telemetry.py --json path/to/telemetry.jsonl
"""

from __future__ import annotations

import argparse
import datetime as dt
import glob
import json
import os
import statistics
import sys
import tempfile
from collections import defaultdict
from pathlib import Path
from typing import Any


def default_log_dirs() -> list[Path]:
    dirs: list[Path] = []
    env_dir = os.environ.get("OBSIDIAN_LOG_DIR", "").strip()
    if env_dir:
        dirs.append(Path(env_dir))
    if sys.platform == "win32":
        appdata = os.environ.get("APPDATA")
        if appdata:
            dirs.append(Path(appdata) / "obsidian-7" / "logs")
    home = Path.home()
    dirs.append(home / ".config" / "obsidian-7" / "logs")
    dirs.append(Path(tempfile.gettempdir()) / "obsidian-7-logs")
    return dirs


def find_latest_log() -> Path | None:
    candidates: list[Path] = []
    for d in default_log_dirs():
        if d.is_dir():
            for p in glob.glob(str(d / "telemetry*.jsonl")):
                candidates.append(Path(p))
    if not candidates:
        return None
    candidates.sort(key=lambda p: p.stat().st_mtime, reverse=True)
    return candidates[0]


def pct(vals: list[float], p: float) -> float:
    if not vals:
        return 0.0
    s = sorted(vals)
    idx = min(len(s) - 1, max(0, int(round((p / 100.0) * (len(s) - 1)))))
    return s[idx]


def fmt_ts(ts_ms: int) -> str:
    return dt.datetime.fromtimestamp(ts_ms / 1000.0).strftime("%H:%M:%S")


def fmt_dur(secs: float) -> str:
    secs = max(0.0, secs)
    if secs < 60.0:
        return f"{secs:.1f}s"
    mins, rem = divmod(int(round(secs)), 60)
    if mins < 60:
        return f"{mins}m {rem:02d}s"
    hrs, mins = divmod(mins, 60)
    return f"{hrs}h {mins:02d}m {rem:02d}s"


def analyze_files(paths: list[Path]) -> dict[str, Any]:
    windows: list[dict[str, Any]] = []
    events: list[dict[str, Any]] = []
    parse_errors = 0

    for path in paths:
        with path.open("r", encoding="utf-8", errors="replace") as fh:
            for line in fh:
                line = line.strip()
                if not line:
                    continue
                try:
                    rec = json.loads(line)
                except json.JSONDecodeError:
                    parse_errors += 1
                    continue
                kind = rec.get("kind")
                if kind == "window":
                    windows.append(rec)
                elif kind == "event":
                    events.append(rec)

    all_ts = [int(r["ts_ms"]) for r in windows + events if "ts_ms" in r]
    start_ms = min(all_ts) if all_ts else 0
    end_ms = max(all_ts) if all_ts else 0
    wall_secs = (end_ms - start_ms) / 1000.0 if end_ms > start_ms else 0.0

    active_wins = [w for w in windows if w.get("active")]
    active_secs = sum(float(w.get("dur_ms", 100)) for w in active_wins) / 1000.0

    # Audio device metadata from most recent start event
    audio_device = "unknown"
    sample_rate = None
    for ev in events:
        if ev.get("event") in ("telemetry_log_started", "audio_connected"):
            if ev.get("audio_device"):
                audio_device = str(ev["audio_device"])
            elif ev.get("device"):
                audio_device = str(ev["device"])
            if ev.get("sample_rate"):
                sample_rate = ev["sample_rate"]

    # System / RT health counters
    xruns = sum(int(w.get("xrun_delta", 0)) for w in windows)
    glitches = sum(int(w.get("glitches", 0)) for w in windows)
    nans = sum(int(w.get("nan_delta", 0)) for w in windows)
    out_clips = sum(int(w.get("out_clips", 0)) for w in windows)
    reconnects = sum(1 for e in events if e.get("event") == "audio_reconnect")

    cpu_avgs = [float(w.get("cpu_avg", 0.0)) for w in windows]
    cpu_maxes = [float(w.get("cpu_max", 0.0)) for w in windows]
    temps = [float(w["cpu_temp_c"]) for w in windows if float(w.get("cpu_temp_c", -1.0)) > 0.0]
    throttled_wins = sum(1 for w in windows if w.get("throttled"))

    # Active-playing gain staging metrics
    di_pks = [float(w["di_pk"]) for w in active_wins if float(w.get("di_pk", -120.0)) > -90.0]
    di_rmss = [float(w["di_rms"]) for w in active_wins if float(w.get("di_rms", -120.0)) > -90.0]
    lim_grs = [float(w.get("lim_gr", 0.0)) for w in active_wins]
    comp_grs = [float(w.get("comp_gr", 0.0)) for w in active_wins if w.get("comp_on")]
    chug_grs = [float(w.get("chug_gr", 0.0)) for w in active_wins]

    lim_engaged = sum(1 for g in lim_grs if g > 0.5)
    lim_heavy = sum(1 for g in lim_grs if g > 2.0)

    # Anomaly detection with timestamps
    anomalies: list[dict[str, Any]] = []
    crest_collapses: list[dict[str, Any]] = []
    for w in windows:
        ts_ms = int(w.get("ts_ms", 0))
        ch = str(w.get("channel", "?"))
        preset = str(w.get("preset", "")) or ch
        if int(w.get("xrun_delta", 0)) > 0:
            anomalies.append({
                "ts_ms": ts_ms,
                "severity": "FAIL",
                "type": "xrun",
                "msg": f"+{w['xrun_delta']} XRUN (total {w.get('xrun_total')}) on {ch} [{preset}] (cpu_max={w.get('cpu_max')}%)",
            })
        if int(w.get("glitches", 0)) > 0:
            anomalies.append({
                "ts_ms": ts_ms,
                "severity": "FAIL",
                "type": "dropout",
                "msg": f"{w['glitches']} active zero-gap dropout(s) on {ch} [{preset}]",
            })
        if int(w.get("nan_delta", 0)) > 0:
            anomalies.append({
                "ts_ms": ts_ms,
                "severity": "FAIL",
                "type": "nan",
                "msg": f"{w['nan_delta']} NaN recovery event(s) on {ch} [{preset}]",
            })
        if int(w.get("out_clips", 0)) > 0:
            anomalies.append({
                "ts_ms": ts_ms,
                "severity": "WARN",
                "type": "out_clip",
                "msg": f"{w['out_clips']} clipped output sample(s) on {ch} [{preset}] (foh_pk={w.get('foh_pk')} dB)",
            })
        if float(w.get("cpu_max", 0.0)) >= 75.0:
            anomalies.append({
                "ts_ms": ts_ms,
                "severity": "FAIL",
                "type": "cpu_spike",
                "msg": f"CPU spike {w['cpu_max']}% on {ch} [{preset}]",
            })
        if w.get("active") and float(w.get("di_pk", -120.0)) >= -1.0:
            anomalies.append({
                "ts_ms": ts_ms,
                "severity": "WARN",
                "type": "di_clip",
                "msg": f"Hardware DI clipped ({w['di_pk']} dBFS) on {ch} [{preset}]",
            })
        if (
            w.get("active")
            and ch in ("acoustic", "clean")
            and not w.get("comp_on", False)
            and float(w.get("di_crest", 0.0)) > 10.0
            and float(w.get("pre_crest", 0.0)) > 0.0
        ):
            drop = float(w["di_crest"]) - float(w["pre_crest"])
            if drop > 7.5:
                entry = {
                    "ts_ms": ts_ms,
                    "severity": "WARN",
                    "type": "pre_cab_crest_collapse",
                    "drop_db": round(drop, 1),
                    "msg": (
                        f"Pre-cab crest collapse on {ch} [{preset}]: "
                        f"DI crest {w['di_crest']} -> pre-cab {w['pre_crest']} dB (-{drop:.1f} dB, input_db={w.get('input_db')})"
                    ),
                }
                crest_collapses.append(entry)
                anomalies.append(entry)

    # Per-channel and per-preset active loudness balance
    by_channel: dict[str, list[dict[str, Any]]] = defaultdict(list)
    by_preset: dict[tuple[str, str], list[dict[str, Any]]] = defaultdict(list)
    for w in active_wins:
        ch = str(w.get("channel", "unknown"))
        preset = str(w.get("preset", "")).strip() or "(unnamed)"
        by_channel[ch].append(w)
        by_preset[(ch, preset)].append(w)

    def summarize_group(rows: list[dict[str, Any]]) -> dict[str, Any]:
        foh_r = [float(r["foh_rms"]) for r in rows if float(r.get("foh_rms", -120.0)) > -90.0]
        iem_r = [float(r["iem_rms"]) for r in rows if float(r.get("iem_rms", -120.0)) > -90.0]
        foh_p = [float(r["foh_pk"]) for r in rows if float(r.get("foh_pk", -120.0)) > -90.0]
        lim_g = [float(r.get("lim_gr", 0.0)) for r in rows]
        c_max = [float(r.get("cpu_max", 0.0)) for r in rows]
        return {
            "active_s": round(sum(float(r.get("dur_ms", 100)) for r in rows) / 1000.0, 1),
            "foh_rms_med": round(statistics.median(foh_r), 1) if foh_r else -120.0,
            "iem_rms_med": round(statistics.median(iem_r), 1) if iem_r else -120.0,
            "foh_pk_max": round(max(foh_p), 1) if foh_p else -120.0,
            "lim_gr_max": round(max(lim_g), 1) if lim_g else 0.0,
            "cpu_p95": round(pct(c_max, 95), 1) if c_max else 0.0,
        }

    channel_summary = {ch: summarize_group(rows) for ch, rows in sorted(by_channel.items())}
    rhythm_ref = channel_summary.get("rhythm", {}).get("foh_rms_med")
    if rhythm_ref is not None and rhythm_ref > -90.0:
        for ch, s in channel_summary.items():
            if s["foh_rms_med"] > -90.0:
                s["vs_rhythm_db"] = round(s["foh_rms_med"] - rhythm_ref, 1)

    preset_summary = [
        {"channel": ch, "preset": preset, **summarize_group(rows)}
        for (ch, preset), rows in sorted(
            by_preset.items(), key=lambda kv: -len(kv[1])
        )
    ]

    # Top-level findings / recommendations
    findings: list[tuple[str, str]] = []
    if xruns > 0:
        findings.append(("FAIL", f"{xruns} audio XRUN(s) occurred (increase buffer size or verify RT scheduling)."))
    if glitches > 0:
        findings.append(("FAIL", f"{glitches} mid-signal zero-gap dropout(s) detected (check USB cable / buffer)."))
    if nans > 0:
        findings.append(("FAIL", f"{nans} NaN recovery event(s) detected in DSP!"))
    if out_clips > 0:
        findings.append(("WARN", f"{out_clips} output sample(s) hit digital full-scale (>= -0.01 dBFS)."))
    if throttled_wins > 0:
        findings.append(("FAIL", f"Thermal/undervolt throttling active during {throttled_wins} window(s)."))
    if cpu_maxes and max(cpu_maxes) >= 75.0:
        findings.append(("FAIL", f"CPU peaked at {max(cpu_maxes):.1f}% of callback budget (p95={pct(cpu_maxes, 95):.1f}%)."))
    elif cpu_maxes and max(cpu_maxes) >= 50.0:
        findings.append(("WARN", f"CPU peaked at {max(cpu_maxes):.1f}% of callback budget (p95={pct(cpu_maxes, 95):.1f}%)."))
    if di_pks:
        max_di = max(di_pks)
        p95_di = pct(di_pks, 95)
        if max_di >= -1.0:
            findings.append(("WARN", f"Hardware DI clipped (max {max_di:.1f} dBFS): lower interface preamp or enable pad."))
        elif p95_di > -3.5:
            findings.append(("WARN", f"DI is running hot (p95 peak {p95_di:.1f} dBFS): trim input_db or interface gain."))
        elif p95_di < -22.0:
            findings.append(("WARN", f"DI is quite soft (p95 peak {p95_di:.1f} dBFS): raise interface gain or input_db."))
    if crest_collapses:
        worst = max(crest_collapses, key=lambda c: c["drop_db"])
        findings.append((
            "WARN",
            f"Acoustic/Clean pre-cab crest collapse detected in {len(crest_collapses)} window(s) "
            f"(worst -{worst['drop_db']:.1f} dB at {fmt_ts(worst['ts_ms'])}): possible internal clipping.",
        ))
    if active_wins and lim_heavy > 0:
        lim_pct = 100.0 * lim_heavy / len(active_wins)
        findings.append((
            "WARN",
            f"Safety limiter hit >2 dB GR in {lim_heavy} window(s) ({lim_pct:.1f}% of playing; max -{max(lim_grs):.1f} dB): lower output_db.",
        ))
    if not findings:
        findings.append(("PASS", "Session looks completely healthy: 0 XRUNs, 0 dropouts, 0 clips, clean gain staging."))

    overall = "PASS"
    if any(sev == "FAIL" for sev, _ in findings):
        overall = "FAIL"
    elif any(sev == "WARN" for sev, _ in findings):
        overall = "WARN"

    return {
        "files": [str(p) for p in paths],
        "overall": overall,
        "parse_errors": parse_errors,
        "session": {
            "start_ms": start_ms,
            "end_ms": end_ms,
            "wall_secs": round(wall_secs, 1),
            "active_secs": round(active_secs, 1),
            "windows": len(windows),
            "active_windows": len(active_wins),
            "events": len(events),
            "audio_device": audio_device,
            "sample_rate": sample_rate,
        },
        "health": {
            "xruns": xruns,
            "glitches": glitches,
            "nan_recoveries": nans,
            "out_clips": out_clips,
            "audio_reconnects": reconnects,
            "cpu_p50": round(pct(cpu_avgs, 50), 1) if cpu_avgs else 0.0,
            "cpu_p95": round(pct(cpu_maxes, 95), 1) if cpu_maxes else 0.0,
            "cpu_max": round(max(cpu_maxes), 1) if cpu_maxes else 0.0,
            "max_temp_c": round(max(temps), 1) if temps else None,
            "throttled_windows": throttled_wins,
        },
        "gain_staging": {
            "di_pk_max": round(max(di_pks), 1) if di_pks else None,
            "di_pk_p95": round(pct(di_pks, 95), 1) if di_pks else None,
            "di_rms_med": round(statistics.median(di_rmss), 1) if di_rmss else None,
            "lim_gr_max": round(max(lim_grs), 1) if lim_grs else 0.0,
            "lim_engaged_pct": round(100.0 * lim_engaged / len(active_wins), 1) if active_wins else 0.0,
            "comp_gr_p95": round(pct(comp_grs, 95), 1) if comp_grs else 0.0,
            "comp_gr_max": round(max(comp_grs), 1) if comp_grs else 0.0,
            "chug_gr_p95": round(pct(chug_grs, 95), 1) if chug_grs else 0.0,
            "chug_gr_max": round(max(chug_grs), 1) if chug_grs else 0.0,
            "crest_collapse_windows": len(crest_collapses),
        },
        "channels": channel_summary,
        "presets": preset_summary,
        "findings": [{"severity": sev, "message": msg} for sev, msg in findings],
        "anomalies": anomalies,
        "events": events,
    }


def print_report(rep: dict[str, Any], show_all: bool = False) -> None:
    s = rep["session"]
    h = rep["health"]
    g = rep["gain_staging"]

    print("=" * 86)
    print(f"  OBSIDIAN-7 TELEMETRY SESSION REPORT  [{rep['overall']}]")
    print("=" * 86)
    print(f"  Log file(s):  {', '.join(rep['files'])}")
    if s["start_ms"]:
        print(
            f"  Time range:   {fmt_ts(s['start_ms'])} -> {fmt_ts(s['end_ms'])} "
            f"(wall {fmt_dur(s['wall_secs'])} | active playing {fmt_dur(s['active_secs'])})"
        )
    sr_str = f" @ {s['sample_rate']} Hz" if s.get("sample_rate") else ""
    print(f"  Audio device: {s['audio_device']}{sr_str}")
    print(
        f"  Records:      {s['windows']} windows ({s['active_windows']} active) | "
        f"{s['events']} events"
        + (f" | {rep['parse_errors']} parse errors" if rep["parse_errors"] else "")
    )
    print("-" * 86)
    print("  FINDINGS:")
    for f in rep["findings"]:
        print(f"    [{f['severity']:<4}] {f['message']}")

    print("-" * 86)
    temp_str = f"{h['max_temp_c']:.1f}°C" if h["max_temp_c"] is not None else "n/a"
    print(
        f"  RT HEALTH:    XRUNs={h['xruns']} | Dropouts={h['glitches']} | NaNs={h['nan_recoveries']} | "
        f"Reconnects={h['audio_reconnects']} | OutClips={h['out_clips']}"
    )
    print(
        f"  CPU & TEMP:   p50={h['cpu_p50']:.1f}% | p95={h['cpu_p95']:.1f}% | max={h['cpu_max']:.1f}% | "
        f"MaxTemp={temp_str} | Throttled={h['throttled_windows']}w"
    )
    if g["di_pk_max"] is not None:
        print(
            f"  GAIN STAGING: DI max={g['di_pk_max']:+.1f} dBFS (p95={g['di_pk_p95']:+.1f}, "
            f"med RMS={g['di_rms_med']:+.1f}) | Lim max=-{g['lim_gr_max']:.1f} dB ({g['lim_engaged_pct']:.1f}% active)"
        )
        print(
            f"  DYNAMICS GR:  Comp p95=-{g['comp_gr_p95']:.1f} / max=-{g['comp_gr_max']:.1f} dB | "
            f"Chug p95=-{g['chug_gr_p95']:.1f} / max=-{g['chug_gr_max']:.1f} dB | "
            f"Clean/Ac crest collapses={g['crest_collapse_windows']}"
        )

    if rep["channels"]:
        print("-" * 86)
        print("  LIVE CHANNEL BALANCE (active playing):")
        print(
            f"  {'CHANNEL':<10} {'TIME':>7} {'FOH RMS':>9} {'IEM RMS':>9} {'FOH PK':>8} "
            f"{'vs RHY':>8} {'LIM MAX':>8} {'CPU p95':>8}"
        )
        for ch, row in rep["channels"].items():
            vs_r = f"{row['vs_rhythm_db']:+.1f} dB" if "vs_rhythm_db" in row else "   --"
            print(
                f"  {ch:<10} {fmt_dur(row['active_s']):>7} {row['foh_rms_med']:>+8.1f}  "
                f"{row['iem_rms_med']:>+8.1f}  {row['foh_pk_max']:>+7.1f}  "
                f"{vs_r:>8} {row['lim_gr_max']:>7.1f}  {row['cpu_p95']:>6.1f}%"
            )

    if rep["presets"]:
        print("-" * 86)
        print("  BY PRESET:")
        for row in rep["presets"][:12]:
            print(
                f"  {row['channel']:<9} {row['preset']:<24} {fmt_dur(row['active_s']):>7} | "
                f"FOH {row['foh_rms_med']:>+5.1f} dB (pk {row['foh_pk_max']:>+5.1f}) | lim -{row['lim_gr_max']:.1f} dB"
            )

    anomalies = rep["anomalies"]
    if anomalies:
        print("-" * 86)
        limit = len(anomalies) if show_all else min(15, len(anomalies))
        print(f"  ANOMALIES ({len(anomalies)} total, showing {limit}):")
        for a in anomalies[:limit]:
            print(f"    {fmt_ts(a['ts_ms'])} [{a['severity']:<4}] {a['msg']}")
        if len(anomalies) > limit:
            print(f"    ... {len(anomalies) - limit} more (pass --all-anomalies to show all)")

    print("=" * 86)


def main() -> int:
    ap = argparse.ArgumentParser(description="Analyze Obsidian-7 JSONL telemetry logs.")
    ap.add_argument("files", nargs="*", help="Telemetry JSONL file(s); defaults to newest log.")
    ap.add_argument("--json", action="store_true", help="Emit JSON report instead of table.")
    ap.add_argument("--all-anomalies", action="store_true", help="Print every flagged anomaly.")
    args = ap.parse_args()

    if args.files:
        paths = [Path(f) for f in args.files]
    else:
        latest = find_latest_log()
        if latest is None:
            searched = ", ".join(str(d) for d in default_log_dirs())
            print(f"No telemetry*.jsonl files found (searched: {searched})", file=sys.stderr)
            return 1
        paths = [latest]

    missing = [p for p in paths if not p.is_file()]
    if missing:
        print(f"File(s) not found: {', '.join(str(p) for p in missing)}", file=sys.stderr)
        return 1

    rep = analyze_files(paths)
    if args.json:
        print(json.dumps(rep, indent=2))
    else:
        print_report(rep, show_all=args.all_anomalies)
    return 0 if rep["overall"] != "FAIL" else 2


if __name__ == "__main__":
    raise SystemExit(main())
