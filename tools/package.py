"""Builds the programs for a release and packs them, with all licenses, into target/package.

Usage: python tools/package.py
"""

import hashlib
import json
import os
import pathlib
import re
import subprocess
import sys
import zipfile

ROOT = pathlib.Path(__file__).resolve().parent.parent
TARGET = "x86_64-pc-windows-gnu"
OUTPUT = ROOT / "target" / "package"
PROGRAMS = ["RustRipper.exe", "rustripper-cli.exe"]
DOCUMENTS = ["README.md", "README.vi.md", "LICENSE.md", "THIRD_PARTY.md", *(f"docs/{file.name}" for file in sorted((ROOT / "docs").glob("*.md")))]
LICENSE_NAME = re.compile(r"^(licen[sc]e|copying|notice|unlicense|copyright|ofl|ufl)", re.IGNORECASE)


def build():
    """Local folders are replaced, otherwise the programs contain the name of the user."""
    cargo_home = pathlib.Path(os.environ.get("CARGO_HOME", pathlib.Path.home() / ".cargo"))
    folders = {cargo_home / "registry" / "src": "crates", ROOT: "rustripper", pathlib.Path.home(): "home"}
    # The last fitting replacement is used by rustc, so the longest folders come last.
    flags = [f"--remap-path-prefix={folder}={name}" for folder, name in sorted(folders.items(), key=lambda item: len(str(item[0])))]
    command = ["cargo", "build", "--release", "--locked", "-p", "rustripper", "--bins", "--target-dir", str(OUTPUT)]
    subprocess.run([*command, "--config", f"target.{TARGET}.rustflags={json.dumps(flags)}"], cwd=ROOT, check=True)
    return OUTPUT / "release"


def crates():
    """All crates from crates.io which are part of the programs."""
    command = ["cargo", "metadata", "--format-version", "1", "--locked", "--filter-platform", TARGET]
    metadata = json.loads(subprocess.run(command, cwd=ROOT, check=True, capture_output=True).stdout)
    packages = {package["id"]: package for package in metadata["packages"]}
    nodes = {node["id"]: node for node in metadata["resolve"]["nodes"]}
    waiting = [key for key, package in packages.items() if package["name"] == "rustripper"]
    found = set()
    while waiting:
        key = waiting.pop()
        if key not in found:
            found.add(key)
            waiting += [d["pkg"] for d in nodes[key]["deps"] if any(kind["kind"] is None for kind in d["dep_kinds"])]
    return sorted((packages[key] for key in found if packages[key]["source"]), key=lambda package: (package["name"], package["version"]))


def licenses():
    """The license texts of the crates. Equal texts are written once."""
    texts, without = {}, []
    for package in crates():
        name = f"{package['name']} {package['version']} ({package['license'] or 'see the text'})"
        folder = pathlib.Path(package["manifest_path"]).parent
        files = sorted(file for file in folder.rglob("*") if file.is_file() and LICENSE_NAME.match(file.name) and file.suffix not in (".rs", ".html"))
        for file in files:
            text = file.read_text(encoding="utf-8", errors="replace").replace("\r\n", "\n").strip()
            names = texts.setdefault(text, [])
            if name not in names:
                names.append(name)
        if not files:
            without.append(f"{name} {package['repository'] or ''}".strip())
    parts = ["Licenses of the crates in RustRipper. The Rust standard library is licensed under MIT or Apache-2.0."]
    parts += ["\n".join(names) + "\n\n" + text for text, names in texts.items()]
    if without:
        parts.append("These crates come without a license text:\n\n" + "\n".join(without))
    return f"\n\n{'=' * 80}\n\n".join(parts) + "\n"


def main():
    version = re.search(r'^version = "(.+)"$', (ROOT / "Cargo.toml").read_text(encoding="utf-8"), re.MULTILINE).group(1)
    folder = build()
    for name in PROGRAMS:
        content = (folder / name).read_bytes().lower()
        for private in {str(pathlib.Path.home()), str(ROOT)}:
            if any(form.lower().encode() in content for form in (private, private.replace("\\", "/"))):
                sys.exit(f"{name} contains a local folder")
    archive = OUTPUT / f"RustRipper-{version}.zip"
    with zipfile.ZipFile(archive, "w", zipfile.ZIP_DEFLATED, compresslevel=9) as file:
        for name in PROGRAMS:
            file.write(folder / name, name)
        for name in DOCUMENTS:
            file.write(ROOT / name, name)
        file.writestr("THIRD_PARTY_CRATES.txt", licenses())
    print(archive)
    print("size", archive.stat().st_size)
    print("sha256", hashlib.sha256(archive.read_bytes()).hexdigest())


if __name__ == "__main__":
    main()
