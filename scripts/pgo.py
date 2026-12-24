"""Builds RustFlower with profile-guided optimization (PGO).

usage: python scripts/pgo.py <training jar or class directory> [...]

1. an instrumented build (target/pgo-instrumented),
2. decompiles every training input with it, in the modes RustFlower is run in (the default mode,
   --low-memory, with all threads and with one thread),
3. merges the recorded profiles with llvm-profdata,
4. the optimized build: target/pgo/release/rustflower(.exe).

The profile is only as good as the training inputs: give several jars of different code bases
(the Java and Kotlin code that will be decompiled). Code changed after the training loses its
part of the profile: train again from time to time.

Needs llvm-profdata of the toolchain: rustup component add llvm-tools
"""
import os
import shutil
import subprocess
import sys
import tempfile

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
INSTRUMENTED = os.path.join(ROOT, "target", "pgo-instrumented")
OPTIMIZED = os.path.join(ROOT, "target", "pgo")
PROFILES = os.path.join(INSTRUMENTED, "profiles")
MERGED = os.path.join(INSTRUMENTED, "merged.profdata")
EXE = "rustflower.exe" if os.name == "nt" else "rustflower"
# fat LTO and one codegen unit for both builds (the same code is instrumented and optimized)
PROFILE_ENV = {"CARGO_PROFILE_RELEASE_LTO": "fat", "CARGO_PROFILE_RELEASE_CODEGEN_UNITS": "1"}
MODES = [[], ["--thread-count=1"]]


def long_path(path):
    # deep output trees exceed MAX_PATH on Windows
    return "\\\\?\\" + path if os.name == "nt" else path


def llvm_profdata():
    sysroot = subprocess.run(["rustc", "--print", "sysroot"], cwd=ROOT, capture_output=True, text=True, check=True).stdout.strip()
    version = subprocess.run(["rustc", "-vV"], cwd=ROOT, capture_output=True, text=True, check=True).stdout
    host = next(line.split(":", 1)[1].strip() for line in version.splitlines() if line.startswith("host:"))
    tool = os.path.join(sysroot, "lib", "rustlib", host, "bin", "llvm-profdata" + (".exe" if os.name == "nt" else ""))
    if not os.path.isfile(tool):
        sys.exit("llvm-profdata not found (%s): rustup component add llvm-tools" % tool)
    return tool


def build(target_dir, flag):
    env = dict(os.environ, **PROFILE_ENV)
    # the encoded form keeps paths with spaces in one flag
    flags = env.pop("RUSTFLAGS", "").split() + [flag]
    env["CARGO_ENCODED_RUSTFLAGS"] = "\x1f".join(flags)
    subprocess.run(["cargo", "build", "--release", "--bin", "rustflower", "--target-dir", target_dir], cwd=ROOT, env=env, check=True)
    return os.path.join(target_dir, "release", EXE)


def main():
    inputs = [os.path.abspath(a) for a in sys.argv[1:]]
    if not inputs or any(not os.path.exists(i) for i in inputs):
        sys.exit(__doc__)
    profdata = llvm_profdata()

    shutil.rmtree(PROFILES, ignore_errors=True)
    os.makedirs(PROFILES)
    instrumented = build(INSTRUMENTED, "-Cprofile-generate=" + PROFILES)

    for path in inputs:
        for mode in MODES:
            out = tempfile.mkdtemp(prefix="rustflower-pgo-")
            try:
                # (the instrumented build warns about its value profile counters on stderr)
                rc = subprocess.run([instrumented, "--log-level=error"] + mode + [path, out], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL).returncode
                print("trained: %s %s (exit code %d)" % (os.path.basename(path), " ".join(mode), rc), flush=True)
            finally:
                shutil.rmtree(long_path(out), ignore_errors=True)

    subprocess.run([profdata, "merge", "-o", MERGED, PROFILES], check=True)
    print("optimized build: " + build(OPTIMIZED, "-Cprofile-use=" + MERGED))


if __name__ == "__main__":
    main()
