#!/usr/bin/env python3
"""Build a per-user Windows installer from the checksummed portable release."""

import argparse
import hashlib
import os
from pathlib import Path
import shutil
import stat
import subprocess
import tempfile
import tomllib
from zipfile import ZipFile

from package import HERE, NAME, ROOT, verify_launcher


INSTALLER = Path(NAME).with_suffix(".exe").name


def compiler():
    executable = shutil.which("ISCC.exe")
    if executable:
        return executable
    for variable in ("ProgramFiles(x86)", "ProgramFiles", "LOCALAPPDATA"):
        if directory := os.getenv(variable):
            base = Path(directory)
            if variable == "LOCALAPPDATA":
                base /= "Programs"
            path = base / "Inno Setup 6/ISCC.exe"
            if path.is_file():
                return path
    raise SystemExit("Install Inno Setup 6.3+ or add ISCC.exe to PATH.")


def sha256(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def extract(archive, stage):
    checksum = archive.with_suffix(".zip.sha256").read_text(encoding="ascii").strip()
    if checksum != f"{sha256(archive)}  {archive.name}":
        raise ValueError(f"Incorrect SHA-256 for {archive.name}")

    # Accept only the files produced by package.py, including the third-party notices.
    files = {
        "zed-review.exe", "README.txt", "app/Zed.exe", "app/bin/zed.exe", "app/settings.json",
        "app/conpty.dll", "app/x64/OpenConsole.exe", "app/arm64/OpenConsole.exe",
        "app/LICENSE-GPL", "app/LICENSE-APACHE", "app/SOURCE", "app/notices/licenses.md",
        "app/notices/ConPTY-LICENSE.txt", "app/notices/Inter-LICENSE.txt",
        "app/notices/fonts/ibm-plex-sans/license.txt", "app/notices/fonts/lilex/OFL.txt",
        "app/notices/icons/LICENSES", "app/notices/themes/LICENSES",
    }
    fonts = ROOT / "review-core/assets"
    files.update(f"app/notices/{path.relative_to(fonts).as_posix()}"
                 for path in (fonts / "egui-fonts").rglob("*") if path.is_file())
    with ZipFile(archive) as bundle:
        if sorted(bundle.namelist()) != sorted(f"zed-review/{name}" for name in files):
            raise ValueError("Missing, duplicate or unexpected files in the portable ZIP")
        if any(stat.S_ISLNK(item.external_attr >> 16) for item in bundle.infolist()):
            raise ValueError("Symbolic link in the portable ZIP")
        bundle.extractall(stage)
    return stage / "zed-review"


def registered():
    import winreg

    key = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\io.github.roukmoute.ZedReview_is1"
    try:
        with winreg.OpenKey(winreg.HKEY_CURRENT_USER, key):
            return True
    except FileNotFoundError:
        return False


def smoke_test(installer, source, version):
    if registered():
        raise RuntimeError("Run --test on a clean Windows account without Zed Review installed")
    stage = installer.parent
    directory = stage / "Installed Zed Review"
    silent = ["/VERYSILENT", "/SUPPRESSMSGBOXES", "/NORESTART"]
    install = [installer, *silent, "/SP-", "/NOICONS", "/NOCLOSEAPPLICATIONS", f"/DIR={directory}"]
    uninstall = directory / "unins000.exe"
    try:
        subprocess.run(install, check=True, timeout=300)
        if not registered() or not uninstall.is_file():
            raise RuntimeError("Missing per-user uninstaller")
        payload = [path.relative_to(source) for path in source.rglob("*") if path.is_file()]
        for path in payload:
            if sha256(directory / path) != sha256(source / path):
                raise RuntimeError(f"Installed file differs from the ZIP: {path}")
        actual, settings, demo = verify_launcher(directory, stage)
        if actual != f"Zed Review {version}":
            raise RuntimeError(f"Expected Zed Review {version}, got {actual}")

        def saved_data():
            return {path: sha256(path) for path in [settings, *demo.rglob("*")] if path.is_file()}

        original = saved_data()
        subprocess.run(install, check=True, timeout=300)
        if saved_data() != original:
            raise RuntimeError("Reinstallation changed the profile or demo")
    finally:
        if uninstall.is_file():
            subprocess.run([uninstall, *silent], check=True, timeout=180)
    if registered() or any((directory / path).exists() for path in payload):
        raise RuntimeError("Uninstall left application files or registration behind")
    if saved_data() != original:
        raise RuntimeError("Uninstall changed the profile or demo")
    print("Per-user installation, reinstallation and uninstall passed")


def build(archive, output, test):
    if os.name != "nt":
        raise SystemExit("Build this installer on Windows x64.")
    with (ROOT / "review-core/Cargo.toml").open("rb") as manifest:
        version = tomllib.load(manifest)["package"]["version"]
    output = output.resolve()
    output.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=output, prefix="installer ") as location:
        stage = Path(location)
        source = extract(archive, stage)
        # The portable README tells users to update by extracting a new ZIP.
        (source / "README.txt").unlink()
        subprocess.run([compiler(), f"/O{stage}", f"/DReviewVersion={version}",
                        f"/DReviewFiles={source}", HERE / "installer.iss"], check=True)
        installer = stage / INSTALLER
        if test:
            smoke_test(installer, source, version)
        checksum = stage / f"{INSTALLER}.sha256"
        checksum.write_bytes(f"{sha256(installer)}  {INSTALLER}\n".encode("ascii"))
        installer.replace(output / INSTALLER)
        checksum.replace(output / checksum.name)
    print(f"Created {output / INSTALLER}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--archive", type=Path, default=ROOT / "target" / NAME)
    parser.add_argument("--output", type=Path, default=ROOT / "target")
    parser.add_argument("--test", action="store_true", help="Install and uninstall on a clean Windows account")
    build(**vars(parser.parse_args()))
