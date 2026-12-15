#!/usr/bin/env python3
"""Build a native macOS or Windows editor, CLI and library launcher."""

import argparse
import os
from pathlib import Path
import platform
import re
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[1]


def run(*args):
    print("+", *args, flush=True)
    subprocess.run(args, check=True)


def build(macos_arch=None):
    os.chdir(ROOT)
    windows = sys.platform == "win32"
    if not windows and sys.platform != "darwin":
        raise SystemExit("Use ./review/build on Linux.")
    if windows and macos_arch:
        raise SystemExit("--macos-arch requires macOS and the Apple SDK.")
    target = Path(os.environ.get("CARGO_TARGET_DIR", "target"))
    host = "aarch64" if platform.machine() == "arm64" else platform.machine()
    target_flags = []
    binaries = target
    if macos_arch and macos_arch != host:
        triple = f"{macos_arch}-apple-darwin"
        run("rustup", "target", "add", triple)
        target_flags = ["--target", triple]
        binaries /= triple
    binaries /= "debug"
    binaries.mkdir(parents=True, exist_ok=True)
    version = re.search(r'^version = "([^"]+)"', Path("crates/zed/Cargo.toml").read_text(), re.M)
    if not version:
        raise SystemExit("Missing Zed version")
    os.environ.update(
        RELEASE_VERSION=version[1], RELEASE_CHANNEL="stable", ZED_BUNDLE="true",
        ZED_UPDATE_EXPLANATION="Install updates from https://github.com/roukmoute/zed-review/releases",
        CARGO_PROFILE_DEV_DEBUG="0", CARGO_PROFILE_DEV_BUILD_OVERRIDE_DEBUG="0",
        CARGO_INCREMENTAL="0", CARGO_PROFILE_DEV_INCREMENTAL="false",
        CARGO_PROFILE_DEV_DEBUG_ASSERTIONS="false", CARGO_PROFILE_DEV_OVERFLOW_CHECKS="false",
        CARGO_PROFILE_DEV_BUILD_OVERRIDE_DEBUG_ASSERTIONS="false",
    )
    launcher = ["rustc", "--edition=2024", "-O", "review/launcher.rs"]
    if windows:
        resource = binaries / "zed-review.res"
        run("rc.exe", "/nologo", "/fo", resource, "review/windows/launcher.rc")
        run(*launcher, "-C", "target-feature=+crt-static", "-C", f"link-arg={resource}",
            "-o", binaries / "zed-review.exe")
    else:
        os.environ["SDKROOT"] = subprocess.check_output(
            ["xcrun", "--sdk", "macosx", "--show-sdk-path"], text=True).strip()
        os.environ["MACOSX_DEPLOYMENT_TARGET"] = "12.0"
        os.environ.setdefault("CXXFLAGS", "-stdlib=libc++")
        run(*launcher, *target_flags, "-o", binaries / "zed-review")

    options = []
    for package in ("cranelift-codegen", "wasmtime", "wasmtime-environ",
                    "wasmtime-internal-cranelift", "minidumper", "resvg"):
        options.extend(["--config", f"profile.dev.package.{package}.opt-level=0"])
    for program in ("zed", "cli"):
        # Runtime shaders avoid requiring the optional Metal toolchain in Xcode.
        features = ["--features", "gpui_platform/runtime_shaders"] if (
            program == "zed" and not windows) else []
        run("cargo", "build", "--locked", *target_flags, "--package", program, "--bin", program,
            *features, *options)
    script = "review/windows/package.py" if windows else "review/macos/package"
    print(f"Packaging for {macos_arch or host}", flush=True)
    run(sys.executable, script, "--bin-dir", binaries, "--output", target)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--macos-arch", choices=("aarch64", "x86_64"),
                        help="Target architecture on macOS (default: native)")
    build(**vars(parser.parse_args()))
