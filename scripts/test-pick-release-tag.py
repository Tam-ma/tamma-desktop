"""Tests for pick-release-tag.py, run as the workflow runs it: a separate process, its exit code
and the exact bytes of its one line of output. Only exit 0 with `run <tag>\n` or `skip <tag>\n`
is an answer; every other ending fails the released-app leg."""
import subprocess
import sys
import tempfile
from pathlib import Path

SCRIPT = Path(__file__).resolve().parent / "pick-release-tag.py"


def run(args):
    """`(exit code, stdout bytes)` of the picker given `args`."""
    done = subprocess.run([sys.executable, "-I", str(SCRIPT), *args], capture_output=True)
    return done.returncode, done.stdout


def pick(first, tags):
    """The picker given `tags`, one per line, in a tags file."""
    with tempfile.TemporaryDirectory() as d:
        path = Path(d) / "tags.txt"
        path.write_text("\n".join(tags) + "\n")
        return run([first, str(path)])


def fails(result):
    code, out = result
    return code not in (0, 1) and b"skip" not in out


def main():
    # The newest app release, by version: other tags are not app releases. The line ends in a
    # bare \n on every platform, so a \r never reaches the tag.
    assert pick("0.1.71", ["v0.1.71", "flow-runner-abc1234", "v0.1.100", "v0.1.9"]) == (
        0,
        b"run v0.1.100\n",
    )
    assert pick("0.1.71", ["v0.1.71"]) == (0, b"run v0.1.71\n")
    # Older than the first release with store-smoke: skipped, and said so.
    assert pick("0.1.71", ["v0.1.70", "v0.1.9", "flow-runner-x"]) == (0, b"skip v0.1.70\n")

    # Anything else fails, and never as a skip.
    for first in ["0.1.72-rc1", "v0.1.71", "", "0.1"]:
        assert fails(pick(first, ["v0.1.70"])), first
    assert fails(pick("0.1.71", ["v0.1.70", "v0.2"]))
    assert fails(pick("0.1.71", ["flow-runner-x"]))
    # The tags file is required, and nothing more is taken.
    assert fails(run(["0.1.71"]))
    assert fails(run(["0.1.71", "a", "b"]))
    # A crash (here, a tags file that is not there) is no answer either.
    with tempfile.TemporaryDirectory() as d:
        code, out = run(["0.1.71", str(Path(d) / "missing.txt")])
    assert code != 0 and out == b"", (code, out)

    print("pick-release-tag: ok")
    return 0


if __name__ == "__main__":
    sys.exit(main())
