#!/usr/bin/env python3
"""Writes Swarm/Licenses.txt: the notices of everything that's in the iPad app, from the sources
cargo has and from SwiftTerm. Run it after changing dependencies.

Usage: scripts/licenses.py <SwiftTerm's folder>    (Xcode: DerivedData/…/SourcePackages/checkouts/SwiftTerm)
"""
import json
import pathlib
import subprocess
import sys

here = pathlib.Path(__file__).resolve().parent.parent
meta = json.loads(subprocess.check_output(
    ["cargo", "metadata", "--format-version", "1", "--filter-platform", "aarch64-apple-ios"], cwd=here / "rust"))
packages = {p["id"]: p for p in meta["packages"]}
nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}

# What's linked: not what only builds or tests.
used, todo = set(), [meta["resolve"]["root"]]
while todo:
    id = todo.pop()
    if id in used:
        continue
    used.add(id)
    for dep in nodes[id]["deps"]:
        if any(k["kind"] is None for k in dep["dep_kinds"]):
            todo.append(dep["pkg"])

texts, missing = {}, []


def add(name, folder, license):
    files = sorted(f for f in folder.iterdir() if f.is_file() and f.name.upper().startswith(("LICENSE", "LICENCE", "COPYING", "NOTICE", "COPYRIGHT", "UNLICENSE")))
    if not files:
        missing.append(f"{name} ({license})")
    for f in files:
        text = f.read_text(errors="replace").strip()
        texts.setdefault(text, []).append(name)


for id in used:
    p = packages[id]
    if p["source"] is None:
        continue  # Swarm's own.
    add(f"{p['name']} {p['version']}", pathlib.Path(p["manifest_path"]).parent, p["license"] or "see its repository")
add("SwiftTerm", pathlib.Path(sys.argv[1]), "MIT")

parts = ["Swarm uses this software. The source of uniffi, which is under the Mozilla Public License 2.0, is at https://github.com/mozilla/uniffi-rs; it's unchanged."]
if missing:
    parts.append("Without a notice of their own, under the license named:\n" + "\n".join(sorted(missing)))
for text, names in sorted(texts.items(), key=lambda t: sorted(t[1])[0].lower()):
    parts.append(", ".join(sorted(names, key=str.lower)) + "\n\n" + text)
out = here / "Swarm" / "Licenses.txt"
out.write_text("\n\f\n".join(parts) + "\n")
print(f"{len(used)} packages, {len(texts)} texts, {len(missing)} without one, {out.stat().st_size // 1024} KB")
