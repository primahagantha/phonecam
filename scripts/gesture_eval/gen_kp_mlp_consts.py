"""Emit Rust const arrays for the 8 KB 21-keypoint MLP classifier."""

import json
import os
import tempfile
from pathlib import Path

SCRATCH = Path(
    os.environ.get(
        "PHONECAM_GESTURE_DATA_DIR",
        os.path.join(tempfile.gettempdir(), "phonecam-gesture-eval"),
    )
)


def fmt(arr):
    return "[" + ", ".join(f"{x:.7f}" for x in arr) + "]"


def main():
    w = json.loads((SCRATCH / "keypoint_mlp_weights.json").read_text(encoding="utf-8"))
    in_dim = w["in_dim"]
    hid_dim = w["hidden_dim"]
    lines = [
        f"const KP_FEATURES: usize = {in_dim};",
        f"const KP_HIDDEN: usize = {hid_dim};",
        f"const KP_MEAN: [f32; KP_FEATURES] = {fmt(w['mean'])};",
        f"const KP_STD: [f32; KP_FEATURES] = {fmt(w['std'])};",
        "const KP_W1: [[f32; KP_HIDDEN]; KP_FEATURES] = [",
    ]
    for r in w["W1"]:
        lines.append(f"    {fmt(r)},")
    lines.append("];")
    lines.append(f"const KP_B1: [f32; KP_HIDDEN] = {fmt(w['b1'])};")
    lines.append("const KP_W2: [[f32; N_CLASSES]; KP_HIDDEN] = [")
    for r in w["W2"]:
        lines.append(f"    {fmt(r)},")
    lines.append("];")
    lines.append(f"const KP_B2: [f32; N_CLASSES] = {fmt(w['b2'])};")
    out_path = SCRATCH / "kp_mlp_consts.rs"
    out_path.write_text("\n".join(lines) + "\n", encoding="utf-8")
    print(f"Wrote {out_path} ({len(lines)} lines)")


if __name__ == "__main__":
    main()
