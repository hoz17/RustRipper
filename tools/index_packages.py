"""Writes the list of packages which RustRipper can recognize in games: crates/ripper-code/data/packages.json.gz

    python tools/index_packages.py [<package>...]

It downloads the versions of the packages below from the registries of Unity and OpenUPM and keeps the names in their code. That is
some gigabytes, but nothing is downloaded twice: what was read is kept in target/packages. Only the given packages are looked up
again if there are any. Run it before a release, so that new versions are known.
"""

import collections
import concurrent.futures
import gzip
import io
import json
import os
import pathlib
import posixpath
import re
import struct
import subprocess
import sys
import tarfile

ROOT = pathlib.Path(__file__).resolve().parent.parent
CACHE = ROOT / "target" / "packages"
OUTPUT = ROOT / "crates" / "ripper-code" / "data" / "packages.json.gz"
REGISTRIES = {"unity": "https://packages.unity.com/", "openupm": "https://package.openupm.com/"}
# How many versions of a package are read, starting with the newest, for the most common ones and for others
VERSIONS = 32
OTHER_VERSIONS = 10
# How many of each main version are read too, because older versions of Unity need older packages
MAIN_VERSIONS = 3

UNITY = """
2d.animation 2d.aseprite 2d.common 2d.ik 2d.path 2d.pixel-perfect 2d.psdimporter 2d.spriteshape 2d.tilemap.extras adaptiveperformance
adaptiveperformance.google.android addressables ads ads.ios-support ai.inference ai.navigation analytics animation.rigging barracuda
behavior cinemachine cloud.draco cloud.gltfast cloud.ktx collections entities entities.graphics formats.alembic inputsystem jobs
localization logging mathematics memoryprofiler mobile.notifications multiplayer.tools multiplayer.widgets netcode netcode.gameobjects
nuget.newtonsoft-json physics postprocessing probuilder profiling.core properties properties.ui purchasing recorder remote-config
remote-config-runtime render-pipelines.core render-pipelines.universal rendering.hybrid scriptablebuildpipeline sentis serialization
services.analytics services.authentication services.ccd.management services.cloudcode services.cloudsave services.core services.deployment
services.economy services.friends services.leaderboards services.levelplay services.lobby services.matchmaker services.moderation
services.multiplay services.multiplayer services.playeraccounts services.push-notifications services.qos services.relay services.tooling
services.vivox services.wire shadergraph splines textmeshpro timeline transport ui vectorgraphics visualeffectgraph visualscripting
xr.arcore xr.arfoundation xr.arkit xr.arsubsystems xr.compositionlayers xr.core-utils xr.hands xr.interaction.toolkit xr.legacyinputhelpers
xr.management xr.oculus xr.openxr
""".split()

# Only packages which their own authors publish, not the copies which others have made of them
OPENUPM = """
com.alelievr.node-graph-processor com.annulusgames.alchemy com.annulusgames.lit-motion com.annulusgames.lit-motion.animation
com.atteneder.gltfast com.browar.editor-toolbox com.coffee.composite-canvas-renderer com.coffee.softmask-for-ugui com.coffee.ui-effect
com.coffee.ui-material-property-injector com.coffee.ui-particle com.coffee.unmask com.cysharp.magiconion com.cysharp.memorypack
com.cysharp.messagepipe com.cysharp.messagepipe.vcontainer com.cysharp.r3 com.cysharp.runtimeunittesttoolkit com.cysharp.unitask
com.cysharp.yetanotherhttphandler com.cysharp.zlogger com.cysharp.zstring com.dbrizov.naughtyattributes com.gameanalytics.sdk
com.gilzoide.key-value-store com.gilzoide.lottie-player com.gilzoide.sqlite-net com.google.ads.mobile com.google.android.appbundle
com.google.external-dependency-manager com.google.play.appupdate com.google.play.assetdelivery com.google.play.common com.google.play.core
com.google.play.instant com.google.play.integrity com.google.play.review com.gustavopsantos.reflex com.harumak.unitydebugsheet
com.harumak.unityscreennavigator com.inspiaaa.unityhfsm com.kyrylokuzyk.primetween com.mackysoft.navigathena
com.mackysoft.serializereference-extensions com.neuecc.unirx com.solidalloy.type-references com.svermeulen.extenject com.tayx.graphy
com.vrmc.gltf com.vrmc.univrm com.vrmc.vrm com.yasirkula.ingamedebugconsole com.yasirkula.nativecamera com.yasirkula.nativefilepicker
com.yasirkula.nativegallery com.yasirkula.nativeshare com.yasirkula.runtimeinspector com.yasirkula.simplefilebrowser io.appmetrica.analytics
jillejr.newtonsoft.json-for-unity jillejr.newtonsoft.json-for-unity.converters jp.hadashikick.vcontainer me.qiankanglai.loopscrollrect
net.tnrd.serializableinterface
""".split()

COMMON = """
com.unity.addressables com.unity.ads com.unity.ai.navigation com.unity.analytics com.unity.cinemachine com.unity.collections
com.unity.inputsystem com.unity.localization com.unity.mathematics com.unity.mobile.notifications com.unity.netcode.gameobjects
com.unity.nuget.newtonsoft-json com.unity.postprocessing com.unity.purchasing com.unity.remote-config com.unity.scriptablebuildpipeline
com.unity.services.analytics com.unity.services.core com.unity.splines com.unity.textmeshpro com.unity.timeline com.unity.transport
com.unity.visualscripting com.coffee.ui-effect com.coffee.ui-material-property-injector com.coffee.ui-particle com.cysharp.r3
com.cysharp.unitask com.google.play.common com.google.play.core com.google.play.review com.neuecc.unirx com.yasirkula.ingamedebugconsole
io.appmetrica.analytics jp.hadashikick.vcontainer
""".split()

# This one is large, and most of its code is native. `packages.rs` knows its assemblies.
LEFT_OUT = {"com.unity.burst"}

# Comments, texts and characters
TOKEN = re.compile(r"""//[^\n]*|/\*.*?\*/|@"(?:[^"]|"")*"|"(?:[^"\\\n]|\\.)*"|'(?:[^'\\\n]|\\.)+'""", re.S)
PART = re.compile(r"@?[^\W\d]\w*|[^\s\w]")
TYPE = re.compile(r"\b(?:class|struct|enum|interface|record)\s+@?(\w+)|\bdelegate\s+[^;({]*?\b(\w+)\s*(?:<[^;({]*>)?\s*\(")
NAMESPACE = re.compile(r"\bnamespace\s+([\w.]+)")
STABLE = re.compile(r"\d+\.\d+\.\d+")
# After these words comes something which is used, not declared.
USES = set("await base case else goto in is as nameof new not or and out return sizeof throw typeof using var when where yield namespace".split())


def download(url):
    # Some connections stop without an end.
    command = "curl -sSfL --retry 6 --retry-all-errors --retry-delay 1 --connect-timeout 10 --speed-limit 100000 --speed-time 8".split()
    command.append(url)
    return subprocess.run(command, capture_output=True, check=True).stdout


def declared_names(code):
    """The names which can be declared in C# code. There are more than that, but none is missing."""
    result = set()
    before = ";"
    for part in PART.findall(code):
        if part[0] == "@" or part[0].isalpha() or part[0] == "_":
            part = part.lstrip("@")
            if before not in USES and (before in ">]?,{)*" or before[0].isalpha() or before[0] == "_"):
                result.add(part)
        before = part
    return result


def names_of_library(data):
    """The names of the types, fields, methods and parameters in a .NET library, and those of the types"""
    # Libraries which work with metadata can also have this mark somewhere else.
    starts = (m.start() for m in re.finditer(rb"BSJB\x01\x00\x01\x00\x00\x00\x00\x00[\x04-\xff]\x00\x00\x00v", data))
    start = next(starts, None)
    if start is None:
        return set(), set()
    position = start + 16 + struct.unpack_from("<I", data, start + 12)[0]
    count = struct.unpack_from("<H", data, position + 2)[0]
    position += 4
    streams = {}
    for _ in range(count):
        offset, _ = struct.unpack_from("<II", data, position)
        end = data.index(b"\0", position + 8)
        streams[data[position + 8 : end].decode()] = start + offset
        position += 8 + (end - position - 8 + 4) // 4 * 4
    tables = streams["#~"]
    sizes = data[tables + 6]
    valid = struct.unpack_from("<Q", data, tables + 8)[0]
    position = tables + 24
    rows = [0] * 64
    for table in range(64):
        if valid >> table & 1:
            rows[table] = struct.unpack_from("<I", data, position)[0]
            position += 4
    text, guid, blob = (4 if sizes >> bit & 1 else 2 for bit in range(3))
    index = lambda bits, *targets: 4 if max(rows[t] for t in targets) >= 1 << (16 - bits) else 2
    # The size of a row, and where its name is
    layouts = [
        (0x00, 2 + text + 3 * guid, None),
        (0x01, index(2, 0x00, 0x1A, 0x23, 0x01) + 2 * text, None),
        (0x02, 4 + 2 * text + index(2, 0x02, 0x01, 0x1B) + index(0, 0x04) + index(0, 0x06), 4),
        (0x03, index(0, 0x04), None),
        (0x04, 2 + text + blob, 2),
        (0x05, index(0, 0x06), None),
        (0x06, 8 + text + blob + index(0, 0x08), 8),
        (0x07, index(0, 0x08), None),
        (0x08, 4 + text, 4),
    ]
    names, types = set(), set()
    for table, size, place in layouts:
        for row in range(rows[table] if place is not None else 0):
            at = streams["#Strings"] + int.from_bytes(data[position + row * size + place :][:text], "little")
            name = data[at : data.index(b"\0", at)].decode("utf-8", "replace")
            name = re.sub(r"^(get|set|add|remove)_|`\d+$", "", name)
            names.add(name)
            if table == 0x02:
                types.add(name)
        position += rows[table] * size
    return names, types


def read_version(data):
    """The assemblies in the archive of a package, without those for the editor and for tests"""
    files = {}
    with tarfile.open(fileobj=io.BytesIO(data)) as archive:
        for member in archive:
            parts = member.name.split("/")[1:]
            # Unity ignores such folders.
            if not member.isfile() or any(p.endswith("~") or p.startswith(".") for p in parts):
                continue
            if re.search(r"\.(cs|asmdef|asmref|dll)(\.meta)?$", member.name):
                files["/".join(parts)] = archive.extractfile(member).read()
    text = lambda name: files[name].decode("utf-8-sig", "replace")

    def guid(name):
        found = re.search(r"^guid: *([0-9a-f]{32})", text(name + ".meta"), re.M) if name + ".meta" in files else None
        return found and found[1]

    def definition(name):
        try:
            return json.loads(text(name))
        except ValueError:
            return {}

    owners, others, guids = {}, {""}, {}
    for name in files:
        if name.endswith(".asmdef"):
            value = definition(name)
            assembly = value.get("name", "")
            owners[posixpath.dirname(name)] = assembly
            guids[guid(name)] = assembly
            is_test = "UNITY_INCLUDE_TESTS" in value.get("defineConstraints", []) or "TestAssemblies" in value.get("optionalUnityReferences", [])
            if value.get("includePlatforms") == ["Editor"] or is_test:
                others.add(assembly)
    for name in files:
        if name.endswith(".asmref"):
            reference = definition(name).get("reference", "")
            owners[posixpath.dirname(name)] = guids.get(reference[5:], "") if reference.startswith("GUID:") else reference
    empty = lambda: {"types": set(), "names": set(), "scripts": {}}
    result = {name: empty() for name in set(owners.values()) - others}
    for name in files:
        if name.endswith(".dll") and not re.search(r"/(Editor|Tests|Plugins/Editor)/", "/" + name):
            names, types = names_of_library(files[name])
            if names:
                part = result.setdefault(posixpath.basename(name)[:-4], empty())
                part["names"] |= names
                part["types"] |= types
        if not name.endswith(".cs"):
            continue
        folder = posixpath.dirname(name)
        while folder and folder not in owners:
            folder = posixpath.dirname(folder)
        part = result.get(owners.get(folder))
        if part is None:
            continue
        code = TOKEN.sub(lambda m: " " if m[0][0] == "/" else '""', text(name))
        types = {a or b for a, b in TYPE.findall(code)}
        part["types"] |= types
        part["names"] |= declared_names(code) | types
        script = guid(name)
        for namespace in set(NAMESPACE.findall(code)) or {""}:
            for of in types if script else ():
                # Usually the file has the name of the script.
                if of == posixpath.basename(name)[:-3] or f"{namespace}.{of}" not in part["scripts"]:
                    part["scripts"][f"{namespace}.{of}"] = script
    return {name: {k: sorted(v) if isinstance(v, set) else v for k, v in part.items()} for name, part in result.items()}


def read_cached(job):
    package, version, url = job
    path = CACHE / f"{package}@{version}.json.gz"
    if not path.exists():
        try:
            value = read_version(download(url))
        except (subprocess.CalledProcessError, OSError, ValueError, struct.error, tarfile.TarError, KeyError) as error:
            return job, f"{type(error).__name__}: {error}"[:200]
        temporary = path.with_suffix(f".{os.getpid()}")
        with gzip.open(temporary, "wt", encoding="utf-8") as file:
            json.dump(value, file)
        temporary.replace(path)
    return job, None


def order(version):
    numbers, _, preview = version.partition("-")
    return [int(n) for n in numbers.split(".")], not preview, [int(n) for n in re.findall(r"\d+", preview)]


def list_versions(job):
    registry, package = job
    path = CACHE / f"{package}.json"
    if not path.exists() or package in sys.argv[1:] or len(sys.argv) == 1:
        try:
            versions = json.loads(download(REGISTRIES[registry] + package))["versions"]
        except subprocess.CalledProcessError:
            return registry, package, {}
        keep = lambda v: {"url": v["dist"]["tarball"], "unity": v.get("unity", ""), "dependencies": sorted(v.get("dependencies") or {})}
        path.write_text(json.dumps({name: keep(v) for name, v in versions.items()}))
    versions = json.loads(path.read_text())
    chosen = sorted((v for v in versions if STABLE.fullmatch(v)), key=order) or sorted(versions, key=order)
    count = VERSIONS if package in COMMON else OTHER_VERSIONS
    of_main = {}
    for version in chosen:
        of_main.setdefault(order(version)[0][0], []).append(version)
    last = {v for group in of_main.values() for v in group[-MAIN_VERSIONS:]}
    return registry, package, {v: versions[v] for v in chosen if v in last or v in chosen[-count:]}


def by_versions(values):
    """Groups values by the versions which have them. Each group is a number with one bit for each version."""
    masks = collections.defaultdict(int)
    for index, names in enumerate(values):
        for name in names:
            masks[name] |= 1 << index
    groups = collections.defaultdict(list)
    for name, mask in masks.items():
        groups[mask].append(name)
    return {f"{mask:x}": " ".join(sorted(names)) for mask, names in sorted(groups.items())}


def describe(registry, versions, contents):
    result = {"registry": registry, "versions": " ".join(versions)}
    result["unity"] = by_versions([[v["unity"]] if v["unity"] else [] for v in versions.values()])
    result["dependencies"] = by_versions([[d for d in v["dependencies"] if not d.startswith("com.unity.modules.")] for v in versions.values()])
    result["assemblies"] = {}
    for assembly in sorted({name for content in contents for name in content}):
        parts = [content.get(assembly) for content in contents]
        scripts = [[f"{name}={guid}" for name, guid in part["scripts"].items()] if part else [] for part in parts]
        names = [set(part["names"]) - set(part["types"]) if part else [] for part in parts]
        result["assemblies"][assembly] = {
            "in": f"{sum(1 << i for i, part in enumerate(parts) if part is not None):x}",
            "types": by_versions([part["types"] if part else [] for part in parts]),
            "names": by_versions(names),
            "scripts": by_versions(scripts),
        }
    return result


def main():
    CACHE.mkdir(parents=True, exist_ok=True)
    wanted = [("unity", "com.unity." + name) for name in UNITY] + [("openupm", name) for name in OPENUPM]
    packages = {}
    # Packages also need others which are not in the list.
    while wanted:
        with concurrent.futures.ThreadPoolExecutor(10) as pool:
            found = {package: (registry, versions) for registry, package, versions in pool.map(list_versions, wanted)}
        packages.update(found)
        needed = {d for _, versions in found.values() for v in versions.values() for d in v["dependencies"]}
        needed = sorted(d for d in needed - set(packages) - LEFT_OUT if not d.startswith("com.unity.modules."))
        wanted = [("unity" if name.startswith("com.unity.") else "openupm", name) for name in needed]
    print("not found:", " ".join(name for name, (_, versions) in sorted(packages.items()) if not versions))
    jobs = [(name, version, v["url"]) for name, (_, versions) in packages.items() for version, v in versions.items()]
    failed = set()
    # Most of the time is spent with waiting for the registries.
    with concurrent.futures.ProcessPoolExecutor(max(1, (os.cpu_count() or 3) - 2)) as pool:
        for count, done in enumerate(concurrent.futures.as_completed([pool.submit(read_cached, job) for job in jobs])):
            (name, version, _), problem = done.result()
            if problem:
                failed.add((name, version))
                print(f"{name} {version}: {problem}", flush=True)
            if count % 200 == 0:
                print(f"{count} of {len(jobs)}", flush=True)
    result = {}
    for name, (registry, versions) in sorted(packages.items()):
        versions = {v: value for v, value in versions.items() if (name, v) not in failed}
        contents = [json.loads(gzip.open(CACHE / f"{name}@{v}.json.gz", "rt", encoding="utf-8").read()) for v in versions]
        if versions:
            result[name] = describe(registry, versions, contents)
    data = json.dumps(result, separators=(",", ":"), ensure_ascii=False).encode()
    OUTPUT.write_bytes(gzip.compress(data, 9, mtime=0))
    print(f"{len(result)} packages with {len(jobs) - len(failed)} versions, {len(data)} bytes, {OUTPUT.stat().st_size} compressed")


if __name__ == "__main__":
    main()
