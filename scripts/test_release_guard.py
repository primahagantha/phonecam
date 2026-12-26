import os
from pathlib import Path
import unittest
from unittest.mock import patch
from release_guard import guard, validate, manifests
import json
import shutil
import tempfile
from contextlib import chdir


class ReleaseTests(unittest.TestCase):
    def test_camwisp_identity(self):
        def read(path):
            return Path(path).read_text(encoding="utf-8")

        metadata = json.loads(read("website/compatibility.json"))
        self.assertEqual(metadata["product"], "CamWisp")
        self.assertEqual(metadata["repository"], "https://github.com/primahagantha/camwisp")
        self.assertEqual(metadata["windowsExecutable"], "camwisp.exe")
        self.assertEqual(metadata["cameraName"], "CamWisp Camera")
        launcher = read("dist/unpacked/run-portable.bat")
        self.assertIn('start "" "%~dp0camwisp.exe"', launcher)
        self.assertNotIn("phonecam.exe", launcher.lower())
        self.assertIn(metadata["cameraName"], read("dist/unpacked/README-QUICKSTART.txt"))
        self.assertIn('[[bin]]\nname = "camwisp"', read("crates/phonecam-app/Cargo.toml"))
        self.assertIn('name="app_name">CamWisp</string>', read("apps/android/app/src/main/res/values/strings.xml"))
        for path in ("native/virtual-camera/phonecam_vcam_register.cpp",
                     "native/virtual-camera/phonecam_virtual_camera.hpp",
                     "native/directshow-camera/phonecam_dshow_camera.hpp"):
            self.assertIn('FriendlyName = L"CamWisp Camera"', read(path))
        for page in ("README.md", "website/index.html"):
            self.assertIn("Your phone. Your webcam. Effortlessly.", read(page))
            self.assertIn(metadata["downloads"], read(page))
        self.assertIn(f'repository = "{metadata["repository"]}"', read("Cargo.toml"))
        self.assertIn('id="vision-controls"', read("website/docs.html"))

    def test_camwisp_display_names_and_legacy_cleanup(self):
        installer = Path("scripts/installer.nsi").read_text(encoding="utf-8")
        for protocol in ("TCP", "UDP"):
            self.assertIn(f'add rule name="CamWisp {protocol}"', installer)
            self.assertNotIn(f'add rule name="PhoneCam {protocol}"', installer)
            for brand in ("CamWisp", "PhoneCam"):
                self.assertEqual(installer.count(f'delete rule name="{brand} {protocol}"'), 2)
        for probe in ("probe_frame_dump.cpp", "probe_vcam_stream.cpp"):
            source = (Path("native/virtual-camera") / probe).read_text(encoding="utf-8")
            self.assertIn('L"CamWisp Camera"', source)
            self.assertIn('L"PhoneCam Camera"', source)
        for locale in ("values", "values-in"):
            strings = Path(f"apps/android/app/src/main/res/{locale}/strings.xml")
            self.assertNotIn("PhoneCam", strings.read_text(encoding="utf-8"))

    def test_windows_brand_assets(self):
        from verify_windows_payload import verify_icon
        icon = Path("assets/camwisp.ico").read_bytes()
        for path in ("assets/icon.ico", "dist/unpacked/icon.ico"):
            self.assertEqual(Path(path).read_bytes(), icon)
        installer = Path("scripts/installer.nsi").read_text(encoding="utf-8")
        for line in installer.splitlines():
            if "CreateShortcut " in line or '"DisplayIcon"' in line:
                self.assertIn(r"$INSTDIR\camwisp.ico", line)
        verify_icon(icon, icon)
        with self.assertRaises(ValueError):
            verify_icon(icon, b"missing resources")

    def test_setup_keeps_usb_optional(self):
        script = Path("scripts/installer.nsi").read_text(encoding="utf-8")
        core, usb = script.split('Section /o "Android USB tools (ADB)"')
        self.assertIn("MUI_PAGE_COMPONENTS", core)
        self.assertIn("IDRETRY check_running", core)
        for name in ("adb.exe", "AdbWinApi.dll", "AdbWinUsbApi.dll"):
            self.assertNotIn(name, core)
            self.assertIn(name, usb.split("SectionEnd")[0])
        for name in ("setup-welcome.bmp", "setup-header.bmp"):
            self.assertIn(name, core)
            self.assertTrue((Path("assets") / name).read_bytes().startswith(b"BM"))

    def test_no_example_or_mock_data_in_windows_payload(self):
        from verify_windows_payload import reject_simulation
        reject_simulation(["camwisp.exe"], b"MZ")
        for file in ["examples/ui_only.exe", r"debug\UI_ONLY.exe", "vision_replay.exe"]:
            with self.assertRaises(ValueError):
                reject_simulation([file], b"MZ")
        with self.assertRaises(ValueError):
            reject_simulation(["camwisp.exe"], b"MZ Simulated update. No download.")

    def test_current(self):
        with patch.dict(os.environ, {}, clear=True):
            tag = guard()
        with patch.dict(os.environ, {"REQUESTED_TAG": tag + ".0"}):
            with self.assertRaises(ValueError):
                guard()

    def test_each_source(self):
        args = ["1.2.3", "1.2.3", 'versionName = "1.2.3"\nversionCode = 10203',
                'Setup-1.2.3.exe"\n"DisplayVersion" "1.2.3"', "v1.2.3"]
        validate(*args)
        for index in range(len(args)):
            bad = args.copy()
            bad[index] = "9.0.0"
            with self.assertRaises(ValueError):
                validate(*bad)

    def test_manifests(self):
        version = guard()
        names = [f"CamWisp-Setup-{version}.exe", f"CamWisp-v{version}-windows-x64.zip",
                 "CamWisp.apk", "CamWisp-arm64-v8a.apk", "CamWisp-armeabi-v7a.apk", "CamWisp-x86_64.apk"]
        with tempfile.TemporaryDirectory() as directory:
            shutil.copytree("packaging", Path(directory) / "packaging")
            with chdir(directory), patch.dict(os.environ, GITHUB_REPOSITORY="org/demo"):
                Path("release-assets").mkdir()
                Path("release-assets/SHA256SUMS.txt").write_text("\n".join("b"*64+"  "+n for n in names))
                manifests(version)
                target = Path("release-manifests")
                manifest = next(target.glob("*.installer.yaml")).read_text(encoding="utf-8")
                self.assertIn("DisplayName: CamWisp", manifest)
                self.assertIn("DisplayVersion: "+version, manifest)
                self.assertIn("B"*64, manifest)
                self.assertEqual(json.loads((target/"phonecam.json").read_text())["bin"][0], "camwisp.exe")

    def test_publish_is_guarded(self):
        text = Path(".github/workflows/release.yml").read_text(encoding="utf-8")
        before, after = text.split("  publish-release:")
        self.assertNotIn("contents: write", before)
        for condition in ("needs.verify.result == 'success'", "inputs.force_release != true",
                          "inputs.allow_unsigned != true", "outputs.release_enabled == 'true'",
                          "target_commitish:"):
            self.assertIn(condition, after)


if __name__ == "__main__":
    unittest.main()
