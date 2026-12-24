# /// script
# dependencies = ["cargo-zigbuild==0.24.1", "ziglang==0.17.1"]
# ///
"""Build the distribution archives in target/packages.

Run with uv run scripts/package.py.

First-time setup
  rustup target add x86_64-pc-windows-gnu x86_64-unknown-linux-musl
  Put the MinGW-w64 x86_64-w64-mingw32-gcc on PATH.

Optional macOS Universal 2 archive
  rustup target add aarch64-apple-darwin x86_64-apple-darwin
  uv run scripts/package.py --macos

To run with Python directly, install cargo-zigbuild with python -m pip install
cargo-zigbuild. Its pip distribution includes Zig for cross-compiling.
"""

import argparse
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tarfile
import tempfile
import zipfile


ROOT = Path(__file__).resolve().parents[1]
BUILD_DIR = ROOT / "target" / "package-build"
PACKAGE_DIR = ROOT / "target" / "packages"
RUNTIME_NOTICE = ROOT / "resources" / "runtime.vfr.NOTICE.md"
WINDOWS = "x86_64-pc-windows-gnu"
LINUX = "x86_64-unknown-linux-musl"
MACOS = "universal2-apple-darwin"


def build(target, cargo_command, env):
    print(f"Building {target}", flush=True)
    subprocess.run(
        ["cargo", cargo_command, "--release", "--locked", "--bin", "rustflower",
         "--target", target, "--target-dir", str(BUILD_DIR),
         "--config", 'profile.release.strip="debuginfo"'],
        cwd=ROOT,
        env=env,
        check=True,
    )
    name = "rustflower.exe" if target == WINDOWS else "rustflower"
    return BUILD_DIR / target / "release" / name


def archive(binaries):
    PACKAGE_DIR.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix=".rustflower-", dir=PACKAGE_DIR) as staging:
        archives = []
        for target, binary in binaries:
            stem = Path(staging) / f"rustflower-{target}"
            if target == WINDOWS:
                staged = stem.with_suffix(".zip")
                with zipfile.ZipFile(staged, "w", compression=zipfile.ZIP_DEFLATED) as package:
                    package.write(binary, arcname=binary.name)
                    package.write(RUNTIME_NOTICE, arcname=RUNTIME_NOTICE.name)
            else:
                staged = stem.with_suffix(".tar.gz")
                with tarfile.open(staged, "w:gz") as package:
                    executable = package.gettarinfo(str(binary), arcname=binary.name)
                    executable.mode = 0o755
                    with binary.open("rb") as contents:
                        package.addfile(executable, contents)
                    package.add(RUNTIME_NOTICE, arcname=RUNTIME_NOTICE.name)
            archives.append(staged)

        for staged in archives:
            output = staged.replace(PACKAGE_DIR / staged.name)
            print(output)


def main():
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter,
    )
    parser.add_argument("--macos", action="store_true", help="also build an Apple Silicon and Intel Universal 2 archive")
    args = parser.parse_args()

    if shutil.which("cargo-zigbuild") is None:
        raise SystemExit("Run uv run scripts/package.py or install cargo-zigbuild with Python's pip.")
    env = os.environ.copy()
    linker_key = "CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER"
    mingw = env.get(linker_key) or shutil.which("x86_64-w64-mingw32-gcc")
    if mingw is None:
        raise SystemExit("Install x86-64 MinGW-w64 and add x86_64-w64-mingw32-gcc to PATH.")
    windows_env = {**env, linker_key: mingw}
    windows_env.setdefault("CC_x86_64_pc_windows_gnu", mingw)
    env.setdefault("CARGO_ZIGBUILD_PYTHON_PATH", sys.executable)
    env.setdefault("CARGO_ZIGBUILD_CACHE_DIR", str(BUILD_DIR))
    env.setdefault("ZIG_GLOBAL_CACHE_DIR", str(BUILD_DIR / "zig-cache"))

    try:
        binaries = [(WINDOWS, build(WINDOWS, "build", windows_env)), (LINUX, build(LINUX, "zigbuild", env))]
        if args.macos:
            binaries.append((MACOS, build(MACOS, "zigbuild", env)))
        archive(binaries)
    except subprocess.CalledProcessError as error:
        raise SystemExit(error.returncode) from error


if __name__ == "__main__":
    main()
