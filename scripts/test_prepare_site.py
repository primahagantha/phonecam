import json
import re
import unittest
import xml.etree.ElementTree as ET
from pathlib import Path
from urllib.parse import urlsplit

from prepare_site import render

SITE = Path(__file__).resolve().parents[1] / "website"


class PagesTests(unittest.TestCase):
    def test_published_screenshots(self):
        home = (SITE / "index.html").read_text(encoding="utf-8")
        readme = (SITE.parent / "README.md").read_text(encoding="utf-8")
        deploy = (SITE.parent / ".github/workflows/pages.yml").read_text(encoding="utf-8")
        for page in (home, readme, deploy, (SITE / "docs.html").read_text(encoding="utf-8")):
            self.assertNotIn("camwisp-preview.png", page)
        for screen in ("desktop", "android", "android-camera"):
            path = f"assets/camwisp-{screen}.png"
            self.assertIn(path, readme)
            self.assertIn(path, deploy)
            self.assertIn(f'href="{path}"', home)
            self.assertIn(f'src="{path}"', home)
            data = (SITE.parent / path).read_bytes()
            self.assertEqual(data[:8], b"\x89PNG\r\n\x1a\n")
            width, height = (int.from_bytes(data[i:i+4], "big") for i in (16, 20))
            self.assertEqual(width > height, screen == "desktop")
            self.assertIn(f'width="{width}" height="{height}"', home)

    def test_discovery_and_local_links(self):
        urls = {node.text for node in ET.parse(SITE / "sitemap.xml").iterfind(".//{*}loc")}
        for file, kind in (("index.html", "SoftwareApplication"), ("docs.html", "TechArticle")):
            source = (SITE / file).read_text(encoding="utf-8")
            canonical = re.search(r'rel="canonical" href="([^"]+)"', source)[1]
            self.assertIn(canonical, urls)
            data = re.search(r'<script type="application/ld\+json">(.*?)</script>', source, re.S)
            self.assertEqual(json.loads(data[1])["@type"], kind)
            for href in re.findall(r'href="([^"]+)"', source):
                link = urlsplit(href)
                if link.scheme or link.netloc:
                    continue
                base = SITE.parent if link.path.startswith("assets/") else SITE
                target = base / (link.path or file)
                self.assertTrue(target.is_file(), href)
                if link.fragment:
                    self.assertIn(f'id="{link.fragment}"', target.read_text(encoding="utf-8"))
        self.assertEqual(json.loads((SITE / "compatibility.json").read_text(encoding="utf-8"))["product"], "CamWisp")
        self.assertIn("compatibility.json", (SITE / "llms.txt").read_text(encoding="utf-8"))

    def setUp(self):
        self.release = dict(tag_name="v1.6.6", draft=False, prerelease=False, assets=[
            dict(name=name, size=12_345_678) for name in (
                "CamWisp-Setup-1.6.6.exe", "CamWisp-v1.6.6-windows-x64.zip",
                "CamWisp-v1.6.6-linux-x64.tar.gz", "CamWisp.apk",
                "CamWisp-arm64-v8a.apk", "CamWisp-armeabi-v7a.apk",
                "CamWisp-x86_64.apk", "SHA256SUMS.txt"
            )
        ])

    def test_consistent_links_and_metadata(self):
        pages = render(SITE, self.release)
        home = pages["index.html"]
        self.assertNotIn("/download/v1.6.4/", home)
        self.assertIn('"softwareVersion": "1.6.6"', home)
        self.assertIn("benchmarks-v1.6.4.svg", home)
        self.assertIn("CamWisp-Setup-1.6.6.exe", pages["docs.html"])
        self.assertEqual(home.count("12.3 MB"), 11)

    def test_missing_asset(self):
        self.release["assets"].pop()
        with self.assertRaises(ValueError):
            render(SITE, self.release)

    def test_unpublished(self):
        for field in ("draft", "prerelease"):
            with self.assertRaises(ValueError):
                render(SITE, {**self.release, field: True})


if __name__ == "__main__":
    unittest.main()
