"""Build the Windows distribution's offline notice bundle. Requires Python 3.11+."""
import argparse
import hashlib
import json
import re
import shutil
import subprocess
import tomllib
from email.parser import BytesHeaderParser
from email.policy import default
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
CLIENTS = ROOT / "clients"
TARGET = "x86_64-pc-windows-msvc"
NOTICE = re.compile(r"^(?:unlicense|licen[cs]e|notice|copying|copyright)(?:[._-].*)?$", re.I)
SPEECH = {
    "libgcc_s_seh-1.dll": "201bf8a54ebb490f93ea4beb20740a483bf67036b90b5720f32d0c746a72d1e9",
    "libstdc++-6.dll": "a1d96a848a567d7657e152cfe92e2fd62da412968cc11ec8bdb04bf20ebc5747",
    "libvosk.dll": "9331c2f6a32cf77141af27c9750e79532718f51bbc2e3cea3c60f14ca4251e4e",
    "libwinpthread-1.dll": "92caeb8a4ea281c674003462a233f3b445b685b0a6f93eb11254feda2dda9cde",
    "LICENSE.txt": "cfc7749b96f63bd31c3c42b5c471bf756814053e847c10f3eb003417bc523d30",
}
# The Vosk wheel omits these notices. Require known copies of the reference texts.
RUNTIME = {
    "libgcc/COPYING3": "8ceb4b9ee5adedde47b31e975c1d90c73ad27b6b165a1dcd80c7c545eb65b903",
    "libgcc/COPYING.RUNTIME": "9d6b43ce4d8de0c878bf16b54d8e7a10d9bd42b75178153e3af6a815bdc90f74",
    "libwinpthread/COPYING": "63263614cdd29f2f93cba85e992f041b31f9fc7b4033692f31269489a8a1b177",
}
MODEL = "vosk-model-small-ru-0.22"
MODEL_HASH = "d0821896279c63018155fc4717fd52afbe96f49a17dbe3bf286519782f68d196"


def require(condition, detail):
    if not condition:
        raise ValueError(detail)


def digest(data):
    return hashlib.sha256(data).hexdigest()


def read(path):
    require(path.is_file() and not path.is_symlink(), f"Missing or linked file: {path}")
    data = path.read_bytes()
    require(data.strip(), f"Empty file: {path}")
    return data


def command(*args):
    return subprocess.check_output(args, cwd=CLIENTS, encoding="utf-8", timeout=90).strip()


def find_runtime():
    bundled = Path(__file__).resolve().parent / "runtime-licenses"
    if all((bundled / file).is_file() for file in RUNTIME):
        return bundled
    git = Path(shutil.which("git") or "git").resolve()
    for parent in git.parents:
        for folder in ("ucrt64", "mingw64"):
            candidate = parent / folder / "share/licenses"
            if all((candidate / file).is_file() for file in RUNTIME):
                return candidate
    raise ValueError("Supply -RuntimeLicenses pointing to the Git for Windows share/licenses directory")


def rust(files):
    args = ("--locked", "--offline", "--manifest-path", CLIENTS / "Cargo.toml")
    tree = command("cargo", "tree", *args, "--prefix", "none", "--edges", "normal,build",
                   "--target", TARGET, "--format", "{p}", "-p", "freefall-windows")
    meta = json.loads(command("cargo", "metadata", *args, "--format-version", "1",
                              "--filter-platform", TARGET))
    lock = tomllib.loads(read(CLIENTS / "Cargo.lock").decode())
    checksums = {(p["name"], p["version"]): p["checksum"] for p in lock["package"] if "checksum" in p}
    packages = {(p["name"], p["version"]): p for p in meta["packages"]}
    selected = set()
    for line in tree.splitlines():
        match = re.match(r"^([\w-]+) v([^ ]+)", line)
        require(match, f"Unexpected cargo tree entry: {line}")
        selected.add(match.groups())
    require(selected, "Empty Cargo graph")
    crates = []
    for name, version in sorted(selected):
        p = packages[name, version]
        if not p["source"]:
            require(name in {"freefall-windows", "freefall-protocol", "freefall-client-core"},
                    f"Review new local crate: {name}")
            continue
        require(p["source"] == "registry+https://github.com/rust-lang/crates.io-index",
                f"Review non-registry dependency: {name}")
        crate = f"{name}-{version}"
        folder = Path(p["manifest_path"]).parent
        terms = sorted(f for f in folder.iterdir() if f.is_file() and NOTICE.fullmatch(f.name))
        require(terms and p["license"], f"Missing crate terms: {crate}")
        if "Unicode-3.0" in p["license"]:
            require(any("unicode" in f.name.lower() for f in terms), "Missing Unicode notice")
        for f in terms:
            files[f"Rust/{crate}/{f.name}"] = read(f)
        crates.append({"name": name, "version": version, "license": p["license"],
                       "package_sha256": checksums[name, version]})
    docs = Path(command("rustc", "--print", "sysroot")) / "share/doc/rust"
    for name in ("MIT", "Apache-2.0"):
        files[f"Rust/std/{name}.txt"] = read(docs / "licenses" / f"{name}.txt")
    return crates, read(docs / "COPYRIGHT-library.html")


def python_notices(stage, files):
    home = stage / "brain/python"
    site = home / "Lib/site-packages"
    files["Python/LICENSE.txt"] = read(home / "LICENSE.txt")
    packages = []
    for dist in sorted(site.glob("*.dist-info")):
        metadata = BytesHeaderParser(policy=default).parsebytes(read(dist / "METADATA"))
        name, version = metadata["Name"], metadata["Version"]
        license_name = metadata.get("License-Expression") or metadata.get("License")
        require(name and version and license_name, f"Incomplete metadata: {dist.name}")
        if len(license_name) > 100:
            license_name = "MIT" if license_name.startswith("MIT License ") else "See package license below"
        terms = [p for p in sorted(dist.rglob("*")) if p.is_file()
                 and ("licenses" in p.relative_to(dist).parts or NOTICE.fullmatch(p.name))]
        require(terms, f"No license packaged for {name}")
        for f in terms:
            files["Python/" + f.relative_to(site).as_posix()] = read(f)
        sboms = []
        for f in sorted((dist / "sboms").glob("*.json")):
            data = read(f)
            doc = json.loads(data)
            sboms.append({"path": f.relative_to(stage).as_posix(), "sha256": digest(data),
                          "components": len(doc.get("components", []))})
        packages.append({"name": name, "version": version, "license": license_name,
                         "bundled_sboms": sboms})
    require({"freefall", "pillow", "certifi", "pywin32"}.issubset(
        {p["name"].lower() for p in packages}), "Python bundle incomplete")
    files["Python/win32/License.txt"] = read(site / "win32/License.txt")
    # Optional entries in the generic Pillow SBOM do not establish that the
    # packaged extension actually shipped with those libraries enabled.
    info = json.loads(command(home / "python.exe", "-I", "-B", "-c",
        "import json,sys;from PIL import features;"
        "print(json.dumps([sys.version.split()[0],sorted(features.get_supported())]))"))
    require(not {"libimagequant", "fribidi"}.intersection(info[1]),
            "Review newly enabled Pillow features before redistribution")
    require(not any(stage.rglob("*fribidi*.dll")), "Review FriBidi distribution")
    return packages, info


def speech_notices(stage, runtime, files):
    speech = stage / "speech"
    require({p.name for p in speech.glob("*.dll")} == set(SPEECH) - {"LICENSE.txt"},
            "Review changed speech binaries")
    for name, wanted in SPEECH.items():
        require(digest(read(speech / name)) == wanted, f"Unexpected speech file: {name}")
    model = speech / MODEL
    checksum = hashlib.sha256()
    for path in sorted(model.rglob("*"), key=lambda f: f.as_posix()):
        if path.is_file():
            checksum.update(path.relative_to(model).as_posix().encode() + b"\0")
            checksum.update(hashlib.sha256(read(path)).digest())
    require(checksum.hexdigest() == MODEL_HASH, "Review changed speech model")
    for name in ("LICENSE.txt", "NOTICE.txt", f"{MODEL}/README"):
        files[f"Vosk/{name}"] = read(speech / name)
    for name, wanted in RUNTIME.items():
        data = read(runtime / name)
        require(digest(data) == wanted, f"Review changed runtime notice: {name}")
        files[f"MinGW/{name}"] = data


def collect(stage, output, runtime):
    files = {"Freefall/LICENSE.txt": read(stage / "LICENSE.txt")}
    require(files["Freefall/LICENSE.txt"].splitlines() == read(ROOT / "LICENSE").splitlines(),
            "Staged Freefall license differs from the repository")
    packages, (python_version, features) = python_notices(stage, files)
    crates, std = rust(files)
    speech_notices(stage, runtime, files)
    index = {
        "target": TARGET, "rustc": command("rustc", "-V"), "cargo_packages": crates,
        "python": python_version, "python_packages": packages, "pillow_features": features,
        "speech": {"model": MODEL, "tree_sha256": MODEL_HASH, "vosk": "0.3.45", "sha256": SPEECH},
        "rust_std_notice_sha256": digest(std),
        "notice_sha256": {label: digest(data) for label, data in files.items()},
    }
    lines = [
        "WinDive for Windows x64 | Third-party notices",
        "Based on Freefall (https://github.com/walidboulanouar/freefall), MIT.",
        "WinDive modifies the Windows client, launcher, packaging and Live runtime.",
        "Rust standard library notices: licenses/rust-COPYRIGHT-library.html.",
        "See licenses/index.json for package versions, hashes and bundled SBOM paths.",
        "Vosk API 0.3.45 and vosk-model-small-ru-0.22 by Alpha Cephei (Apache 2.0).",
        "Bundled with the Vosk wheel: libgcc_s_seh-1.dll, libstdc++-6.dll and libwinpthread-1.dll.",
        "Reference texts: GNU GPL v3 and GCC Runtime Library Exception 3.1 for the GCC libraries,",
        "and the MinGW-w64 winpthreads notice for libwinpthread.",
        "Portions of this software are copyright (c) 2026 The FreeType Project (www.freetype.org).",
        "All rights reserved. This software is based in part on the work of the Independent JPEG Group.",
        "Certifi: the certificate bundle and Python sources are included in brain/python/Lib/site-packages/certifi.",
        "Mozilla Public License 2.0: https://www.mozilla.org/MPL/2.0/.",
        "", f"CPython {python_version} and installed distributions:",
    ]
    for group in (packages, crates):
        if group is crates:
            lines += ["", f"{index['rustc']} | Cargo dependency graph for {TARGET}:"]
        lines.extend(f"{p['name']} {p['version']} | {p['license']}" for p in group)
    # Many crates ship identical license texts. Preserve attribution to every source.
    sources = {}
    for label, data in sorted(files.items()):
        sources.setdefault(data, []).append(label)
    for data, labels in sources.items():
        lines += ["", "=" * 72, *labels, "", data.decode("utf-8-sig")]
    bundle = "\n".join(lines).encode()
    manifest = (json.dumps(index, sort_keys=True, ensure_ascii=False, indent=2) + "\n").encode()
    for path in (ROOT, stage, Path.home()):
        for value in (str(path), path.as_posix()):
            require(all(value.lower().encode() not in data.lower() for data in (std, bundle, manifest)),
                    "Unexpected local path in notice bundle")
    dest = output / "licenses"
    dest.mkdir(parents=True, exist_ok=True)
    for file, data in ((output / "THIRD_PARTY_NOTICES.txt", bundle),
                       (dest / "index.json", manifest), (dest / "rust-COPYRIGHT-library.html", std)):
        require(file.resolve().is_relative_to(output) and not file.is_symlink(), "Invalid output")
        file.write_bytes(data)
    print(f"WinDive notices: {len(packages)} Python packages, {len(crates)} Cargo crates, {len(files)} texts")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--stage", required=True, type=Path)
    parser.add_argument("--output", required=True, type=Path)
    parser.add_argument("--runtime-licenses", type=Path)
    args = parser.parse_args()
    collect(args.stage.resolve(strict=True), args.output.resolve(), args.runtime_licenses or find_runtime())
