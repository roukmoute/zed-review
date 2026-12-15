#!/usr/bin/env python3
"""Package a native x64 build and exercise the launcher from the extracted ZIP."""

import argparse
import hashlib
import io
import os
from pathlib import Path
import re
import subprocess
import tempfile
import urllib.request
from zipfile import ZIP_DEFLATED, ZipFile


HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
NAME = "zed-review-windows-x86_64.zip"
# Keep the Terminal version aligned with crates/zed/build.rs. Its best-effort
# download may be missing, so verify the package before distributing any DLL.
CONPTY_URL = (
    "https://github.com/microsoft/terminal/releases/download/v1.25.1912.0/"
    "Microsoft.Windows.Console.ConPTY.1.25.260710002-preview.nupkg"
)
CONPTY_SHA256 = "05fe9b571ea4fb198f5012405cb39a132cf23eee50feaa496524c149b2502692"


def terminal_package(binaries):
    for path in (binaries / "build").glob("zed*/**/out/conpty.nupkg.zip"):
        if path.is_file() and hashlib.sha256(path.read_bytes()).hexdigest() == CONPTY_SHA256:
            return ZipFile(path)
    with urllib.request.urlopen(CONPTY_URL, timeout=90) as response:
        payload = response.read()
    if hashlib.sha256(payload).hexdigest() != CONPTY_SHA256:
        raise ValueError("Unexpected hash for Microsoft ConPTY")
    return ZipFile(io.BytesIO(payload))


def write_archive(archive, binaries):
    with ZipFile(archive, "w", ZIP_DEFLATED, compresslevel=3) as bundle:
        bundle.write(binaries / "zed-review.exe", "zed-review/zed-review.exe")
        bundle.write(HERE / "README.txt", "zed-review/README.txt")
        bundle.write(binaries / "zed.exe", "zed-review/app/Zed.exe")
        bundle.write(binaries / "cli.exe", "zed-review/app/bin/zed.exe")
        bundle.write(HERE.parent / "settings.json", "zed-review/app/settings.json")
        with terminal_package(binaries) as package:
            # The x64 editor can also run under emulation on Windows on Arm.
            bundle.writestr("zed-review/app/conpty.dll",
                            package.read("runtimes/win-x64/native/conpty.dll"))
            for arch in ("x64", "arm64"):
                bundle.writestr(f"zed-review/app/{arch}/OpenConsole.exe",
                                package.read(f"build/native/runtimes/{arch}/OpenConsole.exe"))
        bundle.write(HERE / "ConPTY-LICENSE.txt", "zed-review/app/notices/ConPTY-LICENSE.txt")
        for license_name in ("LICENSE-GPL", "LICENSE-APACHE"):
            bundle.write(ROOT / license_name, f"zed-review/app/{license_name}")
        for path in ("fonts/ibm-plex-sans/license.txt", "fonts/lilex/OFL.txt",
                     "icons/LICENSES", "themes/LICENSES", "licenses.md"):
            bundle.write(ROOT / "assets" / path, f"zed-review/app/notices/{path}")
        fonts = ROOT / "review-core/assets"
        bundle.write(fonts / "Inter-LICENSE.txt", "zed-review/app/notices/Inter-LICENSE.txt")
        for license_file in sorted((fonts / "egui-fonts").rglob("*")):
            if license_file.is_file():
                relative = license_file.relative_to(fonts).as_posix()
                bundle.write(license_file, f"zed-review/app/notices/{relative}")
        bundle.writestr("zed-review/app/SOURCE", "https://github.com/roukmoute/zed-review\n")


def verify_launcher(directory, stage):
    data = stage / "data"
    profile = stage / "profile"
    env = dict(os.environ, ZED_REVIEW_DATA=str(data), ZED_REVIEW_PROFILE=str(profile),
               GIT_CONFIG_NOSYSTEM="1", GIT_ALLOW_PROTOCOL="file", GIT_TERMINAL_PROMPT="0")

    def run(program, *args):
        process = subprocess.run([directory / program, *args], cwd=stage, env=env,
                                 capture_output=True, timeout=90, stdin=subprocess.DEVNULL)
        if process.returncode:
            raise RuntimeError(f"{program} {args} failed ({process.returncode}): "
                               f"{process.stderr.decode('utf-8', 'replace')}")
        return process.stdout.decode("utf-8").strip()

    cli_version, _, editor = run("app/bin/zed.exe", "--version").partition(" – ")
    if not cli_version.startswith("Zed ") or not Path(editor).samefile(directory / "app/Zed.exe"):
        raise RuntimeError("The bundled CLI could not locate the editor")
    version = run("zed-review.exe", "--version")
    if not version.startswith("Zed Review "):
        raise RuntimeError("Unexpected launcher version output")
    settings = profile / "config/settings.json"
    if settings.read_bytes() != (HERE.parent / "settings.json").read_bytes():
        raise RuntimeError("Packaged review settings differ from the expected defaults")
    settings.write_text('{"auto_update":false}\n')
    prepared = Path(run("zed-review.exe", "--demo", "--prepare-only"))
    if not re.fullmatch("[0-9a-f]{32}", prepared.name) or not prepared.samefile(
        data / "reviews" / prepared.name
    ):
        raise RuntimeError("Demo was not created in the isolated review library")
    if prepared.name not in run("zed-review.exe", "--list"):
        raise RuntimeError("Demo is missing after reopening the library")
    if "Montant de la facture" not in run("zed-review.exe", "--export", prepared.name):
        raise RuntimeError("The demo comment was not exported")
    if Path(run("zed-review.exe", "--open", prepared.name, "--prepare-only")) != prepared:
        raise RuntimeError("Packaged review could not reopen the saved demo")
    if settings.read_text() != '{"auto_update":false}\n':
        raise RuntimeError("Launcher overwrote the custom editor profile")
    print(f"{version}: editor discovery, demo, list, export and profile checks passed")
    return version, settings, prepared


def package(bin_dir, output):
    if os.name != "nt":
        raise SystemExit("Package and test this archive on Windows x64.")
    output = output.resolve()
    output.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=output, prefix="review ") as location:
        stage = Path(location)
        archive = stage / NAME
        write_archive(archive, bin_dir.resolve())
        with ZipFile(archive) as bundle:
            bundle.extractall(stage)
        verify_launcher(stage / "zed-review", stage)
        checksum = stage / f"{NAME}.sha256"
        digest = hashlib.sha256()
        with archive.open("rb") as stream:
            for chunk in iter(lambda: stream.read(1024 * 1024), b""):
                digest.update(chunk)
        checksum.write_bytes(f"{digest.hexdigest()}  {NAME}\n".encode("ascii"))
        archive.replace(output / NAME)
        checksum.replace(output / checksum.name)
    print(f"Created {output / NAME}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin-dir", type=Path, default=ROOT / "target/debug")
    parser.add_argument("--output", type=Path, default=ROOT / "target")
    package(**vars(parser.parse_args()))
