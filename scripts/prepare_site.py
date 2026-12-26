"""Bind Pages downloads to a single complete, published GitHub release."""
import json
import re
import sys
from pathlib import Path


def render(site, release):
    tag = release["tag_name"]
    if release["draft"] or release["prerelease"] or not re.fullmatch(r"v\d+\.\d+\.\d+", tag):
        raise ValueError("Expected a published stable release")
    version = tag[1:]
    sizes = {a["name"]: a["size"] for a in release["assets"]}
    brand = "CamWisp" if "CamWisp.apk" in sizes else "PhoneCam"
    pages = {}
    seen = set()

    def download(match):
        name = match[2].replace(old, version)
        if sizes.get(name, 0) <= 0:
            raise ValueError(f"Missing release asset: {name}")
        seen.add(name)
        return f'{match[1]}{tag}/{name}"' + re.sub(
            r"[\d.]+ MB", f"{sizes[name] / 1_000_000:.1f} MB", match[3]
        )

    for file in ("index.html", "docs.html"):
        page = (site / file).read_text(encoding="utf-8")
        page = re.sub(r"(?:PhoneCam|CamWisp)(?=-Setup-|-v(?:\d|&lt;)|-arm|-x86|\.apk)", brand, page)
        old = re.search(r'id="nav-version-text">v([\d.]+)<', page)[1]
        page = re.sub(r'(/releases/download/)v[\d.]+/([^"]+)"(.*?</a>)', download, page, flags=re.S)
        for prefix in ('"softwareVersion": "', 'id="nav-version-text">v',
                       'id="download-version-text">v', brand + '-Setup-', brand + '-v'):
            page = page.replace(prefix + old, prefix + version)
        pages[file] = page
    if len(seen) != 8 or "SHA256SUMS.txt" not in seen:
        raise ValueError("Expected seven packages and checksums")
    return pages


if __name__ == "__main__":
    site = Path("website")
    for file, html in render(site, json.loads(Path(sys.argv[1]).read_text(encoding="utf-8"))).items():
        (site / file).write_text(html, encoding="utf-8")
