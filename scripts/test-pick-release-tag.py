"""Tests for pick-release-tag.py, run as the workflow runs it: a separate process, its exit code
and its one line of output. Only exit 0 with `run <tag>` or `skip <tag>` is an answer; every
other ending fails the released-app leg."""
import subprocess
import sys
import tempfile
from pathlib import Path

SCRIPT = Path(__file__).resolve().parent / "pick-release-tag.py"


def pick(first, tags=None, tags_file=None):
    """`(exit code, stdout)` of the picker given `tags` (one per line) on stdin or a file."""
    args = [sys.executable, "-I", str(SCRIPT), first]
    if tags_file is not None:
        args.append(str(tags_file))
    done = subprocess.run(args, input="\n".join(tags or []), capture_output=True, text=True)
    return done.returncode, done.stdout.strip()


def main():
    # The newest app release, by version: other tags are not app releases.
    assert pick("0.1.71", ["v0.1.71", "flow-runner-abc1234", "v0.1.100", "v0.1.9"]) == (
        0,
        "run v0.1.100",
    )
    assert pick("0.1.71", ["v0.1.71"]) == (0, "run v0.1.71")
    # Older than the first release with store-smoke: skipped, and said so.
    assert pick("0.1.71", ["v0.1.70", "v0.1.9", "flow-runner-x"]) == (0, "skip v0.1.70")

    # Anything else fails, and never as a skip.
    for first in ["0.1.72-rc1", "v0.1.71", "", "0.1"]:
        code, out = pick(first, ["v0.1.70"])
        assert code not in (0, 1) and "skip" not in out, (first, code, out)
    code, out = pick("0.1.71", ["v0.1.70", "v0.2"])
    assert code not in (0, 1) and "skip" not in out, (code, out)
    code, out = pick("0.1.71", ["flow-runner-x"])
    assert code not in (0, 1) and "skip" not in out, (code, out)
    # A crash (here, a tags file that is not there) is no answer either.
    with tempfile.TemporaryDirectory() as d:
        code, out = pick("0.1.71", tags_file=Path(d) / "missing.txt")
    assert code != 0 and out == "", (code, out)
    with tempfile.TemporaryDirectory() as d:
        tags = Path(d) / "tags.txt"
        tags.write_text("v0.1.71\nv0.1.70\n")
        assert pick("0.1.71", tags_file=tags) == (0, "run v0.1.71")

    print("pick-release-tag: ok")
    return 0


if __name__ == "__main__":
    sys.exit(main())
