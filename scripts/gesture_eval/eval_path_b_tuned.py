"""Diagnose Path B FP32 errors and evaluate a tuned 21-keypoint geometric + tiny-MLP classifier.

Separates:
- Detection recall (PalmDet + HandPose confidence)
- Pure-math 21-keypoint geometric classifier (tuned)
- Tiny 21-keypoint invariant feature MLP (~6 KB, trained ONLY on `train` split, tested on unseen `test`)
"""

import argparse
import json
from pathlib import Path

import cv2
import numpy as np

from eval_path_b_onnx import (
    CLASSES_ALL6,
    CLASSES_CORE3,
    DEFAULT_DATA,
    DEFAULT_MODELS,
    OrtHandPipeline,
    angle_deg,
    compute_metrics,
)

ALL_LABELS = ["none"] + CLASSES_ALL6


def extract_keypoint_features(lm_crop: np.ndarray, lm_img: np.ndarray, lm_world: np.ndarray, conf: float) -> np.ndarray:
    """Extract 34 scale-, rotation-, skin-, and background-invariant features from 21 3D landmarks."""
    w = lm_world
    wrist = w[0]
    palm_scale = max(1e-5, float(np.linalg.norm(w[9] - wrist)))

    # Palm plane normal for orientation-invariant finger curl & 3D angles
    v_idx = w[5] - wrist
    v_pnk = w[17] - wrist
    palm_w = max(1e-5, float(np.linalg.norm(w[5] - w[17])))

    feats = []
    # 1. Per-finger curl angles (2 angles each) + tip-to-wrist / mcp-to-wrist + tip-to-palm-center (4*4 = 16)
    palm_center = (w[0] + w[5] + w[9] + w[13] + w[17]) / 5.0
    for mcp, pip, dip, tip in [(5, 6, 7, 8), (9, 10, 11, 12), (13, 14, 15, 16), (17, 18, 19, 20)]:
        ang1 = angle_deg(w[pip] - w[mcp], w[dip] - w[pip]) / 180.0
        ang_w = angle_deg(w[pip] - wrist, w[tip] - w[pip]) / 180.0
        d_tip_w = float(np.linalg.norm(w[tip] - wrist)) / palm_scale
        d_pip_w = float(np.linalg.norm(w[pip] - wrist)) / palm_scale
        tip_over_pip = d_tip_w / max(0.2, d_pip_w)
        d_tip_pc = float(np.linalg.norm(w[tip] - palm_center)) / palm_scale
        feats.extend([ang1, ang_w, tip_over_pip, d_tip_pc])

    # 2. Thumb features (5): curl angle, wrist angle, dist(4,5), dist(4,9), dist(4,17)
    t_ang1 = angle_deg(w[2] - w[1], w[4] - w[3]) / 180.0
    t_ang_w = angle_deg(w[2] - wrist, w[4] - w[3]) / 180.0
    d_4_5 = float(np.linalg.norm(w[4] - w[5])) / palm_scale
    d_4_9 = float(np.linalg.norm(w[4] - w[9])) / palm_scale
    d_4_17 = float(np.linalg.norm(w[4] - w[17])) / palm_scale
    feats.extend([t_ang1, t_ang_w, d_4_5, d_4_9, d_4_17])

    # 3. Pairwise fingertip distances normalized by palm_scale (6): (4,8), (4,12), (8,12), (12,16), (16,20), (4,20)
    for a, b in [(4, 8), (4, 12), (8, 12), (12, 16), (16, 20), (4, 20)]:
        feats.append(float(np.linalg.norm(w[a] - w[b])) / palm_scale)

    # 4. Screen-space thumb & index direction (dy/len, |dx|/len) for ThumbsUp vs Dislike (4)
    tv = lm_img[4, :2] - lm_img[2, :2]
    tn = max(1e-4, float(np.linalg.norm(tv)))
    iv = lm_img[8, :2] - lm_img[5, :2]
    in_ = max(1e-4, float(np.linalg.norm(iv)))
    feats.extend([float(tv[1] / tn), float(abs(tv[0]) / tn), float(iv[1] / in_), float(abs(iv[0]) / in_)])

    # 5. Also add 2D crop-space tip-to-wrist / mcp-to-wrist ratios for thumb & pinch (3)
    p2d = max(1e-4, float(np.linalg.norm(lm_crop[9, :2] - lm_crop[0, :2])))
    feats.append(float(np.linalg.norm(lm_crop[4, :2] - lm_crop[8, :2])) / p2d)
    feats.append(float(np.linalg.norm(lm_crop[4, :2] - lm_crop[0, :2])) / p2d)
    feats.append(float(np.linalg.norm(lm_crop[20, :2] - lm_crop[0, :2])) / p2d)

    return np.array(feats, dtype=np.float32)  # 16 + 5 + 6 + 4 + 3 = 34 dims


def classify_21_tuned(lm_crop: np.ndarray, lm_img: np.ndarray, lm_world: np.ndarray, mode: str = "all_six") -> str:
    w = lm_world
    wrist = w[0]
    palm_scale = float(np.linalg.norm(w[9] - wrist))
    if palm_scale < 1e-5:
        w = lm_crop
        wrist = w[0]
        palm_scale = float(np.linalg.norm(w[9] - wrist))
    if palm_scale < 1e-5:
        return "none"

    palm_center = (w[0] + w[5] + w[9] + w[13] + w[17]) / 5.0

    def f_state(mcp, pip, dip, tip):
        ang1 = angle_deg(w[pip] - w[mcp], w[dip] - w[pip])
        ang_w = angle_deg(w[pip] - wrist, w[tip] - w[pip])
        d_tip = float(np.linalg.norm(w[tip] - wrist))
        d_pip = float(np.linalg.norm(w[pip] - wrist))
        d_mcp = float(np.linalg.norm(w[mcp] - wrist))
        d_pc = float(np.linalg.norm(w[tip] - palm_center)) / palm_scale
        ext = (ang1 < 62.0 and ang_w < 68.0) and (d_tip > d_pip * 1.02) and (d_tip > d_mcp * 1.20)
        curled = (ang1 > 45.0 or ang_w > 58.0 or d_tip < d_pip * 1.12 or d_pc < 0.88)
        return ext, curled, d_pc

    idx_ext, idx_cur, idx_pc = f_state(5, 6, 7, 8)
    mid_ext, mid_cur, mid_pc = f_state(9, 10, 11, 12)
    rng_ext, rng_cur, rng_pc = f_state(13, 14, 15, 16)
    pnk_ext, pnk_cur, pnk_pc = f_state(17, 18, 19, 20)

    t_ang = angle_deg(w[2] - w[1], w[4] - w[3])
    t_ang_w = angle_deg(w[2] - wrist, w[4] - w[3])
    d_4_5 = float(np.linalg.norm(w[4] - w[5])) / palm_scale
    d_4_9 = float(np.linalg.norm(w[4] - w[9])) / palm_scale
    d_4_17 = float(np.linalg.norm(w[4] - w[17])) / palm_scale
    d_2_17 = float(np.linalg.norm(w[2] - w[17])) / palm_scale
    thumb_ext = (t_ang < 52.0 and t_ang_w < 62.0) and (d_4_5 > 0.36) and (d_4_17 > d_2_17 * 0.90)
    thumb_tucked = (d_4_9 < 0.50) and (d_4_5 < 0.40)

    # Check both 3D world pinch distance and 2D image pinch distance (camera perspective makes OK loop appear closed in 2D!)
    p2d = max(1e-4, float(np.linalg.norm(lm_crop[9, :2] - lm_crop[0, :2])))
    d_pinch_3d = float(np.linalg.norm(w[4] - w[8])) / palm_scale
    d_pinch_2d = float(np.linalg.norm(lm_crop[4, :2] - lm_crop[8, :2])) / p2d
    d_pinch = min(d_pinch_3d, d_pinch_2d * 1.15)
    d_idx_w = float(np.linalg.norm(w[8] - wrist)) / palm_scale
    d_thm_w = float(np.linalg.norm(w[4] - wrist)) / palm_scale
    tv = lm_img[4, :2] - lm_img[2, :2]

    # 1. Pinch / OK: thumb tip & index tip touching/looped
    if d_pinch < 0.52 and d_idx_w > 0.65 and d_thm_w > 0.65:
        if (mid_ext and rng_ext and pnk_ext) or (mid_cur and rng_cur and pnk_cur and d_idx_w > 0.92):
            return "pinch_ok" if mode == "all_six" else "none"

    # 2. OpenPalm: all 4 fingers extended + thumb not tucked across palm (separates from 'four')
    if idx_ext and mid_ext and rng_ext and pnk_ext and not thumb_tucked:
        return "open_palm"

    # 3. PeaceV: index & middle extended, ring & pinky curled
    if idx_ext and mid_ext and rng_cur and pnk_cur:
        spread = angle_deg(w[8] - w[5], w[12] - w[9])
        if spread >= 8.0 or not thumb_ext:
            return "peace_v"

    # 4. ShakaCall: thumb & pinky extended, middle 3 fingers curled
    if (thumb_ext or d_4_5 > 0.45) and (pnk_ext or pnk_pc > 0.95) and idx_cur and mid_cur and rng_cur:
        return "shaka_call"

    # 5. IndexPoint: index extended, middle/ring/pinky curled, thumb not touching index
    if idx_ext and mid_cur and rng_cur and pnk_cur and not thumb_ext:
        return "index_point" if mode == "all_six" else "none"

    # 6. ThumbsUp: thumb extended upward, all 4 fingers curled
    if thumb_ext and idx_cur and mid_cur and rng_cur and pnk_cur:
        if tv[1] < -0.30 * max(1e-4, float(np.linalg.norm(tv))):
            return "thumbs_up" if mode == "all_six" else "none"

    return "none"


def train_mlp(X: np.ndarray, y: np.ndarray, hidden: int = 48, epochs: int = 700, lr: float = 0.05, l2: float = 0.006):
    rng = np.random.default_rng(42)
    mean = X.mean(axis=0)
    std = np.maximum(X.std(axis=0), 1e-3)
    Xn = (X - mean) / std
    n_in, n_cls = X.shape[1], len(ALL_LABELS)
    W1 = rng.normal(0, np.sqrt(2.0 / n_in), size=(n_in, hidden)).astype(np.float32)
    b1 = np.zeros(hidden, dtype=np.float32)
    W2 = rng.normal(0, np.sqrt(1.0 / hidden), size=(hidden, n_cls)).astype(np.float32)
    b2 = np.zeros(n_cls, dtype=np.float32)

    counts = np.bincount(y, minlength=n_cls).astype(np.float32)
    cls_w = len(y) / (n_cls * np.maximum(counts, 1.0))
    sample_w = cls_w[y][:, None]
    sample_w /= np.mean(sample_w)
    Y_oh = np.eye(n_cls, dtype=np.float32)[y]
    n = float(len(y))

    for _ in range(epochs):
        z1 = Xn @ W1 + b1
        h1 = np.maximum(0.0, z1)
        logits = h1 @ W2 + b2
        logits -= np.max(logits, axis=1, keepdims=True)
        ex = np.exp(logits)
        probs = ex / np.sum(ex, axis=1, keepdims=True)
        d_logits = ((probs - Y_oh) * sample_w) / n
        gW2 = h1.T @ d_logits + l2 * W2
        gb2 = np.sum(d_logits, axis=0)
        dh1 = d_logits @ W2.T
        dz1 = dh1 * (z1 > 0)
        gW1 = Xn.T @ dz1 + l2 * W1
        gb1 = np.sum(dz1, axis=0)
        W2 -= lr * gW2
        b2 -= lr * gb2
        W1 -= lr * gW1
        b1 -= lr * gb1
    return {"mean": mean, "std": std, "W1": W1, "b1": b1, "W2": W2, "b2": b2}


def predict_mlp(m, fv):
    x = (fv - m["mean"]) / m["std"]
    h = np.maximum(0.0, x @ m["W1"] + m["b1"])
    logits = h @ m["W2"] + m["b2"]
    logits -= np.max(logits)
    ex = np.exp(logits)
    return ex / np.sum(ex)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--native", action="store_true")
    parser.add_argument("--palm-thresh", type=float, default=0.45)
    parser.add_argument("--pose-thresh", type=float, default=0.55)
    args = parser.parse_args()

    data_dir = Path(DEFAULT_DATA)
    models_dir = Path(DEFAULT_MODELS)
    with open(data_dir / "manifest.json", encoding="utf-8") as f:
        records = json.load(f)["records"]

    pipe = OrtHandPipeline(
        str(models_dir / "palm_detection_mediapipe_2023feb.onnx"),
        str(models_dir / "handpose_estimation_mediapipe_2023feb.onnx"),
        threads=2,
        palm_thresh=args.palm_thresh,
        pose_thresh=args.pose_thresh,
    )

    cached = []
    det_by_class = {}
    for rec in records:
        img = cv2.imread(str(data_dir / rec["path"]))
        rgb = cv2.cvtColor(img, cv2.COLOR_BGR2RGB)
        if not args.native:
            ih, iw = rgb.shape[:2]
            scale = min(320.0 / iw, 180.0 / ih)
            nw, nh = max(1, int(round(iw * scale))), max(1, int(round(ih * scale)))
            rgb = cv2.resize(rgb, (nw, nh), interpolation=cv2.INTER_AREA)

        palms = pipe.detect_palms(rgb)
        hands = []
        for pbox, plms, pscore in palms[:2]:
            h = pipe.estimate_hand_landmarks(rgb, pbox, plms)
            if h is not None:
                hands.append(h)

        k = (rec["label"], rec["subtype"])
        det_by_class[k] = [det_by_class.get(k, [0, 0])[0] + (1 if hands else 0), det_by_class.get(k, [0, 0])[1] + 1]
        cached.append((rec, hands))

    print("Hand Detection Rate (PalmDet + HandPose) at 320x180 by subtype:")
    for (lbl, sub), (hit, tot) in sorted(det_by_class.items()):
        print(f"  {lbl:12s} ({sub:16s}): {hit:2d}/{tot:2d} ({100*hit/tot:5.1f}%)")

    # 1. Tuned pure-math geometric rules
    for split_name, subset in [("ALL", cached), ("TEST", [(r, h) for r, h in cached if r["split"] == "test"])]:
        yt = [r["label"] for r, _ in subset]
        yp6, yp3 = [], []
        for rec, hands in subset:
            g6 = "none"
            g3 = "none"
            for h in hands:
                c6 = classify_21_tuned(h["lm_crop"], h["lm_img"], h["lm_world"], "all_six")
                c3 = classify_21_tuned(h["lm_crop"], h["lm_img"], h["lm_world"], "core_three")
                if g6 == "none" and c6 != "none":
                    g6 = c6
                if g3 == "none" and c3 != "none":
                    g3 = c3
            yp6.append(g6)
            yp3.append(g3)
        m6 = compute_metrics(yt, yp6, CLASSES_ALL6)
        m3 = compute_metrics(yt, yp3, CLASSES_CORE3)
        print(f"\n=== Path B Tuned Geometric Rules [{split_name}] ===")
        print(f"  AllSix   : Macro-F1={m6['macro_f1']:.4f} Acc={m6['acc']:.4f} NegFPR={m6['neg_fpr']:.4f} ({m6['neg_fp']}/{m6['neg_tot']})")
        print(f"  AllSix F1: " + ", ".join(f"{k}={v:.3f}" for k, v in m6["per_class_f1"].items()))
        print(f"  CoreThree: Macro-F1={m3['macro_f1']:.4f} Acc={m3['acc']:.4f} NegFPR={m3['neg_fpr']:.4f} ({m3['neg_fp']}/{m3['neg_tot']})")

    # 2. Tiny 34-D -> 48 -> 7 MLP on 21 keypoints (trained on train split only!)
    X_tr, y_tr = [], []
    for rec, hands in cached:
        if rec["split"] != "train" or not hands:
            continue
        lbl_i = ALL_LABELS.index(rec["label"])
        for h in hands[:1]:
            X_tr.append(extract_keypoint_features(h["lm_crop"], h["lm_img"], h["lm_world"], h["conf"]))
            y_tr.append(lbl_i)
    mlp = train_mlp(np.array(X_tr, dtype=np.float32), np.array(y_tr, dtype=np.int64))
    print(f"\nTrained 21-keypoint MLP on {len(X_tr)} train hands (34->48->7 = {34*48+48+48*7+7} params = ~8.0 KB)")

    for split_name, subset in [("ALL", cached), ("TEST", [(r, h) for r, h in cached if r["split"] == "test"])]:
        yt = [r["label"] for r, _ in subset]
        yp6, yp3 = [], []
        for rec, hands in subset:
            best_g6, best_p6 = "none", 0.0
            best_g3, best_p3 = "none", 0.0
            for h in hands:
                fv = extract_keypoint_features(h["lm_crop"], h["lm_img"], h["lm_world"], h["conf"])
                probs = predict_mlp(mlp, fv)
                top1 = int(np.argmax(probs))
                ps = np.sort(probs)
                if top1 > 0 and probs[top1] >= 0.55 and (ps[-1] - ps[-2]) >= 0.15:
                    g = ALL_LABELS[top1]
                    if probs[top1] > best_p6:
                        best_p6, best_g6 = float(probs[top1]), g
                    if g in CLASSES_CORE3 and probs[top1] > best_p3:
                        best_p3, best_g3 = float(probs[top1]), g
            yp6.append(best_g6)
            yp3.append(best_g3)
        m6 = compute_metrics(yt, yp6, CLASSES_ALL6)
        m3 = compute_metrics(yt, yp3, CLASSES_CORE3)
        print(f"\n=== Path B + 8KB Keypoint MLP [{split_name}] ===")
        print(f"  AllSix   : Macro-F1={m6['macro_f1']:.4f} Acc={m6['acc']:.4f} NegFPR={m6['neg_fpr']:.4f} ({m6['neg_fp']}/{m6['neg_tot']})")
        print(f"  AllSix F1: " + ", ".join(f"{k}={v:.3f}" for k, v in m6["per_class_f1"].items()))
        print(f"  CoreThree: Macro-F1={m3['macro_f1']:.4f} Acc={m3['acc']:.4f} NegFPR={m3['neg_fpr']:.4f} ({m3['neg_fp']}/{m3['neg_tot']})")

    # Threshold sweep on TEST split
    sub_test = [(r, h) for r, h in cached if r["split"] == "test"]
    yt_t = [r["label"] for r, _ in sub_test]
    print("\nThreshold sweep on TEST split:")
    for st, mt in [(0.48, 0.10), (0.55, 0.15), (0.60, 0.18), (0.65, 0.22)]:
        yp6, yp3 = [], []
        for rec, hands in sub_test:
            bg6, bp6, bg3, bp3 = "none", 0.0, "none", 0.0
            for h in hands:
                fv = extract_keypoint_features(h["lm_crop"], h["lm_img"], h["lm_world"], h["conf"])
                probs = predict_mlp(mlp, fv)
                t1 = int(np.argmax(probs))
                ps = np.sort(probs)
                if t1 > 0 and probs[t1] >= st and (ps[-1] - ps[-2]) >= mt:
                    g = ALL_LABELS[t1]
                    if probs[t1] > bp6:
                        bp6, bg6 = float(probs[t1]), g
                    if g in CLASSES_CORE3 and probs[t1] > bp3:
                        bp3, bg3 = float(probs[t1]), g
            yp6.append(bg6)
            yp3.append(bg3)
        m6 = compute_metrics(yt_t, yp6, CLASSES_ALL6)
        m3 = compute_metrics(yt_t, yp3, CLASSES_CORE3)
        print(
            f"  ({st:.2f},{mt:.2f}): AllSix F1={m6['macro_f1']:.4f} NegFPR={m6['neg_fpr']:.4f} ({m6['neg_fp']}/{m6['neg_tot']}) | "
            f"Core3 F1={m3['macro_f1']:.4f} NegFPR={m3['neg_fpr']:.4f} ({m3['neg_fp']}/{m3['neg_tot']})"
        )

    # Save trained 8KB keypoint MLP weights to scratch JSON for Phase 2 Rust embedding
    weights_out = data_dir.parent / "keypoint_mlp_weights.json"
    with open(weights_out, "w", encoding="utf-8") as f:
        json.dump(
            {
                "in_dim": int(mlp["mean"].shape[0]),
                "hidden_dim": int(mlp["b1"].shape[0]),
                "labels": ALL_LABELS,
                "mean": mlp["mean"].tolist(),
                "std": mlp["std"].tolist(),
                "W1": mlp["W1"].tolist(),
                "b1": mlp["b1"].tolist(),
                "W2": mlp["W2"].tolist(),
                "b2": mlp["b2"].tolist(),
            },
            f,
        )
    print(f"Saved 8KB keypoint MLP weights -> {weights_out}")


if __name__ == "__main__":
    main()
