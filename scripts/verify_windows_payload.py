"""Verify the final Windows installer and ZIP without launching their contents."""
from pathlib import Path
import struct
import subprocess
import sys
import tempfile
import zipfile


FILES = (
    "camwisp.exe", "phonecam-vcam-register.exe", "camwisp.ico", "PhoneCam.apk",
    "PhoneCamDirectShowCam.dll", "PhoneCamVirtualCamera.dll",
    "models/onnxruntime.dll", "models/yunet.onnx", "models/selfie_segmenter.onnx",
    "models/palm_detection_mediapipe_2023feb.onnx",
    "models/handpose_estimation_mediapipe_2023feb.onnx",
)


def verify_icon(icon, executable):
    reserved, kind, count = struct.unpack_from("<HHH", icon)
    if (reserved, kind) != (0, 1) or count < 1:
        raise ValueError("Not a Windows icon")
    sizes = set()
    for i in range(count):
        width, height, size, offset = struct.unpack_from("<BB6xII", icon, 6 + i * 16)
        if width != height or not size or offset + size > len(icon):
            raise ValueError("Invalid icon frame")
        if icon[offset:offset + size] not in executable:
            raise ValueError(f"Missing embedded CamWisp icon at {width or 256}px")
        sizes.add(width or 256)
    if not {16, 24, 32, 48, 64, 128, 256}.issubset(sizes):
        raise ValueError("Incomplete Windows icon sizes")


def reject_simulation(paths, desktop):
    for path in paths:
        leaf = path.replace(chr(92), "/").rsplit("/", 1)[-1].lower()
        if leaf.startswith(("ui_only", "ui-only", "vision_replay")):
            raise ValueError("Test fixture in Windows package")
    if any(marker in desktop for marker in (
        b"Simulated update. No download.", b"fullscreen simulation",
        b"Camera (NVIDIA Broadcast)", b"open CamWisp UI",
    )):
        raise ValueError("UI example compiled into desktop executable")


def verify(installer, portable):
    with tempfile.TemporaryDirectory() as directory, zipfile.ZipFile(portable) as archive:
        root = Path(directory)
        subprocess.run(["7z", "x", "-y", f"-o{root}", installer, *FILES], check=True)
        entries = {name.replace(chr(92), "/"): name for name in archive.namelist()}
        for name in FILES:
            data = (root / name).read_bytes()
            if not data or archive.read(entries[name]) != data:
                raise ValueError(f"Empty or mismatched payload: {name}")
        icon = Path("assets/camwisp.ico").read_bytes()
        if (root / "camwisp.ico").read_bytes() != icon:
            raise ValueError("Stale Windows icon")
        desktop = (root / "camwisp.exe").read_bytes()
        listing = subprocess.run(["7z", "l", "-slt", installer], check=True, stdout=subprocess.PIPE)
        files = [line[7:] for line in listing.stdout.decode(errors="replace").splitlines()
                 if line.startswith("Path = ")]
        reject_simulation([*entries, *files], desktop)
        verify_icon(icon, desktop)
        print(f"Verified {len(FILES)} installer and portable files, including embedded icons")


if __name__ == "__main__":
    verify(*sys.argv[1:])
