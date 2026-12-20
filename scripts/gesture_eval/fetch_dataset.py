"""Fetch a balanced, verified real-image evaluation & training corpus for PhoneCam gesture CV.

Sources (all permissive / public research datasets via HuggingFace datasets-server):
- Jayabalambika/hagrid-classification-512p-dataset (HaGRID 512p real webcam scenes)
- nielsr/CelebA-faces (real human face portraits as no-hand hard negatives)

Outputs verified RGB PNG/JPEG images + manifest.json + raw 320x180 BGRA frames for Rust eval.
"""

import argparse
import concurrent.futures
import io
import json
import os
import random
import tempfile
import time
from pathlib import Path

import cv2
import numpy as np
import requests
from PIL import Image

DEFAULT_OUT = os.path.join(
    os.environ.get(
        "PHONECAM_GESTURE_DATA_DIR",
        os.path.join(tempfile.gettempdir(), "phonecam-gesture-eval"),
    ),
    "dataset",
)

# Verified label-id -> offset pairs in Jayabalambika/hagrid-classification-512p-dataset (sorted by label 0..17)
HAGRID_FETCH_PLAN = [
    # (target_class, hagrid_label_id, hagrid_name, offsets, count)
    ("open_palm", 8, "palm", [228000, 238000], 25),
    ("open_palm", 12, "stop", [355000, 362000], 15),
    ("peace_v", 9, "peace", [275000, 283000], 40),
    ("shaka_call", 0, "call", [2000, 12000], 40),
    ("index_point", 7, "one", [200000, 208000], 40),
    ("pinch_ok", 6, "ok", [175000, 183000], 40),
    ("thumbs_up", 4, "like", [120000, 128000], 40),
    # Hard negatives: non-target real hand gestures
    ("none", 2, "fist", [65000, 72000], 20),
    ("none", 1, "dislike", [35000, 42000], 15),
    ("none", 5, "mute", [148000, 155000], 15),
    ("none", 11, "rock", [325000, 332000], 15),
    ("none", 3, "four", [95000, 102000], 15),
    ("none", 14, "three", [400000, 407000], 15),
]


def get_json_retry(url: str, retries: int = 5) -> dict:
    for attempt in range(retries):
        try:
            r = requests.get(url, timeout=20)
            if r.status_code == 200:
                return r.json()
            time.sleep(1.5 * (attempt + 1))
        except Exception:
            time.sleep(1.5 * (attempt + 1))
    raise RuntimeError(f"Failed to fetch {url}")


def download_and_verify_image(args):
    idx, url, out_path, meta = args
    if out_path.exists() and out_path.stat().st_size > 1000:
        try:
            with Image.open(out_path) as im:
                im.verify()
            return meta
        except Exception:
            pass

    for attempt in range(3):
        try:
            r = requests.get(url, timeout=20)
            if r.status_code != 200:
                time.sleep(1.0 * (attempt + 1))
                continue
            im = Image.open(io.BytesIO(r.content)).convert("RGB")
            w, h = im.size
            if w < 64 or h < 64:
                return None
            out_path.parent.mkdir(parents=True, exist_ok=True)
            im.save(out_path, format="JPEG", quality=92)
            meta["width"] = w
            meta["height"] = h
            return meta
        except Exception:
            time.sleep(0.8 * (attempt + 1))
    return None


def build_synthetic_hard_negatives(out_dir: Path, rng: random.Random) -> list:
    """Create realistic webcam-sized (320x180) hard negatives: skin walls, empty forearm, hand near chin."""
    items = []
    neg_dir = out_dir / "images" / "none_synth"
    neg_dir.mkdir(parents=True, exist_ok=True)

    for i in range(20):
        img = np.zeros((360, 640, 3), dtype=np.uint8)
        kind = i % 4
        if kind == 0:
            # Beige/warm skin-colored wall + shadow gradient
            base = np.array([210 - (i % 5) * 15, 165 - (i % 5) * 12, 130 - (i % 5) * 10], dtype=np.float32)
            grad = np.linspace(0.78, 1.12, 640)[None, :, None]
            img[:] = np.clip(base * grad, 0, 255).astype(np.uint8)
            cv2.rectangle(img, (200, 60), (430, 310), (195, 148, 115), -1)
        elif kind == 1:
            # Wood door / warm office clutter
            img[:] = (60, 70, 85)
            for k in range(3):
                x0 = 60 + k * 190
                cv2.rectangle(img, (x0, 20), (x0 + 130, 340), (185 - k * 15, 135 - k * 10, 95 - k * 8), -1)
        elif kind == 2:
            # Bare face + neck (centered portrait, no hand)
            img[:] = (55, 65, 80)
            cv2.ellipse(img, (320, 120), (54, 72), 0, 0, 360, (205, 150, 118), -1)
            cv2.rectangle(img, (295, 180), (345, 290), (195, 142, 110), -1)
            cv2.ellipse(img, (298, 112), (10, 6), 0, 0, 360, (90, 65, 50), -1)
            cv2.ellipse(img, (342, 112), (10, 6), 0, 0, 360, (90, 65, 50), -1)
        else:
            # Empty forearm / wrist entering from bottom-left without extended gesture
            img[:] = (45, 52, 62)
            cv2.line(img, (40, 359), (180, 210), (200, 148, 115), 42)
            cv2.circle(img, (185, 205), 26, (200, 148, 115), -1)

        # Add mild webcam noise
        noise = rng.randint(2, 6)
        n_arr = np.random.default_rng(1000 + i).integers(-noise, noise + 1, size=img.shape, dtype=np.int16)
        img = np.clip(img.astype(np.int16) + n_arr, 0, 255).astype(np.uint8)

        fname = f"synth_neg_{i:02d}.jpg"
        fpath = neg_dir / fname
        cv2.imwrite(str(fpath), img[:, :, ::-1])  # RGB -> BGR for cv2
        items.append(
            {
                "id": f"synth_neg_{i:02d}",
                "path": str(fpath.relative_to(out_dir)),
                "label": "none",
                "subtype": ["beige_wall", "wood_clutter", "bare_face", "empty_forearm"][kind],
                "source": "synthetic_hard_neg",
                "width": 640,
                "height": 360,
                "split": "train" if i % 2 == 0 else "test",
            }
        )
    return items


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--out", default=DEFAULT_OUT)
    parser.add_argument("--seed", type=int, default=42)
    args = parser.parse_args()

    out_dir = Path(args.out)
    out_dir.mkdir(parents=True, exist_ok=True)
    rng = random.Random(args.seed)

    tasks = []
    for target_cls, lbl_id, hagrid_name, offsets, count in HAGRID_FETCH_PLAN:
        candidates = []
        for off in offsets:
            url = (
                "https://datasets-server.huggingface.co/rows"
                f"?dataset=Jayabalambika/hagrid-classification-512p-dataset"
                f"&config=default&split=train&offset={off}&length=100"
            )
            j = get_json_retry(url)
            for r in j.get("rows", []):
                row = r["row"]
                if row.get("label") == lbl_id:
                    candidates.append((r["row_idx"], row["image"]["src"]))
            time.sleep(0.3)

        rng.shuffle(candidates)
        picked = candidates[:count]
        print(f"Queued {len(picked):2d} samples for {target_cls} ({hagrid_name}, label={lbl_id})")
        for k, (row_idx, img_url) in enumerate(picked):
            sid = f"{target_cls}_{hagrid_name}_{row_idx}"
            rel = Path("images") / f"{target_cls}_{hagrid_name}" / f"{sid}.jpg"
            meta = {
                "id": sid,
                "path": str(rel).replace("\\", "/"),
                "label": target_cls,
                "subtype": hagrid_name,
                "source": "hagrid_512p",
                "row_idx": row_idx,
            }
            tasks.append((len(tasks), img_url, out_dir / rel, meta))

    # Fetch 35 real human faces from CelebA-faces as face-only hard negatives
    celeba = get_json_retry(
        "https://datasets-server.huggingface.co/rows"
        "?dataset=nielsr/CelebA-faces&config=default&split=train&offset=0&length=100"
    )
    celeba_rows = celeba.get("rows", [])
    rng.shuffle(celeba_rows)
    for r in celeba_rows[:35]:
        row_idx = r["row_idx"]
        img_url = r["row"]["image"]["src"]
        sid = f"none_celeba_{row_idx}"
        rel = Path("images") / "none_celeba" / f"{sid}.jpg"
        meta = {
            "id": sid,
            "path": str(rel).replace("\\", "/"),
            "label": "none",
            "subtype": "celeba_face_only",
            "source": "celeba_faces",
            "row_idx": row_idx,
        }
        tasks.append((len(tasks), img_url, out_dir / rel, meta))

    print(f"Downloading {len(tasks)} real images with 8 threads...")
    records = []
    with concurrent.futures.ThreadPoolExecutor(max_workers=8) as ex:
        for res in ex.map(download_and_verify_image, tasks):
            if res is not None:
                records.append(res)

    # Deterministic stratified 50/50 train/test split per (label, subtype)
    by_group = {}
    for rec in records:
        by_group.setdefault((rec["label"], rec["subtype"]), []).append(rec)
    for key, grp in by_group.items():
        grp.sort(key=lambda x: x["id"])
        for idx, rec in enumerate(grp):
            rec["split"] = "train" if idx % 2 == 0 else "test"

    records.extend(build_synthetic_hard_negatives(out_dir, rng))

    # Summary counts
    counts = {}
    for rec in records:
        counts[(rec["label"], rec["split"])] = counts.get((rec["label"], rec["split"]), 0) + 1
    print("\nDataset summary:")
    for (lbl, spl), cnt in sorted(counts.items()):
        print(f"  {lbl:12s} {spl:5s}: {cnt}")
    print(f"Total verified images: {len(records)}")

    manifest_path = out_dir / "manifest.json"
    with open(manifest_path, "w", encoding="utf-8") as f:
        json.dump({"records": records}, f, indent=2)
    print(f"Saved manifest to {manifest_path}")


if __name__ == "__main__":
    main()
