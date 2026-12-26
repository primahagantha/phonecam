"""Evaluate anonymous, non-overlapping gesture episodes from a local CSV."""
import argparse
import csv
import json
import math
from collections import Counter, defaultdict
from pathlib import Path

CORE = ("open_palm", "peace_v", "shaka_call")
ALL = CORE + ("index_point", "pinch_ok", "thumbs_up")
FIELDS = "backend mode profile episode expected duration_ms events".split()


def divide(a, b):
    return a / b if b else None


def summarize(rows):
    matrix = defaultdict(Counter)
    latencies = []
    total = hits = exact = extra = negatives = false_events = emitted = 0
    for expected, duration, events in rows:
        first = events[0][0] if events else "none"
        matrix[expected][first] += 1
        emitted += len(events)
        if expected == "none":
            negatives += duration
            false_events += len(events)
            continue
        total += 1
        extra += max(0, len(events) - 1)
        if first == expected:
            hits += 1
            exact += int(len(events) == 1)
            latencies.append(events[0][1])
    latencies.sort()
    return {
        "positive_episodes": total,
        "first_action_matrix": matrix,
        "precision": divide(hits, emitted),
        "recall": divide(hits, total),
        "exactly_once_rate": divide(exact, total),
        "extra_actions_on_positives": extra,
        "correct_first_action_p95_ms": latencies[math.ceil(0.95 * hits) - 1] if hits else None,
        "negative_hours": negatives / 3600000,
        "false_actions_per_hour": divide(false_events * 3600000, negatives),
        "zero_event_poisson_upper95_per_hour": (
            divide(-math.log(0.05) * 3600000, negatives) if false_events == 0 else None
        ),
    }


def evaluate(rows):
    groups = defaultdict(list)
    seen = set()
    for line, row in enumerate(rows, 2):
        try:
            if set(row) != set(FIELDS) or None in row.values():
                raise ValueError
            backend, mode, profile, episode, expected, duration, events = (row[k].strip() for k in FIELDS)
            if backend not in ("landmarks", "silhouette") or profile not in ("default", "personal"):
                raise ValueError
            allowed = {"core_three": CORE, "all_six": ALL}[mode]
            key = (backend, mode, profile)
            if not episode or (key, episode) in seen or expected not in (*allowed, "none"):
                raise ValueError
            seen.add((key, episode))
            duration = int(duration)
            if duration <= 0:
                raise ValueError
            actions = []
            for token in events.split():
                pose, time = token.split("@")
                time = int(time)
                if pose not in allowed or not 0 <= time <= duration or (actions and time < actions[-1][1]):
                    raise ValueError
                actions.append((pose, time))
            groups[key].append((expected, duration, actions))
        except (KeyError, ValueError) as exc:
            raise ValueError(f"Invalid or duplicate episode on row {line}") from exc
    if not groups:
        raise ValueError("No observations")
    return {"/".join(key): summarize(batch) for key, batch in groups.items()}


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("csv_path", type=Path)
    args = parser.parse_args()
    try:
        with args.csv_path.open(encoding="utf-8-sig", newline="") as stream:
            print(json.dumps(evaluate(csv.DictReader(stream)), indent=2, allow_nan=False))
    except (OSError, ValueError, csv.Error) as error:
        parser.error(str(error))
