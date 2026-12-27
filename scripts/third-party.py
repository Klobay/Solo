#!/usr/bin/env python3
"""Writes the licences of everything Solo ships to dist/THIRD-PARTY.txt."""
import json
import pathlib
import subprocess

root = pathlib.Path(__file__).resolve().parent.parent
command = ["cargo", "metadata", "--format-version=1", "--locked"]
for target in ("x86_64-pc-windows-gnu", "x86_64-unknown-linux-gnu"):
    command += ["--filter-platform", target]
data = json.loads(subprocess.check_output(command, cwd=root))
nodes = {n["id"]: n for n in data["resolve"]["nodes"]}
packages = {p["id"]: p for p in data["packages"]}

# Only what ends up in the program: no build or test helpers.
todo = [i for i, p in packages.items() if p["name"] in ("solo", "solo-setup")]
used = set()
while todo:
    package = todo.pop()
    if package in used:
        continue
    used.add(package)
    for dep in nodes[package]["deps"]:
        if any(k["kind"] is None for k in dep["dep_kinds"]):
            todo.append(dep["pkg"])

texts, listing = {}, []
for package in sorted((packages[i] for i in used), key=lambda p: p["name"]):
    if package["name"].startswith("solo"):
        continue
    name = f"{package['name']} {package['version']}"
    listing.append(f"{name}  ({package['license'] or 'see its licence file'})")
    folder = pathlib.Path(package["manifest_path"]).parent
    for file in sorted(folder.iterdir()):
        if file.is_file() and file.name.upper().startswith(("LICENSE", "LICENCE", "COPYING", "NOTICE")):
            texts.setdefault(file.read_text(encoding="utf-8", errors="replace").strip(), []).append(name)
font = (root / "assets/fonts/OFL.txt").read_text(encoding="utf-8").strip()
texts[font] = ["Inter typeface"]
texts[(root / "assets/icons/LICENSE").read_text(encoding="utf-8").strip()] = ["Lucide icons"]

line = "=" * 78
parts = [
    "Solo is built with the work of many others. Thank you.",
    "The interface uses Slint (https://slint.dev) under its royalty-free licence.\n"
    "Noise removal uses DeepFilterNet by Hendrik Schröter.",
    "\n".join(listing),
]
parts += [f"{line}\n{', '.join(sorted(set(names)))}\n{line}\n\n{text}" for text, names in texts.items()]
(root / "dist").mkdir(exist_ok=True)
(root / "dist/THIRD-PARTY.txt").write_text("\n\n".join(parts) + "\n", encoding="utf-8")
print(f"{len(listing)} packages, {len(texts)} licence texts")
