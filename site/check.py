"""Check static links, demo assets and release URLs without a network connection."""

import argparse
import hashlib
import json
import re
from collections import Counter
import tomllib
from html.parser import HTMLParser
from pathlib import Path
from urllib.parse import urljoin, urlsplit

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("--release", action="store_true", help="also check the generated plugin registry")
args = parser.parse_args()

ROOT = Path(__file__).resolve().parent.parent
PUBLIC = ROOT / "site/public"
ORIGIN = "https://zeile.nheer.com/"
VERSION = tomllib.loads((ROOT / "Cargo.toml").read_text())["workspace"]["package"]["version"]
TAG = f"v{VERSION}"
ARCHIVE = f"zeile-{TAG}-x86_64-unknown-linux-gnu.tar.gz"


DOWNLOADS = (ARCHIVE, f"Zeile-{VERSION}-1.zip", f"zeile-{TAG}-aarch64-apple-darwin.tar.gz", "SHA256SUMS")


class Page(HTMLParser):
    def __init__(self, path):
        super().__init__()
        self.ids = set()
        self.links = []
        self.cards = []
        self.filters = {}
        self.feed(path.read_text())
        self.close()

    def handle_starttag(self, tag, attrs):
        values = dict(attrs)
        if "gal-card" in values.get("class", "").split():
            self.cards.append(values)
        for key in ("category", "perm", "source"):
            if option := values.get(f"data-filter-{key}"):
                self.filters.setdefault(key, set()).add(option)
        if key := values.get("id"):
            assert key not in self.ids, f"Duplicate id {key}"
            self.ids.add(key)
        for key in ["href", "src", "poster"]:
            if target := values.get(key):
                self.links.append(target)
        if tag == "img":
            assert "alt" in values, f"Missing alt text for {values.get('src')}"
        if values.get("property") == "og:image":
            self.links.append(values["content"])
        if shot := values.get("data-shot"):
            self.links.extend([values.get("data-image", f"/assets/v08/{shot}.webp"), "/docs/#" + values["data-guide"]])


def check_link(source, target):
    url = urlsplit(urljoin(urljoin(ORIGIN, source), target))
    if url.hostname != urlsplit(ORIGIN).hostname:
        assert url.scheme == "https", target
        return
    path = PUBLIC / url.path.lstrip("/")
    if path.is_dir():
        path /= "index.html"
    assert path.is_file(), f"{source} links to missing {target}"
    if url.fragment:
        assert url.fragment in pages[path].ids, f"{source} links to missing {target}"


assert (PUBLIC / "docs" / TAG / "search.json").is_file(), "Generate the docs with mise run site-build"
pages = {path: Page(path) for path in PUBLIC.rglob("*.html")}
for path, page in pages.items():
    for target in page.links:
        check_link(str(path.relative_to(PUBLIC)), target)
for css in PUBLIC.rglob("*.css"):
    for target in re.findall(r"url\(([^)]+)\)", css.read_text()):
        check_link(str(css.relative_to(PUBLIC)), target.strip("'\""))

gallery_path = PUBLIC / "gallery/index.html"
gallery = pages[gallery_path]
for field in ("category", "perm", "source"):
    options = {card[f"data-{field}"] for card in gallery.cards}
    assert options | {"all"} == gallery.filters[field], f"Gallery filters disagree with cards for {field}"
counts = Counter(card["data-category"] for card in gallery.cards)
counts["all"] = len(gallery.cards)
html = gallery_path.read_text()
labels = dict(re.findall(r'data-filter-category="([^"]+)"[^>]*>[^<]*<span>(\d+)</span>', html))
assert labels == {name: str(n) for name, n in counts.items()}, "Update the gallery category counts"
assert f"Browse {len(gallery.cards)} entries" in html, "Update the gallery entry count"
for target in gallery.links:
    if local := re.match(r"https://github.com/niklas-heer/zeile/(?:tree|blob)/main/([^?#]+)", target):
        assert (ROOT / local[1]).exists(), f"Missing gallery source for {target}"
# Every profile offered for download must match the editable sources in the release.
for name in ("engineer", "minimal", "research", "studio", "writer"):
    link = f"/environments/{name}.zeile-env.json"
    assert link in gallery.links, f"Missing environment download for {name}"
    bundle = json.loads((PUBLIC / link.lstrip("/")).read_text())
    assert bundle["name"] == name and bundle["version"] == 1
    assert bundle["format"] == "zeile-environment"
    assert set(bundle) == {"name", "version", "title", "format", "description", "files"}
    preset = ROOT / "presets/environments" / name
    files = {str(p.relative_to(preset)): p.read_text() for p in preset.rglob("*.mr")}
    for plugin in {"writer": ["pulse"], "engineer": ["structural_editing"],
                   "studio": ["drawing"], "research": ["task_board"]}.get(name, []):
        files[f"plugins/{plugin}.mr"] = (ROOT / f"examples/{plugin}/src/{plugin}.mr").read_text()
    assert bundle["files"] == files, f"Regenerate {name} with scripts/export-environments"

if args.release:
    # A missing or stale generated catalog would break clean installs after deploy.
    entries = json.loads((PUBLIC / "registry/v1.json").read_bytes())
    projects = {}
    for path in (ROOT / "examples").glob("*/zeile-plugin.toml"):
        manifest = tomllib.loads(path.read_text())
        if manifest.get("kind", "plugin") == "plugin":
            projects[manifest["name"]] = (path.parent, manifest)
    assert len(entries) == len(projects) > 0
    for entry in entries:
        bundle = entry["bundle"]
        name = bundle["manifest"]["name"]
        source, manifest = projects.pop(name)
        assert bundle["zeile_version"] == VERSION, f"Rebuild {name} with Zeile {VERSION}"
        assert bundle["manifest"]["version"] == manifest["version"], name
        assert entry["requires"] == manifest.get("requires", {}), name
        assert bundle["entry_sha256"] == hashlib.sha256((source / manifest["entry"]).read_bytes()).hexdigest(), name
        for item in bundle["files"]:
            path = (source / item["path"]).resolve()
            assert path.is_relative_to(source.resolve()) and path.is_file(), path
            assert hashlib.sha256(path.read_bytes()).hexdigest() == item["sha256"], path
    print(f"Verified {len(entries)} registry projects against the release sources.")

guides = [
    "README.md", f"docs/releases/{TAG}.md", "plugins/README.md",
    *[str(p.relative_to(ROOT)) for p in (ROOT / "docs").glob("*.md")],
    *[str(p.relative_to(ROOT)) for p in (ROOT / "examples").glob("*/README.md")],
]
for filename in guides:
    source = ROOT / filename
    for target in re.findall(r"\]\(([^)]+)\)", source.read_text()):
        if "://" in target:
            check_link("/", target)
        elif local := urlsplit(target).path:
            assert (source.parent / local).exists(), f"{filename} links to missing {target}"
for filename in ["README.md", "site/public/index.html", "site/public/docs/index.html"]:
    content = (ROOT / filename).read_text()
    for asset in DOWNLOADS:
        url = f"https://github.com/niklas-heer/zeile/releases/download/{TAG}/{asset}"
        assert url in content, f"Missing {asset} in {filename}"
    for ref in re.findall(r"/releases/(?:tag|download)/(v[0-9.]+)", content):
        assert ref == TAG, f"Stale {ref} in {filename}"
print(f"Verified {len(pages)} pages, {len(guides)} guides, assets and {TAG} release links.")
