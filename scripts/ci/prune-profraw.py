"""Move unusable LLVM `.profraw` files out of the merge, name each one, and cap how many.

`llvm-profdata merge` is all or nothing: one truncated profile ends it with "no profile can
be merged", and one it cannot open (a file made with no permissions) crashes it with SIGTRAP.
Either way the whole coverage job fails with no hint of which test process left the file.
This runs each profile through the merge on its own before the real one, moves the ones that
fail to a folder of their own, and prints what it moved: name, size, mode, time written (UTC,
as in the job log, to match the test binary running then) and the first bytes.

Losing a profile loses what that one process covered, so a few are tolerated and many are
not: more than MAX_DROPPED, or more than one in a hundred, fails the run.

    prune-profraw.py PROFRAW_DIR QUARANTINE_DIR      (LLVM_PROFDATA overrides the tool)
"""

import os
import shutil
import stat
import subprocess
import sys
from concurrent.futures import ThreadPoolExecutor
from datetime import datetime, timezone
from pathlib import Path

MAX_DROPPED = 2
WORKERS = 8
# A healthy profile merges in milliseconds; this only ends a stuck tool.
TIMEOUT_SECONDS = 120


def llvm_profdata():
    """The tool cargo-llvm-cov merges with: LLVM_PROFDATA, else the toolchain's own copy."""
    if os.environ.get("LLVM_PROFDATA"):
        return os.environ["LLVM_PROFDATA"]
    sysroot = subprocess.run(
        ["rustc", "--print", "sysroot"], check=True, capture_output=True, text=True
    ).stdout.strip()
    host = next(
        line.split(": ", 1)[1]
        for line in subprocess.run(
            ["rustc", "-vV"], check=True, capture_output=True, text=True
        ).stdout.splitlines()
        if line.startswith("host: ")
    )
    return str(Path(sysroot, "lib", "rustlib", host, "bin", "llvm-profdata"))


def why_unusable(profdata, path):
    """None when the profile merges on its own; otherwise what the tool said."""
    try:
        done = subprocess.run(
            [profdata, "merge", "-sparse", str(path), "-o", os.devnull],
            capture_output=True,
            text=True,
            timeout=TIMEOUT_SECONDS,
        )
    except subprocess.TimeoutExpired:
        return f"llvm-profdata did not finish in {TIMEOUT_SECONDS}s"
    if done.returncode == 0:
        return None
    if done.returncode < 0:
        # A crash prints a stack, never a reason: say the signal and let the mode speak.
        return f"llvm-profdata was killed by signal {-done.returncode}"
    lines = [line for line in done.stderr.splitlines() if line.strip()]
    return lines[0].replace(str(path), path.name) if lines else f"exit {done.returncode}"


def describe(path):
    info = path.stat()
    written = datetime.fromtimestamp(info.st_mtime, timezone.utc).strftime("%H:%M:%S")
    try:
        with open(path, "rb") as f:
            head = f.read(16).hex(" ")
    except OSError as error:
        head = f"unreadable ({error.strerror})"
    return f"{info.st_size} bytes, mode {stat.filemode(info.st_mode)}, written {written}Z, starts {head}"


def allowed_drops(total):
    return min(MAX_DROPPED, total // 100)


def main(profraw_dir, quarantine_dir):
    profdata = llvm_profdata()
    files = sorted(Path(profraw_dir).glob("*.profraw"))
    with ThreadPoolExecutor(WORKERS) as pool:
        verdicts = list(pool.map(lambda path: why_unusable(profdata, path), files))
    unusable = [(path, why) for path, why in zip(files, verdicts) if why]
    print(f"{len(files) - len(unusable)} of {len(files)} profiles are usable")
    if not unusable:
        return 0
    Path(quarantine_dir).mkdir(parents=True, exist_ok=True)
    for path, why in unusable:
        print(f"::warning title=Unusable profile::dropped {path.name}: {why}; {describe(path)}")
        shutil.move(str(path), str(Path(quarantine_dir, path.name)))
    allowed = allowed_drops(len(files))
    summary = os.environ.get("GITHUB_STEP_SUMMARY")
    if summary:
        with open(summary, "a", encoding="utf-8") as out:
            out.write(
                f"\n**Coverage profiles dropped:** {len(unusable)} of {len(files)} "
                f"(at most {allowed} tolerated): "
                + ", ".join(f"`{path.name}`" for path, _ in unusable)
                + "\n"
            )
    if len(unusable) > allowed:
        print(
            f"::error::{len(unusable)} of {len(files)} profiles were unusable (at most "
            f"{allowed} are tolerated). Coverage would silently miss what those test processes "
            f"ran; they are listed above and kept in {quarantine_dir}."
        )
        return 1
    print(f"Dropped {len(unusable)} (at most {allowed} are tolerated); coverage misses those processes.")
    return 0


if __name__ == "__main__":
    if len(sys.argv) != 3:
        sys.exit(__doc__)
    sys.exit(main(sys.argv[1], sys.argv[2]))
