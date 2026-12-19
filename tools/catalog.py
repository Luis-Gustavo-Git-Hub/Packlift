"""Refresh the desktop package index for Packlift's Toolbx images.

Run with python3 tools/catalog.py (requires bsdtar and PyYAML).
Only identifiers, package names and app names are included. APT and DNF
resolve and authenticate the actual packages at installation time.
"""
import gzip
import io
from pathlib import Path
import re
import subprocess
import urllib.request
import xml.etree.ElementTree as ET

import yaml

FEDORA = "https://dl.fedoraproject.org/pub/fedora/linux/releases/43/Everything/x86_64/os/Packages/a/appstream-data-43-3.fc43.noarch.rpm"
UBUNTU = "https://archive.ubuntu.com/ubuntu/dists/noble/{}/dep11/Components-amd64.yml.gz"


def read(url):
    with urllib.request.urlopen(url, timeout=60) as response:
        return response.read()


def fedora(data):
    with gzip.open(io.BytesIO(data)) as xml:
        for _, node in ET.iterparse(xml):
            if node.tag != "component":
                continue
            if node.get("type") in ("desktop", "desktop-application"):
                yield node.findtext("id"), node.findtext("pkgname"), node.findtext("name")
            node.clear()


def ubuntu(data):
    for app in yaml.load_all(gzip.decompress(data), Loader=yaml.CSafeLoader):
        if app.get("Type") == "desktop-application":
            yield app.get("ID"), app.get("Package"), app.get("Name", {}).get("C")


def save(rows):
    entries = set()
    for distro, apps in rows:
        for key, package, name in apps:
            if not key or not package or not name:
                continue
            if not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9.+_-]*", package):
                continue
            key = key.removesuffix(".desktop")
            if not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9.+_-]*", key):
                continue
            entries.add((distro, key, package, " ".join(name.split())))
    # Resolve legacy desktop filenames only when that package has a single
    # desktop entry in each distribution. Suites often expose several apps.
    canonical = {}
    by_package = {}
    for distro, key, package, _ in sorted(entries):
        by_package.setdefault(package, {}).setdefault(distro, []).append(key)
        if key.count(".") >= 2:
            canonical.setdefault(key.lower(), key)
    def identity(key, package):
        groups = by_package[package]
        if "." not in key and all(len(ids) == 1 for ids in groups.values()):
            key = next((ids[0] for ids in groups.values() if ids[0].count(".") >= 2), key)
        return canonical.get(key.lower(), key)

    entries = {(d, identity(k, p), p, n) for d, k, p, n in entries}
    out = Path(__file__).resolve().parents[1] / "data" / "desktop-packages.tsv"
    out.write_text("".join("\t".join(entry) + "\n" for entry in sorted(entries)), encoding="utf-8")


if __name__ == "__main__":
    xml = subprocess.check_output(
        ["bsdtar", "-xOf", "-", "./usr/share/swcatalog/xml/fedora.xml.gz"], input=read(FEDORA)
    )
    save([("fedora", fedora(xml))] + [
        ("ubuntu", ubuntu(read(UBUNTU.format(section)))) for section in ("main", "universe")
    ])
