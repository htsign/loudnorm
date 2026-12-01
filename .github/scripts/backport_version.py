"""Compute the version to put on develop when backporting hotfixes from main.

Usage: python3 backport_version.py BASE DEVELOP MAIN
BASE is the version at the merge base of main and develop (their newest common commit), i.e. main's version
before the first hotfix that has not been merged back into develop yet. If DEVELOP has not moved from BASE,
the result is MAIN; otherwise it is DEVELOP with its patch raised by the number of hotfixes
(MAIN's patch - BASE's patch). Hotfixes only raise the patch, so MAIN must share BASE's major and minor.
"""
import re
import sys

PATTERN = re.compile(r"(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)")


def parse(name, version):
    m = PATTERN.fullmatch(version)
    if not m:
        raise ValueError(f"{name} version '{version}' is not in X.Y.Z form")
    return tuple(int(x) for x in m.groups())


def next_version(base, develop, main):
    b = parse("base", base)
    d = parse("develop", develop)
    m = parse("main", main)
    if m[:2] != b[:2]:
        raise ValueError(f"main version {main} changes major or minor from base {base}; hotfixes only raise the patch")
    if m < b:
        raise ValueError(f"main version {main} is below base {base}")
    if d < b:
        raise ValueError(f"develop version {develop} is below base {base}")
    return f"{d[0]}.{d[1]}.{d[2] + m[2] - b[2]}"


if __name__ == "__main__":
    if len(sys.argv) != 4:
        sys.exit("Usage: python3 backport_version.py BASE DEVELOP MAIN")
    try:
        print(next_version(*sys.argv[1:]))
    except ValueError as e:
        sys.exit(str(e))
