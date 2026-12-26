"""Offline lab ledger. Use --init DIR, then DIR to inspect actual measurements."""
import argparse
import csv
from contextlib import redirect_stdout
import itertools
import math
from pathlib import Path

FIELDS = "backend link profile run machine phone host status reason optical_ms fps_unique cpu_percent rss_mb startup_ms av_skew_ms soak_min reconnects writer_crash new_reader".split()
SETUP = "participant keyboard completed seconds blocked_at".split()


def plan():
    for backend, link in itertools.product(("MF", "DS"), ("USB", "LAN")):
        for profile, count in [("1080p30", 3), ("1080p60", 1), ("2160p30", 1)]:
            for n in range(1, count+1):
                yield backend, link, profile, str(n)


def init(folder):
    folder.mkdir(parents=True, exist_ok=True)
    for file, fields, rows in [("calls", FIELDS, plan()), ("setup", SETUP, [(f"P{i}",) for i in range(1,9)])]:
        with (folder / (file+".csv")).open("x", newline="", encoding="utf-8") as f:
            writer = csv.writer(f)
            writer.writerow(fields)
            writer.writerows(rows)


def percentiles(values):
    samples = sorted(float(v) for v in values.split())
    if not samples or any(not math.isfinite(v) or v < 0 for v in samples):
        raise ValueError("invalid optical latency")
    return [samples[math.ceil(len(samples)*p/100)-1] for p in (50,95,99)]


def inspect(folder):
    """Check evidence coverage. Completion does not imply acceptable performance."""
    missing = set(plan())
    incomplete = 0
    with (folder / "calls.csv").open(encoding="utf-8-sig") as file:
        for row in csv.DictReader(file):
            key = tuple(row[k] for k in FIELDS[:4])
            if key not in missing:
                raise ValueError(f"duplicate or unknown run {key}")
            missing.remove(key)
            if row["status"] == "skip" and (row["reason"] or "").strip():
                print(*key, "SKIP", row["reason"])
                incomplete += 1
                continue
            if row["status"] != "measured" or not all((row[k] or "").strip() for k in FIELDS if k != "reason"):
                incomplete += 1
                continue
            for k in FIELDS[10:17]:
                value = float(row[k])
                if not math.isfinite(value) or (value < 0 and k != "av_skew_ms"):
                    raise ValueError(k)
            if float(row["cpu_percent"]) > 100 or float(row["rss_mb"]) <= 0:
                raise ValueError("expected normalized CPU and positive resident memory")
            if row["writer_crash"] not in ("pass", "fail") or row["new_reader"] not in ("pass", "fail"):
                raise ValueError("recovery fields must be pass or fail")
            p50, p95, p99 = percentiles(row["optical_ms"])
            sample_count = len(row["optical_ms"].split())
            if sample_count < 100:
                incomplete += 1
                print(*key, "INSUFFICIENT optical samples", sample_count, "of 100")
                continue
            print(*key, "host", row["host"], "machine", row["machine"], "phone", row["phone"],
                  "optical samples", sample_count, "p50/p95/p99 ms", p50, p95, p99,
                  "unique fps", row["fps_unique"], "CPU %", row["cpu_percent"], "RSS MB", row["rss_mb"],
                  "startup ms", row["startup_ms"], "A/V skew ms", row["av_skew_ms"],
                  "soak min", row["soak_min"], "reconnects", row["reconnects"],
                  "writer crash", row["writer_crash"], "new reader", row["new_reader"])
            if int(row["reconnects"]) < 10 or float(row["soak_min"]) < 60 or any(
                    row[k] != "pass" for k in ("writer_crash", "new_reader")):
                incomplete += 1
    with (folder / "setup.csv").open(encoding="utf-8-sig") as file:
        users = set()
        completed = 0
        keyboard = 0
        seen = set()
        for row in csv.DictReader(file):
            participant = row["participant"]
            if participant in seen or participant not in {f"P{i}" for i in range(1, 9)}:
                raise ValueError(f"duplicate or unknown participant {participant}")
            seen.add(participant)
            if not all((row[k] or "").strip() for k in SETUP[:4]):
                continue
            if any(row[k] not in ("yes", "no") for k in ("keyboard", "completed")):
                raise ValueError("keyboard and completed must be yes or no")
            seconds = float(row["seconds"])
            if not math.isfinite(seconds) or seconds <= 0:
                raise ValueError("invalid setup duration")
            if row["completed"] == "no" and not (row["blocked_at"] or "").strip():
                continue
            users.add(participant)
            completed += row["completed"] == "yes"
            keyboard += row["keyboard"] == "yes"
            print(participant, "keyboard", row["keyboard"], "completed", row["completed"],
                  "seconds", seconds, "blocked at", row["blocked_at"] or "-")
    print("Setup completions", completed, "of", len(users), "keyboard participants", keyboard)
    print("Outstanding runs", len(missing)+incomplete, "setup records", len(users))
    return not missing and not incomplete and len(users) >= 8


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("folder", type=Path)
    parser.add_argument("--init", action="store_true")
    parser.add_argument("--report", type=Path, help="Write a new local text report without overwriting an existing one")
    args = parser.parse_args()
    if args.init and args.report:
        parser.error("collect measurements before requesting a report")
    if args.init:
        init(args.folder)
    else:
        try:
            if args.report:
                with args.report.open("x", encoding="utf-8") as output, redirect_stdout(output):
                    print("CamWisp call lab. Evidence coverage only. No performance certification.")
                    complete = inspect(args.folder)
                    print("Evidence complete" if complete else "Evidence incomplete")
            else:
                complete = inspect(args.folder)
            if not complete:
                raise SystemExit(1)
        except (ValueError, KeyError, OSError, csv.Error) as error:
            parser.error(str(error))
