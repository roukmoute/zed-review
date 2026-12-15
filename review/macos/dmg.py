#!/usr/bin/env python3
"""Wrap a tested Zed Review macOS ZIP in a drag-to-Applications disk image."""

import argparse
import hashlib
import os
from pathlib import Path
import plistlib
import re
import stat
import subprocess
import sys
import tempfile
import zipfile


ROOT = Path(__file__).resolve().parents[2]
NAME = "Zed Review"
ARCHITECTURES = {"aarch64": "arm64", "x86_64": "x86_64"}


def run(*args):
    subprocess.run(args, check=True)


def prepare(archive, stage):
    with zipfile.ZipFile(archive) as source:
        for entry in source.infolist():
            path = Path(entry.filename)
            if path.is_absolute() or ".." in path.parts or stat.S_ISLNK(entry.external_attr >> 16):
                raise SystemExit(f"Unexpected archive entry: {entry.filename}")

    # Preserve the signed bundle's metadata, but leave any ZIP sidecars outside the image.
    extracted = stage / "Extracted"
    run("ditto", "-x", "-k", archive, extracted)
    contents = stage / "Image"
    contents.mkdir()
    app = extracted / f"{NAME}.app"
    app.rename(contents / app.name)
    (contents / "Applications").symlink_to("/Applications")
    return contents


def verify_app(app, version, architecture):
    contents = app / "Contents"
    info = plistlib.loads((contents / "Info.plist").read_bytes())
    expected = {
        "CFBundleIdentifier": "io.github.roukmoute.ZedReview",
        "CFBundleExecutable": "zed-review",
        "CFBundleVersion": version,
        "CFBundleShortVersionString": version,
    }
    for key, value in expected.items():
        if info.get(key) != value:
            raise SystemExit(f"Expected {key} = {value}, found {info.get(key)!r}.")

    # The packaging host may be Intel even when the image is for Apple Silicon.
    for name in ("zed-review", "zed", "cli"):
        binary = contents / "MacOS" / name
        if not binary.is_file() or not os.access(binary, os.X_OK):
            raise SystemExit(f"Missing or non-executable binary: {binary}")
        actual = subprocess.check_output(["lipo", "-archs", binary], text=True).strip()
        if actual != architecture:
            raise SystemExit(f"Expected {architecture} for {name}, found {actual}.")
    run("codesign", "--verify", "--deep", "--strict", "--verbose=2", app)


def verify(volume, version, architecture):
    if os.readlink(volume / "Applications") != "/Applications":
        raise SystemExit("Incorrect Applications shortcut in the disk image.")
    verify_app(volume / f"{NAME}.app", version, architecture)


def package(archive, output):
    if sys.platform != "darwin":
        raise SystemExit("Run this packaging step on macOS.")
    match = re.fullmatch(r"zed-review-macos-(aarch64|x86_64)\.zip", archive.name)
    if not match:
        raise SystemExit("Expected a Zed Review macOS ZIP for aarch64 or x86_64.")
    manifest = (ROOT / "review-core/Cargo.toml").read_text()
    version = re.search(r'^version = "([0-9]+\.[0-9]+\.[0-9]+)"$', manifest, re.M)
    if not version:
        raise SystemExit("Expected a numeric Zed Review release version.")
    output = output.resolve()
    output.mkdir(parents=True, exist_ok=True)

    # Keep the Applications link and mounted volume outside the editor's worktree.
    with tempfile.TemporaryDirectory() as work, tempfile.TemporaryDirectory(dir=output) as result:
        stage = Path(work).resolve()
        contents = prepare(archive.resolve(strict=True), stage)
        image = Path(result) / archive.with_suffix(".dmg").name
        run("hdiutil", "create", "-volname", NAME, "-srcfolder", contents,
            "-fs", "HFS+", "-format", "UDZO", image)
        run("hdiutil", "verify", image)
        volume = stage / "Mounted"
        run("hdiutil", "attach", "-readonly", "-nobrowse", "-mountpoint", volume, image)
        try:
            verify(volume, version[1], ARCHITECTURES[match[1]])
        finally:
            run("hdiutil", "detach", volume)

        digest = hashlib.sha256()
        with image.open("rb") as stream:
            for chunk in iter(lambda: stream.read(1024 * 1024), b""):
                digest.update(chunk)
        checksum = Path(result) / f"{image.name}.sha256"
        checksum.write_text(f"{digest.hexdigest()}  {image.name}\n")
        image.replace(output / image.name)
        checksum.replace(output / checksum.name)
        print(f"Verified {output / image.name}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--archive", required=True, type=Path)
    parser.add_argument("--output", type=Path, default=ROOT / "target")
    package(**vars(parser.parse_args()))
