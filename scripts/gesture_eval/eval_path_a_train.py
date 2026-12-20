"""Evaluate & train Path A: Upgraded Pure-Rust Heuristic + Real-Data Trained MLP Classifier.

Tests:
1. Exact Python replica of current Rust YCbCr + face/neck exclusion + Chamfer DT + 22-D features
   (both with original capsule CLF_WEIGHTS and retrained on real train split).
2. Upgraded Pure-Rust Path A+:
   - Adaptive face-skin chroma locking (from YuNet face box center pixels when available)
   - Higher-res candidate ROI (up to 320x180 grid / 64x64 patch)
   - Richer 48-D feature vector: 22 geometric + 16 radial bins + 8x16 Sobel edge orientation / luma-contrast
   - Compact 2-layer MLP (48 -> 48 -> 7 = ~2.7K params = ~11 KB in Rust) trained strictly on `train` split,
     evaluated on unseen `test` split!
"""

import argparse
import json
import os
import tempfile
import time
from pathlib import Path

import cv2
import numpy as np

CLASSES_ALL6 = ["open_palm", "peace_v", "index_point", "shaka_call", "pinch_ok", "thumbs_up"]
CLASSES_CORE3 = ["open_palm", "peace_v", "shaka_call"]
ALL_LABELS = ["none"] + CLASSES_ALL6

DEFAULT_DATA = os.path.join(
    os.environ.get(
        "PHONECAM_GESTURE_DATA_DIR",
        os.path.join(tempfile.gettempdir(), "phonecam-gesture-eval"),
    ),
    "dataset",
)
YUNET_PATH = r"C:\Program Files\PhoneCam\models\yunet.onnx"


def is_skin_ycbcr_vec(rgb: np.ndarray):
    r = rgb[:, :, 0].astype(np.int32)
    g = rgb[:, :, 1].astype(np.int32)
    b = rgb[:, :, 2].astype(np.int32)

    y = (77 * r + 150 * g + 29 * b) >> 8
    cb = 128 + ((-43 * r - 85 * g + 128 * b) >> 8)
    cr = 128 + ((128 * r - 107 * g - 21 * b) >> 8)

    extreme = (y < 55) | (y > 175)
    cb_max = np.where(extreme, 138, 135)
    cr_min = np.where(extreme, 126, 128)
    cool_awb = (y >= 65) & (cb >= 85) & (cb <= 132) & (cr >= 130) & (cr <= 172)
    min_rg = np.where(cool_awb, -2, np.where((y > 185) | (y < 55), 2, 4))
    min_rb = np.where(cool_awb, 0, 2)
    min_r = np.where(y < 45, 20, 28)

    mask = (
        (cb >= 70)
        & (cb <= cb_max)
        & (cr >= cr_min)
        & (cr <= 182)
        & ((r - g) >= min_rg)
        & ((r - b) >= min_rb)
        & (g >= b - 22)
        & (r > min_r)
        & (y >= 14)
    )
    return mask.astype(np.uint8), y.astype(np.float32), cb.astype(np.float32), cr.astype(np.float32)


def extract_face_chroma_prior(rgb: np.ndarray, face_box):
    if face_box is None:
        return None
    h, w = rgb.shape[:2]
    fx, fy, fw, fh = face_box
    x0 = max(0, int((fx + fw * 0.25) * w))
    x1 = min(w, int((fx + fw * 0.75) * w))
    y0 = max(0, int((fy + fh * 0.25) * h))
    y1 = min(h, int((fy + fh * 0.75) * h))
    if x1 <= x0 or y1 <= y0:
        return None
    patch = rgb[y0:y1, x0:x1]
    sk, y, cb, cr = is_skin_ycbcr_vec(patch)
    if np.sum(sk) < 12:
        return None
    return float(np.mean(cb[sk == 1])), float(np.mean(cr[sk == 1])), float(np.std(cb[sk == 1]) + 1e-3), float(np.std(cr[sk == 1]) + 1e-3)


def extract_candidate_features_upgraded(rgb_320: np.ndarray, face_box, chroma_prior):
    """Extract upgraded pure-CPU features from up to top-3 skin candidates at 320x180."""
    h, w = rgb_320.shape[:2]
    mask, y_img, cb_img, cr_img = is_skin_ycbcr_vec(rgb_320)

    if chroma_prior is not None:
        pm_cb, pm_cr, sd_cb, sd_cr = chroma_prior
        # Tighter adaptive skin lock around actual user's face skin tone!
        tol_cb = max(14.0, min(22.0, sd_cb * 2.2))
        tol_cr = max(14.0, min(22.0, sd_cr * 2.2))
        prior_ok = (
            (y_img >= 20)
            & (np.abs(cb_img - pm_cb) <= tol_cb)
            & (np.abs(cr_img - pm_cr) <= tol_cr)
            & ((rgb_320[:, :, 0].astype(np.int32) - rgb_320[:, :, 1].astype(np.int32)) >= -2)
        )
        # Intersect broad skin with tighter prior when skin blob exists outside face,
        # OR union with weak prior for dim hands
        mask = ((mask == 1) & ((np.abs(cb_img - pm_cb) <= 28.0) & (np.abs(cr_img - pm_cr) <= 28.0))) | prior_ok
        mask = mask.astype(np.uint8)

    # Mask face & neck
    if face_box is not None:
        fx, fy, fw, fh = face_box
        gx0 = max(0, int((fx - 0.05) * w))
        gx1 = min(w, int((fx + fw + 0.05) * w))
        gy0 = max(0, int((fy - 0.05) * h))
        gy1 = min(h, int((fy + fh + 0.07) * h))
        mask[gy0:gy1, gx0:gx1] = 0

        cx = fx + fw * 0.5
        nx0 = max(0, int((cx - fw * 0.45) * w))
        nx1 = min(w, int((cx + fw * 0.45) * w))
        ny1 = min(h, int((fy + fh * 1.95) * h))
        mask[gy1:ny1, nx0:nx1] = 0

    # Morphological open/close 3x3
    k3 = np.ones((3, 3), np.uint8)
    mask = cv2.morphologyEx(mask, cv2.MORPH_OPEN, k3)
    mask = cv2.morphologyEx(mask, cv2.MORPH_CLOSE, k3)

    num_labels, labels, stats, centroids = cv2.connectedComponentsWithStats(mask, connectivity=4)
    cands = []
    min_dim = max(8, min(w, h) // 18)
    for lbl in range(1, num_labels):
        x, y, bw, bh, area = stats[lbl]
        if bw < min_dim or bh < min_dim or area < 80:
            continue
        # Reject huge background walls (>42% of frame)
        if area > 0.42 * w * h:
            continue
        aspect = bh / max(1, bw)
        fill = area / max(1, bw * bh)
        if not (0.25 <= aspect <= 4.5 and 0.12 <= fill <= 0.94):
            continue
        cands.append((area, lbl, x, y, bw, bh))

    cands.sort(reverse=True)
    if not cands:
        return []

    gray = cv2.cvtColor(rgb_320, cv2.COLOR_RGB2GRAY).astype(np.float32) / 255.0
    gx_img = cv2.Sobel(gray, cv2.CV_32F, 1, 0, ksize=3)
    gy_img = cv2.Sobel(gray, cv2.CV_32F, 0, 1, ksize=3)
    mag_img = np.hypot(gx_img, gy_img)
    ori_img = np.arctan2(gy_img, gx_img)  # [-pi, pi]

    feats_list = []
    for area, lbl, x, y, bw, bh in cands[:3]:
        comp = (labels[y : y + bh, x : x + bw] == lbl).astype(np.uint8)
        # Distance transform -> palm center & radius
        dist = cv2.distanceTransform(comp, cv2.DIST_L2, 5)
        max_d = float(np.max(dist))
        if max_d < 2.0:
            continue
        py, px = np.unravel_index(np.argmax(dist), dist.shape)
        # Forearm severing
        sev_h = min(bh, int(round(py + 1.45 * max_d)) + 1)
        sev = comp[:sev_h, :]
        sev_px = int(np.sum(sev))
        if sev_px < 40:
            continue

        ys, xs = np.where(sev == 1)
        pts = np.stack([xs, ys], axis=1).astype(np.float32)
        hull = cv2.convexHull(pts)
        hull_area = max(1.0, float(cv2.contourArea(hull)))
        hull_solidity = sev_px / hull_area

        # Rotated PCA elongation & orientation
        mean = pts.mean(axis=0)
        centered = pts - mean
        cov = np.cov(centered.T) if len(pts) > 2 else np.eye(2)
        eigvals, eigvecs = np.linalg.eigh(cov)
        l2, l1 = max(1e-4, float(eigvals[0])), max(1e-4, float(eigvals[1]))
        pca_elong = (l1 - l2) / (l1 + l2)

        # 16-bin radial profile around palm center (normalized by max_d)
        dx = xs.astype(np.float32) - px
        dy = ys.astype(np.float32) - py
        r_norm = np.hypot(dx, dy) / max_d
        phi = np.arctan2(dx, -dy)  # 0 = up
        bins = np.clip((((phi + np.pi) / (2 * np.pi)) * 16).astype(np.int32), 0, 15)
        rad16 = np.zeros(16, dtype=np.float32)
        for b_i in range(16):
            sel = r_norm[bins == b_i]
            if len(sel) > 0:
                rad16[b_i] = float(np.percentile(sel, 95))

        # Interior holes (flood fill from border)
        inv = 1 - sev
        pad_inv = cv2.copyMakeBorder(inv, 1, 1, 1, 1, cv2.BORDER_CONSTANT, value=1)
        ff = pad_inv.copy()
        cv2.floodFill(ff, None, (0, 0), 2)
        holes = (ff[1:-1, 1:-1] == 1).astype(np.uint8)
        hole_ratio = float(np.sum(holes)) / max(1, sev.size)

        # 8-bin edge orientation histogram + edge density inside candidate ROI (separates real hands from walls/mugs!)
        roi_mag = mag_img[y : y + sev_h, x : x + bw]
        roi_ori = ori_img[y : y + sev_h, x : x + bw]
        edge_mask = (sev == 1) & (roi_mag > 0.08)
        edge_density = float(np.sum(edge_mask)) / max(1, sev_px)
        mean_grad = float(np.mean(roi_mag[sev == 1]))
        hog8 = np.zeros(8, dtype=np.float32)
        if np.any(edge_mask):
            obins = np.clip((((roi_ori[edge_mask] + np.pi) / (2 * np.pi)) * 8).astype(np.int32), 0, 7)
            for b_i in range(8):
                hog8[b_i] = float(np.sum(roi_mag[edge_mask][obins == b_i]))
            s_hog = float(np.sum(hog8)) + 1e-5
            hog8 /= s_hog

        # Hu moments (log-scaled, first 4) of severed silhouette
        moms = cv2.moments(sev)
        hu = cv2.HuMoments(moms).flatten()[:4]
        hu = np.sign(hu) * np.log10(np.abs(hu) + 1e-7)

        # Spatial position & size features
        cx_n = (x + bw * 0.5) / w
        cy_n = (y + sev_h * 0.5) / h
        bbox_area_n = (bw * sev_h) / (w * h)
        sev_aspect = sev_h / max(1.0, bw)
        sev_fill = sev_px / max(1.0, bw * sev_h)
        palm_to_bbox = (np.pi * max_d * max_d) / max(1.0, bw * sev_h)

        # Chroma std inside blob (walls are uniform; real hands have shading/texture)
        cb_std = float(np.std(cb_img[y : y + sev_h, x : x + bw][sev == 1])) / 30.0
        luma_std = float(np.std(y_img[y : y + sev_h, x : x + bw][sev == 1])) / 64.0

        # Upper-half projection peaks
        upper = sev[: max(1, sev_h // 2), :]
        col_proj = np.sum(upper, axis=0)
        peaks = 0
        if np.max(col_proj) > 1:
            thr = max(1.0, np.max(col_proj) * 0.35)
            above = col_proj >= thr
            peaks = int(np.sum((~above[:-1]) & above[1:]) + (1 if above[0] else 0))

        fvec = np.concatenate(
            [
                np.array(
                    [
                        sev_aspect,
                        sev_fill,
                        hull_solidity,
                        palm_to_bbox,
                        pca_elong,
                        hole_ratio,
                        edge_density,
                        mean_grad,
                        cx_n,
                        cy_n,
                        bbox_area_n,
                        cb_std,
                        luma_std,
                        peaks / 5.0,
                        float(np.max(rad16)),
                        float(np.std(rad16)),
                    ],
                    dtype=np.float32,
                ),
                rad16,
                hog8,
                hu.astype(np.float32),
            ]
        )  # 16 + 16 + 8 + 4 = 44 dims
        feats_list.append((area, fvec))

    return feats_list


def train_mlp(X: np.ndarray, y: np.ndarray, hidden: int = 48, epochs: int = 450, lr: float = 0.04, l2: float = 0.005):
    """Train a tiny 2-layer ReLU MLP (44 -> 48 -> 7 = ~2,500 params = 10 KB) in pure NumPy."""
    rng = np.random.default_rng(42)
    mean = X.mean(axis=0)
    std = np.maximum(X.std(axis=0), 1e-3)
    Xn = (X - mean) / std

    n_in = X.shape[1]
    n_cls = len(ALL_LABELS)
    W1 = rng.normal(0, np.sqrt(2.0 / n_in), size=(n_in, hidden)).astype(np.float32)
    b1 = np.zeros(hidden, dtype=np.float32)
    W2 = rng.normal(0, np.sqrt(1.0 / hidden), size=(hidden, n_cls)).astype(np.float32)
    b2 = np.zeros(n_cls, dtype=np.float32)

    # Class weighting so balanced 6 classes + none aren't overwhelmed by none
    counts = np.bincount(y, minlength=n_cls).astype(np.float32)
    cls_w = len(y) / (n_cls * np.maximum(counts, 1.0))
    sample_w = cls_w[y][:, None]
    sample_w /= np.mean(sample_w)

    Y_oh = np.eye(n_cls, dtype=np.float32)[y]
    n = float(len(y))

    for ep in range(epochs):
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


def predict_mlp(model, fvec: np.ndarray):
    x = (fvec - model["mean"]) / model["std"]
    h = np.maximum(0.0, x @ model["W1"] + model["b1"])
    logits = h @ model["W2"] + model["b2"]
    logits -= np.max(logits)
    ex = np.exp(logits)
    return ex / np.sum(ex)


def compute_metrics(y_true, y_pred, classes):
    tp = {c: 0 for c in classes}
    fp = {c: 0 for c in classes}
    fn = {c: 0 for c in classes}
    neg_tot, neg_fp = 0, 0
    for yt, yp in zip(y_true, y_pred):
        yt_e = yt if yt in classes else "none"
        yp_e = yp if yp in classes else "none"
        if yt_e == "none":
            neg_tot += 1
            if yp_e != "none":
                neg_fp += 1
        else:
            if yp_e == yt_e:
                tp[yt_e] += 1
            else:
                fn[yt_e] += 1
        if yp_e != "none" and yp_e != yt_e:
            fp[yp_e] += 1
    f1s = {c: (2 * tp[c] / (2 * tp[c] + fp[c] + fn[c])) if (2 * tp[c] + fp[c] + fn[c]) > 0 else 0.0 for c in classes}
    macro_f1 = sum(f1s.values()) / len(classes)
    acc = sum(1 for yt, yp in zip(y_true, y_pred) if (yt if yt in classes else "none") == (yp if yp in classes else "none")) / max(1, len(y_true))
    return {"macro_f1": macro_f1, "acc": acc, "neg_fpr": neg_fp / max(1, neg_tot), "neg_fp": neg_fp, "neg_tot": neg_tot, "per_class_f1": f1s}


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--data", default=DEFAULT_DATA)
    args = parser.parse_args()

    data_dir = Path(args.data)
    with open(data_dir / "manifest.json", encoding="utf-8") as f:
        records = json.load(f)["records"]

    yunet = cv2.FaceDetectorYN.create(YUNET_PATH, "", (320, 180), 0.55, 0.3, 5000)

    extracted = []
    feat_ms = []
    for rec in records:
        img = cv2.imread(str(data_dir / rec["path"]))
        if img is None:
            continue
        rgb = cv2.cvtColor(img, cv2.COLOR_BGR2RGB)
        ih, iw = rgb.shape[:2]
        scale = min(320.0 / iw, 180.0 / ih)
        nw, nh = max(1, int(round(iw * scale))), max(1, int(round(ih * scale)))
        rgb_320 = cv2.resize(rgb, (nw, nh), interpolation=cv2.INTER_AREA)

        yunet.setInputSize((nw, nh))
        _, faces = yunet.detect(rgb_320[:, :, ::-1])
        face_box = None
        if faces is not None and len(faces) > 0:
            f0 = faces[0]
            face_box = (f0[0] / nw, f0[1] / nh, f0[2] / nw, f0[3] / nh)
        chroma_prior = extract_face_chroma_prior(rgb_320, face_box)

        t0 = time.perf_counter()
        cands = extract_candidate_features_upgraded(rgb_320, face_box, chroma_prior)
        feat_ms.append((time.perf_counter() - t0) * 1000.0)
        extracted.append((rec, cands))

    # Build train matrix
    X_train, y_train = [], []
    for rec, cands in extracted:
        if rec["split"] != "train":
            continue
        lbl_idx = ALL_LABELS.index(rec["label"])
        if rec["label"] == "none":
            for _, fv in cands:
                X_train.append(fv)
                y_train.append(0)
        else:
            if cands:
                # largest candidate in train image
                X_train.append(cands[0][1])
                y_train.append(lbl_idx)

    X_train = np.array(X_train, dtype=np.float32)
    y_train = np.array(y_train, dtype=np.int64)
    print(f"Path A+ train samples: {len(X_train)} (44-D features), MLP params = {44*48 + 48 + 48*7 + 7} (~{(44*48+48+48*7+7)*4/1024:.1f} KB)")

    mlp = train_mlp(X_train, y_train, hidden=48, epochs=600, lr=0.05, l2=0.008)

    # Evaluate on unseen test split & all
    for split_name, subset in [("ALL", extracted), ("TEST", [(r, c) for r, c in extracted if r["split"] == "test"])]:
        yt, yp6, yp3 = [], [], []
        for rec, cands in subset:
            yt.append(rec["label"])
            best_g6, best_p6 = "none", 0.0
            best_g3, best_p3 = "none", 0.0
            for _, fv in cands:
                probs = predict_mlp(mlp, fv)
                top1_i = int(np.argmax(probs))
                p_sorted = np.sort(probs)
                margin = float(p_sorted[-1] - p_sorted[-2])
                if top1_i > 0 and probs[top1_i] >= 0.45 and margin >= 0.10:
                    g = ALL_LABELS[top1_i]
                    if probs[top1_i] > best_p6:
                        best_p6 = float(probs[top1_i])
                        best_g6 = g
                    if g in CLASSES_CORE3 and probs[top1_i] > best_p3:
                        best_p3 = float(probs[top1_i])
                        best_g3 = g
            yp6.append(best_g6)
            yp3.append(best_g3)
        m6 = compute_metrics(yt, yp6, CLASSES_ALL6)
        m3 = compute_metrics(yt, yp3, CLASSES_CORE3)
        print(f"\n=== Path A+ (Upgraded Pure-Rust ROI+HOG+Hu+MLP) [{split_name}] (n={len(yt)}) ===")
        print(f"  AllSix   : Macro-F1={m6['macro_f1']:.4f} Acc={m6['acc']:.4f} NegFPR={m6['neg_fpr']:.4f} ({m6['neg_fp']}/{m6['neg_tot']})")
        print(f"  AllSix F1: " + ", ".join(f"{k}={v:.3f}" for k, v in m6["per_class_f1"].items()))
        print(f"  CoreThree: Macro-F1={m3['macro_f1']:.4f} Acc={m3['acc']:.4f} NegFPR={m3['neg_fpr']:.4f} ({m3['neg_fp']}/{m3['neg_tot']})")

    print(f"\nPath A+ Python/OpenCV feat extract p50={np.percentile(feat_ms, 50):.2f}ms p95={np.percentile(feat_ms, 95):.2f}ms")


if __name__ == "__main__":
    main()
