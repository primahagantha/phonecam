"""Validate release metadata before builds. Emit manifests from final checksums."""
import json
import os
from pathlib import Path
import re
import sys
import tomllib


def validate(version, cargo, gradle, nsis, tag):
    if not re.fullmatch(r"\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?", version):
        raise ValueError("invalid version")
    major, minor, patch = map(int, version.split("-")[0].split("."))
    if (cargo != version or tag.removeprefix("v") != version
            or f'versionName = "{version}"' not in gradle
            or not re.search(rf'(?m)^\s*versionCode = {major*10000+minor*100+patch}\s*$', gradle)
            or f'"DisplayVersion" "{version}"' not in nsis
            or f'Setup-{version}.exe"' not in nsis):
        raise ValueError("tag, Cargo, Android, NSIS and release gate must agree")


def guard():
    gate = json.loads(Path("release-gate.json").read_text(encoding="utf-8-sig"))
    version = gate["version"]
    cargo = tomllib.loads(Path("Cargo.toml").read_text(encoding="utf-8-sig"))["workspace"]["package"]["version"]
    tag = os.getenv("REQUESTED_TAG") or version
    if os.getenv("GITHUB_REF_TYPE") == "tag":
        validate(version, cargo, Path("apps/android/app/build.gradle.kts").read_text(encoding="utf-8-sig"),
                 Path("scripts/installer.nsi").read_text(encoding="utf-8-sig"), os.environ["GITHUB_REF_NAME"])
    validate(version, cargo, Path("apps/android/app/build.gradle.kts").read_text(encoding="utf-8-sig"),
             Path("scripts/installer.nsi").read_text(encoding="utf-8-sig"), tag)
    return version


def manifests(version):
    root = Path("release-assets")
    hashes = {file: digest for digest, file in
              (line.split() for line in (root / "SHA256SUMS.txt").read_text(encoding="utf-8-sig").splitlines())}
    exe = f"PhoneCam-Setup-{version}.exe"
    portable = f"PhoneCam-v{version}-windows-x64.zip"
    base = f"https://github.com/{os.environ['GITHUB_REPOSITORY']}/releases/download/v{version}/"
    output = Path("release-manifests")
    output.mkdir(exist_ok=True)
    for path in Path("packaging/winget").glob("*.yaml"):
        text = re.sub(r"(?m)^PackageVersion: .+$", "PackageVersion: " + version, path.read_text(encoding="utf-8-sig"))
        text = re.sub(r"InstallerUrl: .+", "InstallerUrl: " + base + exe, text)
        text = re.sub(r"InstallerSha256: .+", "InstallerSha256: " + hashes[exe].upper(), text)
        text = re.sub(r"DisplayVersion: .+", "DisplayVersion: " + version, text)
        text = text.replace("DisplayName: PhoneCam", "DisplayName: CamWisp")
        text = text.replace("PackageName: PhoneCam", "PackageName: CamWisp").replace("Publisher: PhoneCam", "Publisher: CamWisp")
        (output / path.name).write_text(text, encoding="utf-8")
    scoop = json.loads(Path("packaging/scoop/phonecam.json").read_text(encoding="utf-8-sig"))
    scoop["bin"][0] = "camwisp.exe"
    scoop["shortcuts"][0] = ["camwisp.exe", "CamWisp"]
    scoop["version"] = version
    scoop["architecture"]["64bit"].update(url=base + portable, hash=hashes[portable])
    (output / "phonecam.json").write_text(json.dumps(scoop, indent=2))
    if not list(output.glob("*.installer.yaml")):
        raise ValueError("No WinGet installer manifest generated")
    obtainium = json.loads(Path("packaging/obtainium.json").read_text(encoding="utf-8-sig"))
    (output / "obtainium.json").write_text(json.dumps(obtainium, indent=2))
    pattern = json.loads(obtainium["additionalSettings"])["apkFilterRegEx"]
    for apk in ("PhoneCam.apk", "PhoneCam-arm64-v8a.apk", "PhoneCam-armeabi-v7a.apk", "PhoneCam-x86_64.apk"):
        if apk not in hashes or not re.fullmatch(pattern, apk):
            raise ValueError(apk)


if __name__ == "__main__":
    current = guard()
    if "--manifests" in sys.argv:
        manifests(current)
    print(current)
