import json
import re
import unittest
import xml.etree.ElementTree as ET
from pathlib import Path
from urllib.parse import urlsplit

from prepare_site import render

SITE = Path(__file__).resolve().parents[1] / "website"


class PagesTests(unittest.TestCase):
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
        self.release = dict(tag_name="v1.6.5", draft=False, prerelease=False, assets=[
            dict(name=name, size=12_345_678) for name in (
                "PhoneCam-Setup-1.6.5.exe", "PhoneCam-v1.6.5-windows-x64.zip",
                "PhoneCam-v1.6.5-linux-x64.tar.gz", "PhoneCam.apk",
                "PhoneCam-arm64-v8a.apk", "PhoneCam-armeabi-v7a.apk",
                "PhoneCam-x86_64.apk", "SHA256SUMS.txt"
            )
        ])

    def test_consistent_links_and_metadata(self):
        pages = render(SITE, self.release)
        home = pages["index.html"]
        self.assertNotIn("/download/v1.6.4/", home)
        self.assertIn('"softwareVersion": "1.6.5"', home)
        self.assertIn("benchmarks-v1.6.4.svg", home)
        self.assertIn("PhoneCam-Setup-1.6.5.exe", pages["docs.html"])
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
