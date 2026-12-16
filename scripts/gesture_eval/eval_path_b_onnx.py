"""Evaluate Path B: MediaPipe Palm Detection + 21-Keypoint HandPose (ONNX Runtime) on real dataset.

Tests both INT8 and FP32 OpenCV Zoo ONNX models at both native 512p and PhoneCam mailbox 320x180,
measuring accuracy, Macro-F1, Hard-Negative FPR, CoreThree vs AllSix confusion, and CPU latency.
"""

import argparse
import json
import os
import time
from pathlib import Path

import cv2
import numpy as np
import onnxruntime as ort

CLASSES_ALL6 = ["open_palm", "peace_v", "index_point", "shaka_call", "pinch_ok", "thumbs_up"]
CLASSES_CORE3 = ["open_palm", "peace_v", "shaka_call"]

DEFAULT_DATA = (
    r"C:\Users\Prima\.gemini\antigravity\brain\7811c813-472c-4f0b-81db-47ca7fcfb20d"
    r"\scratch\gesture_eval_data\dataset"
)
DEFAULT_MODELS = (
    r"C:\Users\Prima\.gemini\antigravity\brain\7811c813-472c-4f0b-81db-47ca7fcfb20d"
    r"\scratch\gesture_eval_data\models"
)


def make_palm_anchors() -> np.ndarray:
    anchors = []
    for grid, n_anc in [(24, 2), (12, 6)]:
        for y in range(grid):
            cy = (y + 0.5) / grid
            for x in range(grid):
                cx = (x + 0.5) / grid
                for _ in range(n_anc):
                    anchors.append([cx, cy])
    return np.array(anchors, dtype=np.float32)


def nms_boxes(boxes: np.ndarray, scores: np.ndarray, score_thresh: float, iou_thresh: float):
    keep = np.where(scores >= score_thresh)[0]
    if len(keep) == 0:
        return []
    order = keep[np.argsort(-scores[keep])]
    selected = []
    while len(order) > 0:
        i = order[0]
        selected.append(i)
        if len(order) == 1:
            break
        rest = order[1:]
        xx1 = np.maximum(boxes[i, 0], boxes[rest, 0])
        yy1 = np.maximum(boxes[i, 1], boxes[rest, 1])
        xx2 = np.minimum(boxes[i, 2], boxes[rest, 2])
        yy2 = np.minimum(boxes[i, 3], boxes[rest, 3])
        inter = np.maximum(0.0, xx2 - xx1) * np.maximum(0.0, yy2 - yy1)
        area_i = max(0.0, boxes[i, 2] - boxes[i, 0]) * max(0.0, boxes[i, 3] - boxes[i, 1])
        area_r = np.maximum(0.0, boxes[rest, 2] - boxes[rest, 0]) * np.maximum(
            0.0, boxes[rest, 3] - boxes[rest, 1]
        )
        iou = inter / np.maximum(area_i + area_r - inter, 1e-6)
        order = rest[iou <= iou_thresh]
    return selected


class OrtHandPipeline:
    def __init__(self, palm_path: str, pose_path: str, threads: int = 2, palm_thresh: float = 0.50, pose_thresh: float = 0.65):
        so = ort.SessionOptions()
        so.intra_op_num_threads = threads
        so.inter_op_num_threads = 1
        so.graph_optimization_level = ort.GraphOptimizationLevel.ORT_ENABLE_ALL
        self.palm_sess = ort.InferenceSession(palm_path, sess_options=so, providers=["CPUExecutionProvider"])
        self.pose_sess = ort.InferenceSession(pose_path, sess_options=so, providers=["CPUExecutionProvider"])
        self.palm_in = self.palm_sess.get_inputs()[0].name
        self.pose_in = self.pose_sess.get_inputs()[0].name
        self.anchors = make_palm_anchors()
        self.palm_thresh = palm_thresh
        self.pose_thresh = pose_thresh

    def detect_palms(self, rgb: np.ndarray):
        h, w, _ = rgb.shape
        scale = max(w, h)
        ratio = 192.0 / scale
        nw, nh = max(1, int(round(w * ratio))), max(1, int(round(h * ratio)))
        resized = cv2.resize(rgb, (nw, nh), interpolation=cv2.INTER_LINEAR)
        pad_w = 192 - nw
        pad_h = 192 - nh
        left, top = pad_w // 2, pad_h // 2
        padded = cv2.copyMakeBorder(resized, top, pad_h - top, left, pad_w - left, cv2.BORDER_CONSTANT, value=(0, 0, 0))
        inp = (padded.astype(np.float32) / 255.0)[None, :, :, :]

        preds, logits = self.palm_sess.run(None, {self.palm_in: inp})
        scores = 1.0 / (1.0 + np.exp(-np.clip(logits[0, :, 0], -40.0, 40.0)))
        box_delta = preds[0, :, 0:4]
        lm_delta = preds[0, :, 4:18]

        cxy = box_delta[:, :2] / 192.0 + self.anchors
        wh = box_delta[:, 2:4] / 192.0
        xy1 = (cxy - wh * 0.5) * scale
        xy2 = (cxy + wh * 0.5) * scale
        boxes = np.concatenate([xy1, xy2], axis=1)
        pad_bias_x = left / ratio
        pad_bias_y = top / ratio
        boxes[:, [0, 2]] -= pad_bias_x
        boxes[:, [1, 3]] -= pad_bias_y

        keep = nms_boxes(boxes, scores, self.palm_thresh, 0.30)
        if not keep:
            return []

        results = []
        for idx in keep[:4]:
            lms = lm_delta[idx].reshape(7, 2) / 192.0 + self.anchors[idx]
            lms *= scale
            lms[:, 0] -= pad_bias_x
            lms[:, 1] -= pad_bias_y
            results.append((boxes[idx], lms, float(scores[idx])))
        return results

    def estimate_hand_landmarks(self, rgb: np.ndarray, palm_box: np.ndarray, palm_lms: np.ndarray):
        h, w, _ = rgb.shape
        # Palm orientation from wrist (0) -> middle MCP (2)
        p0 = palm_lms[0]
        p2 = palm_lms[2]
        radians = np.pi / 2.0 - np.arctan2(-(p2[1] - p0[1]), p2[0] - p0[0])
        radians = radians - 2.0 * np.pi * np.floor((radians + np.pi) / (2.0 * np.pi))
        angle_deg = float(np.rad2deg(radians))

        # Crop expanded square around palm center rotated upright
        bx0, by0, bx1, by1 = palm_box
        bw, bh = max(1.0, bx1 - bx0), max(1.0, by1 - by0)
        # Shift center up along palm axis by -0.5 * palm_size (in rotated frame, hand extends above palm)
        cx, cy = 0.5 * (bx0 + bx1), 0.5 * (by0 + by1)
        # Apply shift in rotated direction (up = -sin(rad), -cos(rad) in image coords)
        shift_x = 0.5 * bh * np.sin(radians)
        shift_y = -0.5 * bh * np.cos(radians)
        cx += shift_x
        cy += shift_y
        box_size = max(bw, bh) * 2.6

        # Build direct affine warp from upright [0..224, 0..224] <-> original image
        M = cv2.getRotationMatrix2D((cx, cy), angle_deg, 224.0 / max(box_size, 1.0))
        M[0, 2] += 112.0 - cx
        M[1, 2] += 112.0 - cy
        crop = cv2.warpAffine(rgb, M, (224, 224), flags=cv2.INTER_LINEAR, borderValue=(0, 0, 0))
        inp = (crop.astype(np.float32) / 255.0)[None, :, :, :]

        outs = self.pose_sess.run(None, {self.pose_in: inp})
        lm_screen_crop = outs[0][0].reshape(21, 3)  # in [0..224] crop space
        conf = float(outs[1][0, 0])
        handedness = float(outs[2][0, 0])
        lm_world = outs[3][0].reshape(21, 3)
        if conf < self.pose_thresh:
            return None

        # Map crop-space landmarks back to original upright image coordinates
        M_inv = cv2.invertAffineTransform(M)
        pts_h = np.concatenate([lm_screen_crop[:, :2], np.ones((21, 1), dtype=np.float32)], axis=1)
        pts_img = pts_h @ M_inv.T
        lm_img = np.concatenate([pts_img, lm_screen_crop[:, 2:3]], axis=1)
        return {
            "conf": conf,
            "handedness": handedness,
            "lm_crop": lm_screen_crop,
            "lm_img": lm_img,
            "lm_world": lm_world,
        }


def angle_deg(v1: np.ndarray, v2: np.ndarray) -> float:
    n1 = float(np.linalg.norm(v1))
    n2 = float(np.linalg.norm(v2))
    if n1 < 1e-6 or n2 < 1e-6:
        return 180.0
    cos_a = float(np.clip(np.dot(v1, v2) / (n1 * n2), -1.0, 1.0))
    return float(np.degrees(np.arccos(cos_a)))


def classify_21_landmarks(lm_crop: np.ndarray, lm_img: np.ndarray, lm_world: np.ndarray, mode: str = "all_six") -> str:
    """Pure-math geometric classifier on 21 3D landmarks (scale-, distance-, skin- & background-invariant)."""
    # Use world 3D landmarks for curl/spread (metric, perspective-normalized) and img 2D for screen orientation (thumbs up vs down)
    w = lm_world
    wrist = w[0]
    palm_scale = float(np.linalg.norm(w[9] - wrist))
    if palm_scale < 1e-5:
        palm_scale = float(np.linalg.norm(lm_crop[9, :2] - lm_crop[0, :2]))
        w = lm_crop
        wrist = w[0]
    if palm_scale < 1e-5:
        return "none"

    # Finger curl angles (angle between base->pip and pip->tip; small = straight/extended)
    def finger_extended(mcp, pip, dip, tip):
        ang1 = angle_deg(w[pip] - w[mcp], w[dip] - w[pip])
        ang2 = angle_deg(w[dip] - w[pip], w[tip] - w[dip])
        ang_w = angle_deg(w[pip] - wrist, w[tip] - w[pip])
        d_tip = float(np.linalg.norm(w[tip] - wrist))
        d_pip = float(np.linalg.norm(w[pip] - wrist))
        d_mcp = float(np.linalg.norm(w[mcp] - wrist))
        is_ext = (ang1 < 55.0 and ang2 < 55.0 and ang_w < 58.0) and (d_tip > d_pip * 1.06) and (d_tip > d_mcp * 1.25)
        is_curled = (ang1 > 48.0 or ang_w > 60.0) and (d_tip < d_pip * 1.15 or d_tip < d_mcp * 1.45)
        return is_ext, is_curled, ang_w, d_tip / palm_scale

    idx_ext, idx_curled, idx_ang, idx_r = finger_extended(5, 6, 7, 8)
    mid_ext, mid_curled, mid_ang, mid_r = finger_extended(9, 10, 11, 12)
    rng_ext, rng_curled, rng_ang, rng_r = finger_extended(13, 14, 15, 16)
    pnk_ext, pnk_curled, pnk_ang, pnk_r = finger_extended(17, 18, 19, 20)

    # Thumb extension & abduction from palm
    thumb_ang = angle_deg(w[2] - w[1], w[4] - w[3])
    thumb_ang2 = angle_deg(w[2] - wrist, w[4] - w[3])
    d_thumb_index_mcp = float(np.linalg.norm(w[4] - w[5])) / palm_scale
    d_thumb_mid_mcp = float(np.linalg.norm(w[4] - w[9])) / palm_scale
    d_thumb_pinky_mcp = float(np.linalg.norm(w[4] - w[17])) / palm_scale
    d_thumb_ip_pinky = float(np.linalg.norm(w[2] - w[17])) / palm_scale
    thumb_ext = (thumb_ang < 48.0 and thumb_ang2 < 55.0) and (d_thumb_index_mcp > 0.42) and (d_thumb_pinky_mcp > d_thumb_ip_pinky * 0.95)
    thumb_tucked = (d_thumb_mid_mcp < 0.55) or (d_thumb_index_mcp < 0.38)

    # Thumb-Index tip distance for Pinch / OK
    d_pinch = float(np.linalg.norm(w[4] - w[8])) / palm_scale
    d_thumb_wrist = float(np.linalg.norm(w[4] - wrist)) / palm_scale
    d_idx_wrist = float(np.linalg.norm(w[8] - wrist)) / palm_scale

    # Screen-space thumb vector for ThumbsUp vs Dislike
    thumb_vec_img = lm_img[4, :2] - lm_img[2, :2]  # y down

    # 1. Pinch / OK (PinchOk): thumb tip & index tip close together forming loop/pinch,
    #    either middle/ring/pinky extended (OK) or curled (Pinch), and index not folded flat into palm
    if d_pinch < 0.45 and d_idx_wrist > 0.72 and d_thumb_wrist > 0.72:
        # Distinguish OK (3 fingers up) from rock/fist: if middle & ring & pinky are extended -> definitely OK!
        if mid_ext and rng_ext and pnk_ext:
            return "pinch_ok" if mode == "all_six" else "none"
        # Closed pinch (other 3 curled) while thumb & index reach out
        if mid_curled and rng_curled and pnk_curled and d_idx_wrist > 0.95:
            return "pinch_ok" if mode == "all_six" else "none"

    # 2. OpenPalm: all 4 fingers extended + thumb not tightly tucked across palm
    if idx_ext and mid_ext and rng_ext and pnk_ext and not thumb_tucked:
        return "open_palm"

    # 3. PeaceV: index & middle extended, ring & pinky curled, thumb not extended wide
    if idx_ext and mid_ext and rng_curled and pnk_curled:
        spread = angle_deg(w[8] - w[5], w[12] - w[9])
        if spread >= 10.0 or not thumb_ext:
            return "peace_v"

    # 4. ShakaCall: thumb & pinky extended, index/middle/ring curled
    if thumb_ext and pnk_ext and idx_curled and mid_curled and rng_curled:
        return "shaka_call"

    # 5. IndexPoint: index extended, middle/ring/pinky curled, thumb not touching index tip
    if idx_ext and mid_curled and rng_curled and pnk_curled and not thumb_ext:
        return "index_point" if mode == "all_six" else "none"

    # 6. ThumbsUp: thumb extended upward, all 4 fingers curled
    if thumb_ext and idx_curled and mid_curled and rng_curled and pnk_curled:
        # Screen-space upward check rejects HaGRID 'dislike' (thumbs down)
        if thumb_vec_img[1] < -0.35 * np.linalg.norm(thumb_vec_img):
            return "thumbs_up" if mode == "all_six" else "none"

    return "none"


def compute_metrics(y_true, y_pred, classes):
    tp = {c: 0 for c in classes}
    fp = {c: 0 for c in classes}
    fn = {c: 0 for c in classes}
    neg_tot, neg_fp = 0, 0

    for yt, yp in zip(y_true, y_pred):
        if yt not in classes:
            yt_eff = "none"
        else:
            yt_eff = yt
        yp_eff = yp if yp in classes else "none"

        if yt_eff == "none":
            neg_tot += 1
            if yp_eff != "none":
                neg_fp += 1
        else:
            if yp_eff == yt_eff:
                tp[yt_eff] += 1
            else:
                fn[yt_eff] += 1
        if yp_eff != "none" and yp_eff != yt_eff:
            fp[yp_eff] += 1

    f1s = {}
    for c in classes:
        denom = 2 * tp[c] + fp[c] + fn[c]
        f1s[c] = (2 * tp[c] / denom) if denom > 0 else 0.0
    macro_f1 = sum(f1s.values()) / len(classes)
    acc = sum(1 for yt, yp in zip(y_true, y_pred) if (yt if yt in classes else "none") == (yp if yp in classes else "none")) / max(1, len(y_true))
    neg_fpr = neg_fp / max(1, neg_tot)
    return {"macro_f1": macro_f1, "acc": acc, "neg_fpr": neg_fpr, "neg_fp": neg_fp, "neg_tot": neg_tot, "per_class_f1": f1s, "tp": tp, "fp": fp, "fn": fn}


def run_eval(pipe: OrtHandPipeline, records, data_dir: Path, resize_to=None):
    y_true = []
    y_pred_a6 = []
    y_pred_c3 = []
    palm_ms = []
    pose_ms = []
    total_ms = []
    palms_detected = 0

    for rec in records:
        img = cv2.imread(str(data_dir / rec["path"]))
        if img is None:
            continue
        rgb = cv2.cvtColor(img, cv2.COLOR_BGR2RGB)
        if resize_to is not None:
            # Fit inside resize_to preserving aspect ratio just like downscale_upright_bgra
            tw, th = resize_to
            ih, iw = rgb.shape[:2]
            scale = min(tw / iw, th / ih)
            nw, nh = max(1, int(round(iw * scale))), max(1, int(round(ih * scale)))
            rgb = cv2.resize(rgb, (nw, nh), interpolation=cv2.INTER_AREA)

        t0 = time.perf_counter()
        palms = pipe.detect_palms(rgb)
        t1 = time.perf_counter()

        best_a6 = "none"
        best_c3 = "none"
        if palms:
            palms_detected += 1
            for pbox, plms, pscore in palms[:2]:
                hand = pipe.estimate_hand_landmarks(rgb, pbox, plms)
                if hand is None:
                    continue
                g6 = classify_21_landmarks(hand["lm_crop"], hand["lm_img"], hand["lm_world"], "all_six")
                g3 = classify_21_landmarks(hand["lm_crop"], hand["lm_img"], hand["lm_world"], "core_three")
                if best_a6 == "none" and g6 != "none":
                    best_a6 = g6
                if best_c3 == "none" and g3 != "none":
                    best_c3 = g3
        t2 = time.perf_counter()

        palm_ms.append((t1 - t0) * 1000.0)
        pose_ms.append((t2 - t1) * 1000.0)
        total_ms.append((t2 - t0) * 1000.0)
        y_true.append(rec["label"])
        y_pred_a6.append(best_a6)
        y_pred_c3.append(best_c3)

    return y_true, y_pred_a6, y_pred_c3, palm_ms, pose_ms, total_ms, palms_detected


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--data", default=DEFAULT_DATA)
    parser.add_argument("--models", default=DEFAULT_MODELS)
    parser.add_argument("--threads", type=int, default=2)
    args = parser.parse_args()

    data_dir = Path(args.data)
    models_dir = Path(args.models)
    with open(data_dir / "manifest.json", encoding="utf-8") as f:
        records = json.load(f)["records"]

    configs = [
        ("PathB_INT8_native512", "palm_detection_mediapipe_2023feb_int8.onnx", "handpose_estimation_mediapipe_2023feb_int8.onnx", None),
        ("PathB_FP32_native512", "palm_detection_mediapipe_2023feb.onnx", "handpose_estimation_mediapipe_2023feb.onnx", None),
        ("PathB_INT8_mailbox320x180", "palm_detection_mediapipe_2023feb_int8.onnx", "handpose_estimation_mediapipe_2023feb_int8.onnx", (320, 180)),
        ("PathB_FP32_mailbox320x180", "palm_detection_mediapipe_2023feb.onnx", "handpose_estimation_mediapipe_2023feb.onnx", (320, 180)),
    ]

    summary = {}
    for name, pm, hm, rsz in configs:
        pipe = OrtHandPipeline(str(models_dir / pm), str(models_dir / hm), threads=args.threads)
        yt, yp6, yp3, p_ms, h_ms, tot_ms, pdet = run_eval(pipe, records, data_dir, resize_to=rsz)

        # Evaluate AllSix and CoreThree on unseen test split AND all 390
        test_idx = [i for i, r in enumerate(records) if r["split"] == "test"]
        m_a6_all = compute_metrics(yt, yp6, CLASSES_ALL6)
        m_c3_all = compute_metrics(yt, yp3, CLASSES_CORE3)
        m_a6_test = compute_metrics([yt[i] for i in test_idx], [yp6[i] for i in test_idx], CLASSES_ALL6)
        m_c3_test = compute_metrics([yt[i] for i in test_idx], [yp3[i] for i in test_idx], CLASSES_CORE3)

        p50_tot = float(np.percentile(tot_ms, 50))
        p95_tot = float(np.percentile(tot_ms, 95))
        p50_palm = float(np.percentile(p_ms, 50))
        p50_pose = float(np.percentile(h_ms, 50))
        print(f"\n=== {name} (n={len(yt)}, palms_detected={pdet}) ===")
        print(f"  Latency CPU({args.threads}T): total p50={p50_tot:.2f}ms p95={p95_tot:.2f}ms (palm p50={p50_palm:.2f}ms, pose p50={p50_pose:.2f}ms)")
        print(f"  AllSix    [ALL ]: Macro-F1={m_a6_all['macro_f1']:.4f} Acc={m_a6_all['acc']:.4f} NegFPR={m_a6_all['neg_fpr']:.4f} ({m_a6_all['neg_fp']}/{m_a6_all['neg_tot']})")
        print(f"  AllSix    [TEST]: Macro-F1={m_a6_test['macro_f1']:.4f} Acc={m_a6_test['acc']:.4f} NegFPR={m_a6_test['neg_fpr']:.4f}")
        print(f"  AllSix per-class F1: " + ", ".join(f"{k}={v:.3f}" for k, v in m_a6_all["per_class_f1"].items()))
        print(f"  CoreThree [ALL ]: Macro-F1={m_c3_all['macro_f1']:.4f} Acc={m_c3_all['acc']:.4f} NegFPR={m_c3_all['neg_fpr']:.4f} ({m_c3_all['neg_fp']}/{m_c3_all['neg_tot']})")
        print(f"  CoreThree [TEST]: Macro-F1={m_c3_test['macro_f1']:.4f} Acc={m_c3_test['acc']:.4f} NegFPR={m_c3_test['neg_fpr']:.4f}")

        summary[name] = {
            "latency_p50_ms": p50_tot,
            "latency_p95_ms": p95_tot,
            "palm_p50_ms": p50_palm,
            "pose_p50_ms": p50_pose,
            "all_six_all": m_a6_all,
            "all_six_test": m_a6_test,
            "core_three_all": m_c3_all,
            "core_three_test": m_c3_test,
        }

    out_json = data_dir.parent / "path_b_results.json"
    with open(out_json, "w", encoding="utf-8") as f:
        json.dump(summary, f, indent=2)
    print(f"\nSaved Path B results to {out_json}")


if __name__ == "__main__":
    main()
