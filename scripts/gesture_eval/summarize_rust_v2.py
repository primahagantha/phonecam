"""Summarize native Rust LocalVisionEngine Path B + updated PureRust fallback results."""

import json
import os
import tempfile
from collections import Counter
from pathlib import Path

CLASSES_ALL6 = ["open_palm", "peace_v", "index_point", "shaka_call", "pinch_ok", "thumbs_up"]
CLASSES_CORE3 = ["open_palm", "peace_v", "shaka_call"]

SCRATCH = Path(
    os.environ.get(
        "PHONECAM_GESTURE_DATA_DIR",
        os.path.join(tempfile.gettempdir(), "phonecam-gesture-eval"),
    )
)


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
    f1s = {
        c: (2 * tp[c] / (2 * tp[c] + fp[c] + fn[c])) if (2 * tp[c] + fp[c] + fn[c]) > 0 else 0.0
        for c in classes
    }
    macro_f1 = sum(f1s.values()) / len(classes)
    acc = sum(
        1
        for yt, yp in zip(y_true, y_pred)
        if (yt if yt in classes else "none") == (yp if yp in classes else "none")
    ) / max(1, len(y_true))
    return {
        "macro_f1": macro_f1,
        "acc": acc,
        "neg_fpr": neg_fp / max(1, neg_tot),
        "neg_fp": neg_fp,
        "neg_tot": neg_tot,
        "per_class_f1": f1s,
    }


def main():
    res_path = SCRATCH / "rust_eval_v2_results.json"
    with open(res_path, encoding="utf-8") as f:
        rows = json.load(f)

    for tag, pred_key, classes in [
        ("Rust Path B ONNX (AllSix)", "pred_onnx_allsix", CLASSES_ALL6),
        ("Rust Path B ONNX (CoreThree)", "pred_onnx_core3", CLASSES_CORE3),
        ("Rust PureRust Fallback (AllSix)", "pred_purerust_allsix", CLASSES_ALL6),
    ]:
        for split_name, sub in [("ALL", rows), ("TEST", [r for r in rows if r["split"] == "test"])]:
            yt = [r["label"] for r in sub]
            yp = [r[pred_key] for r in sub]
            m = compute_metrics(yt, yp, classes)
            print(
                f"{tag} [{split_name:4s}]: Macro-F1={m['macro_f1']:.4f} Acc={m['acc']:.4f} "
                f"NegFPR={m['neg_fpr']:.4f} ({m['neg_fp']}/{m['neg_tot']})"
            )
            if split_name == "TEST":
                print("   TEST per-class F1:", ", ".join(f"{k}={v:.3f}" for k, v in m["per_class_f1"].items()))

    print("\nRust Path B TEST errors (AllSix):")
    for r in rows:
        if r["split"] == "test" and r["pred_onnx_allsix"] != r["label"]:
            print(
                f"  {r['id']:30s} true={r['label']:11s} ({r['subtype']:16s}) "
                f"pred={r['pred_onnx_allsix']:11s} conf={r['conf_onnx_allsix']:.2f}"
            )

    print("\nRust PureRust Fallback Hard-Negative FP breakdown (AllSix):")
    neg_rows = [r for r in rows if r["label"] == "none"]
    by_sub = {}
    for r in neg_rows:
        by_sub.setdefault(r["subtype"], []).append(r["pred_purerust_allsix"])
    for sub, preds in sorted(by_sub.items()):
        fp_cnt = sum(1 for p in preds if p != "none")
        top = Counter(p for p in preds if p != "none").most_common(3)
        print(f"  {sub:18s}: {fp_cnt:2d}/{len(preds):2d} FP ({100*fp_cnt/len(preds):5.1f}%) top={top}")


if __name__ == "__main__":
    main()
