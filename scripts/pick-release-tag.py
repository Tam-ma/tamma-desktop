"""The newest app release, and whether the live store smoke runs its tammad.

    python3 -I scripts/pick-release-tag.py FIRST_VERSION TAGS_FILE

The tags (one per line, `gh release list --json tagName`) come from TAGS_FILE. App
releases are tagged v<major>.<minor>.<patch>; tags not starting with `v` and a digit are not
app releases (flow-runner-*, say). Prints one line, ended by `\n` on every platform, and exits 0:

    run <tag>    the newest release is FIRST_VERSION or later
    skip <tag>   it is older: its tammad has no store-smoke

Any other ending is no answer, and the workflow fails on it: 2 when FIRST_VERSION or a v-tag is
not <major>.<minor>.<patch> or the arguments are wrong, 3 when no tag is an app release, 1 when the script itself fails.
"""
import re
import sys
from pathlib import Path

VERSION = re.compile(r"([0-9]+)\.([0-9]+)\.([0-9]+)")


def version(text):
    m = VERSION.fullmatch(text)
    return tuple(map(int, m.groups())) if m else None


def main(argv):
    if len(argv) != 2:
        print("usage: pick-release-tag.py FIRST_VERSION TAGS_FILE", file=sys.stderr)
        return 2
    first = version(argv[0])
    if first is None:
        print("FIRST_VERSION is not <major>.<minor>.<patch>", file=sys.stderr)
        return 2
    text = Path(argv[1]).read_text()
    found = []
    for tag in text.split():
        if not re.match(r"v[0-9]", tag):
            continue
        v = version(tag[1:])
        if v is None:
            print(f"the tag {tag} is not v<major>.<minor>.<patch>", file=sys.stderr)
            return 2
        found.append((v, tag))
    if not found:
        print("no tag is an app release (v<major>.<minor>.<patch>)", file=sys.stderr)
        return 3
    newest, tag = max(found)
    # Windows' Python ends a piped line with \r\n, and the workflow's tag would keep the \r.
    sys.stdout.reconfigure(newline="\n")
    print(f"{'run' if newest >= first else 'skip'} {tag}")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
