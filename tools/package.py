"""Builds the programs for a release and packs them, with all licenses, into target/package.

Usage: python tools/package.py [platform]

The platform is one of the names in PLATFORMS, and the one of this computer if it is missing. The names of the archives are
also in crates/rustripper/src/update.rs, because the program looks for the one with its own kind.
"""

import hashlib
import json
import os
import pathlib
import platform
import plistlib
import re
import shutil
import subprocess
import sys
import tarfile
import zipfile

ROOT = pathlib.Path(__file__).resolve().parent.parent
OUTPUT = ROOT / "target" / "package"
# The target of Rust and the end of the name of the archive
PLATFORMS = {
    "windows-x64": ("x86_64-pc-windows-gnu", ".zip"),
    "windows-x86": ("i686-pc-windows-gnullvm", "-windows-x86.zip"),
    "windows-arm64": ("aarch64-pc-windows-gnullvm", "-windows-arm64.zip"),
    "macos-arm64": ("aarch64-apple-darwin", "-macos-arm64.zip"),
    "linux-x64": ("x86_64-unknown-linux-gnu", "-linux-x64.tar.gz"),
    "linux-x86": ("i686-unknown-linux-gnu", "-linux-x86.tar.gz"),
    "linux-arm64": ("aarch64-unknown-linux-gnu", "-linux-arm64.tar.gz"),
}
DOCUMENTS = ["README.md", "README.vi.md", "LICENSE.md", "THIRD_PARTY.md", *(f"docs/{file.name}" for file in sorted((ROOT / "docs").glob("*.md")))]
LICENSE_NAME = re.compile(r"^(licen[sc]e|copying|notice|unlicense|copyright|ofl|ufl)", re.IGNORECASE)


def this_platform():
    system = {"Windows": "windows", "Darwin": "macos", "Linux": "linux"}[platform.system()]
    return f"{system}-{'arm64' if platform.machine().lower() in ('arm64', 'aarch64') else 'x64'}"


def build(name):
    """Local folders are replaced, otherwise the programs contain the name of the user."""
    target = PLATFORMS[name][0]
    cargo_home = pathlib.Path(os.environ.get("CARGO_HOME", pathlib.Path.home() / ".cargo"))
    folders = {cargo_home / "registry" / "src": "crates", ROOT: "rustripper", pathlib.Path.home(): "home"}
    # The last fitting replacement is used by rustc, so the longest folders come last.
    flags = [f"--remap-path-prefix={folder}={name}" for folder, name in sorted(folders.items(), key=lambda item: len(str(item[0])))]
    command = ["cargo", "build", "--release", "--locked", "-p", "rustripper", "--bins", "--target-dir", str(OUTPUT)]
    if target.endswith("gnullvm"):
        flags.append("-Ctarget-feature=+crt-static")
    if name == "windows-x86":
        # The program can use 4 GB of memory instead of 2 GB.
        flags.append("-Clink-arg=-Wl,--large-address-aware")
    folder = OUTPUT
    if name != this_platform():
        command += ["--target", target]
        folder = OUTPUT / target
    subprocess.run([*command, "--config", f"target.{target}.rustflags={json.dumps(flags)}"], cwd=ROOT, check=True)
    ending = ".exe" if name.startswith("windows") else ""
    return [folder / "release" / f"{program}{ending}" for program in ("RustRipper", "rustripper-cli")]


def make_app(program, version):
    """The folder which macOS shows as a program. It is only signed for this computer, because there is no certificate."""
    app = OUTPUT / "RustRipper.app"
    shutil.rmtree(app, ignore_errors=True)
    (app / "Contents" / "MacOS").mkdir(parents=True)
    (app / "Contents" / "Resources").mkdir()
    shutil.copyfile(ROOT / "assets" / "logo.icns", app / "Contents" / "Resources" / "logo.icns")
    shutil.copy2(program, app / "Contents" / "MacOS" / "RustRipper")
    values = {
        "CFBundleName": "RustRipper",
        "CFBundleDisplayName": "RustRipper",
        "CFBundleIdentifier": "io.github.hoz17.rustripper",
        "CFBundleExecutable": "RustRipper",
        "CFBundleIconFile": "logo",
        "CFBundlePackageType": "APPL",
        "CFBundleShortVersionString": version,
        "CFBundleVersion": version,
        "LSMinimumSystemVersion": "11.0",
        "NSHighResolutionCapable": True,
    }
    (app / "Contents" / "Info.plist").write_bytes(plistlib.dumps(values))
    subprocess.run(["codesign", "--force", "--sign", "-", str(app)], check=True)
    return [file for file in sorted(app.rglob("*")) if file.is_file()]


def crates(target):
    """All crates from crates.io which are part of the programs."""
    command = ["cargo", "metadata", "--format-version", "1", "--locked", "--filter-platform", target]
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


def licenses(target):
    """The license texts of the crates. Equal texts are written once."""
    texts, without = {}, []
    for package in crates(target):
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


def read_document(name, version):
    """The text of a document. The archive has no pictures, so their addresses on the website are used."""
    pages = f"https://raw.githubusercontent.com/hoz17/RustRipper/{version}/"
    text = (ROOT / name).read_text(encoding="utf-8")
    return re.sub(r'(src="|]\()(assets|docs/images)/', lambda match: f"{match[1]}{pages}{match[2]}/", text)


def pack(archive, files, folder, texts):
    """`files` are the files with their names in the archive."""
    if archive.suffix == ".zip":
        with zipfile.ZipFile(archive, "w", zipfile.ZIP_DEFLATED, compresslevel=9) as file:
            for path, name in files:
                file.write(path, name)
            for name, text in texts.items():
                file.writestr(name, text)
        return
    with tarfile.open(archive, "w:gz", compresslevel=9) as file:

        def clean(info):
            info.uid = info.gid = 0
            info.uname = info.gname = ""
            info.mode = 0o755 if info.mode & 0o100 and "." not in info.name.rsplit("/", 1)[-1] else 0o644
            return info

        for path, name in files:
            file.add(path, f"{folder}/{name}", filter=clean)
        for name, text in texts.items():
            path = OUTPUT / "texts" / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(text.encode())
            file.add(path, f"{folder}/{name}", filter=clean)


def main():
    name = sys.argv[1] if len(sys.argv) > 1 else this_platform()
    target, ending = PLATFORMS[name]
    version = re.search(r'^version = "(.+)"$', (ROOT / "Cargo.toml").read_text(encoding="utf-8"), re.MULTILINE).group(1)
    programs = build(name)
    for program in programs:
        content = program.read_bytes().lower()
        for private in {str(pathlib.Path.home()), str(ROOT)}:
            if any(form.lower().encode() in content for form in (private, private.replace("\\", "/"))):
                sys.exit(f"{program.name} contains a local folder")
    files = [(program, program.name) for program in programs]
    if name.startswith("macos"):
        files = [(file, file.relative_to(OUTPUT).as_posix()) for file in make_app(programs[0], version)] + files[1:]
    texts = {document: read_document(document, version) for document in DOCUMENTS}
    archive = OUTPUT / f"RustRipper-{version}{ending}"
    pack(archive, files, f"RustRipper-{version}", texts | {"THIRD_PARTY_CRATES.txt": licenses(target)})
    print(archive)
    print("size", archive.stat().st_size)
    print("sha256", hashlib.sha256(archive.read_bytes()).hexdigest())


if __name__ == "__main__":
    main()
