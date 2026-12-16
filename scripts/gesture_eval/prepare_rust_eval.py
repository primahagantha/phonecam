"""Prepare raw BGRA buffers for the standalone Rust baseline GestureDetector evaluator."""

import argparse
import json
from pathlib import Path

import cv2
import numpy as np

DEFAULT_DATA = (
    r"C:\Users\Prima\.gemini\antigravity\brain\7811c813-472c-4f0b-81db-47ca7fcfb20d"
    r"\scratch\gesture_eval_data\dataset"
)


def fit_mailbox(w: int, h: int, max_w: int = 320, max_h: int = 180):
    if w >= h:
        if w * max_h >= h * max_w:
            dw = min(max_w, w)
            dh = max(1, min(max_h, (h * dw) // w))
        else:
            dh = min(max_h, h)
            dw = max(1, min(max_w, (w * dh) // h))
    else:
        if h * max_h >= w * max_w:
            dh = min(max_w, h)
            dw = max(1, min(max_h, (w * dh) // h))
        else:
            dw = min(max_h, w)
            dh = max(1, min(max_w, (h * dw) // w))
    return int(dw), int(dh)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--data", default=DEFAULT_DATA)
    args = parser.parse_args()

    data_dir = Path(args.data)
    with open(data_dir / "manifest.json", encoding="utf-8") as f:
        records = json.load(f)["records"]

    bgra_dir = data_dir.parent / "bgra_mailbox"
    bgra_dir.mkdir(parents=True, exist_ok=True)

    out_items = []
    for rec in records:
        img = cv2.imread(str(data_dir / rec["path"]))  # BGR
        if img is None:
            continue
        ih, iw = img.shape[:2]
        dw, dh = fit_mailbox(iw, ih, 320, 180)
        resized = cv2.resize(img, (dw, dh), interpolation=cv2.INTER_AREA)
        bgra = cv2.cvtColor(resized, cv2.COLOR_BGR2BGRA)
        bgra[:, :, 3] = 255
        bpath = bgra_dir / f"{rec['id']}.bgra"
        with open(bpath, "wb") as bf:
            bf.write(bgra.tobytes())
        out_items.append(
            {
                "id": rec["id"],
                "label": rec["label"],
                "subtype": rec["subtype"],
                "split": rec["split"],
                "width": dw,
                "height": dh,
                "bgra_path": str(bpath),
            }
        )

    manifest_out = data_dir.parent / "rust_eval_manifest.json"
    with open(manifest_out, "w", encoding="utf-8") as f:
        json.dump(out_items, f, indent=2)
    print(f"Prepared {len(out_items)} BGRA frames -> {manifest_out}")


if __name__ == "__main__":
    main()
