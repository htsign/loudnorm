"""Merge main into a backport branch cut from develop, resolving the version conflict in Cargo.toml and Cargo.lock.

Usage: python3 backport_merge.py MAIN_REF
Run at the repository root, on the backport branch. Merges MAIN_REF with --no-ff, sets the version in Cargo.toml
and Cargo.lock to the one from backport_version.next_version, and prints it.
Exit status:
  0  merged; the new version is printed
  1  other error (wrong arguments, versions that break the hotfix rules, more than one merge base, a failing git
     command or file operation, a merge already in progress, uncommitted changes in the index or in tracked files);
     the message is printed to stderr. A merge this script has started is aborted; a merge that was already in
     progress is left untouched
  2  conflicts outside the version lines; the merge is aborted and the conflicted files are printed to stderr
  3  nothing to backport (no difference from the merge-base to MAIN_REF)
"""
import re
import subprocess
import sys
import tempfile
from pathlib import Path

from backport_version import next_version

VERSIONED_FILES = ("Cargo.toml", "Cargo.lock")
PACKAGE_NAME = re.compile(r'^name = "([^"]*)"$', re.MULTILINE)
PACKAGE_VERSION = re.compile(r'^(version = ")([^"]*)(")$', re.MULTILINE)


def git(*args, check=True):
    return subprocess.run(["git", *args], capture_output=True, encoding="utf-8", check=check)


def package_section(toml):
    return re.search(r"^\[package\]\n(.*?)(?=^\[|\Z)", toml, re.MULTILINE | re.DOTALL)


def package_name(toml):
    return PACKAGE_NAME.search(package_section(toml).group(1)).group(1)


def toml_version(rev):
    toml = git("show", f"{rev}:Cargo.toml").stdout
    return PACKAGE_VERSION.search(package_section(toml).group(1)).group(2)


def replace_toml_version(toml, version):
    section = package_section(toml)
    body = PACKAGE_VERSION.sub(rf"\g<1>{version}\g<3>", section.group(1), count=1)
    return toml[: section.start(1)] + body + toml[section.end(1) :]


def replace_lock_version(lock, name, version):
    pattern = re.compile(rf'(^name = "{re.escape(name)}"\nversion = ")[^"]*(")', re.MULTILINE)
    return pattern.sub(rf"\g<1>{version}\g<2>", lock, count=1)


def replace_version(path, text, name, version):
    if path == "Cargo.toml":
        return replace_toml_version(text, version)
    return replace_lock_version(text, name, version)


def resolve_by_version(path, name, version):
    with tempfile.TemporaryDirectory() as tmp:
        files = []
        for stage in (2, 1, 3):
            shown = git("show", f":{stage}:{path}", check=False)
            if shown.returncode != 0:
                return False
            text = replace_version(path, shown.stdout, name, version)
            file = Path(tmp) / str(stage)
            file.write_text(text, encoding="utf-8", newline="\n")
            files.append(str(file))
        merged = git("merge-file", "--stdout", *files, check=False)
    if merged.returncode != 0:
        return False
    Path(path).write_text(merged.stdout, encoding="utf-8", newline="\n")
    git("add", path)
    return True


def set_version(path, name, version):
    file = Path(path)
    text = replace_version(path, file.read_text(encoding="utf-8"), name, version)
    file.write_text(text, encoding="utf-8", newline="\n")
    git("add", path)


def merge_in_progress():
    return git("rev-parse", "--quiet", "--verify", "MERGE_HEAD", check=False).returncode == 0


def backport(main_ref):
    if merge_in_progress():
        sys.exit("a merge is already in progress; conclude or abort it first")
    status = git("status", "--porcelain", "--untracked-files=no").stdout
    if status:
        sys.exit(f"uncommitted changes in the index or in tracked files; commit or stash them first:\n{status.rstrip()}")
    merge_bases = git("merge-base", "--all", "HEAD", main_ref).stdout.split()
    if len(merge_bases) != 1:
        sys.exit(f"HEAD and {main_ref} have {len(merge_bases)} merge bases; merge {main_ref} into develop by hand")
    merge_base = merge_bases[0]
    if git("diff", "--quiet", merge_base, main_ref, check=False).returncode == 0:
        sys.exit(3)
    try:
        version = next_version(toml_version(merge_base), toml_version("HEAD"), toml_version(main_ref))
    except ValueError as e:
        sys.exit(str(e))
    name = package_name(git("show", "HEAD:Cargo.toml").stdout)
    merge = git("merge", "--no-ff", "--no-commit", main_ref, check=False)
    if not merge_in_progress():
        sys.exit((merge.stderr or merge.stdout).strip() or f"git merge {main_ref} did not start a merge")
    conflicted = [path for path in git("diff", "-z", "--name-only", "--diff-filter=U").stdout.split("\0") if path]
    unresolved = []
    for path in conflicted:
        if path not in VERSIONED_FILES or not resolve_by_version(path, name, version):
            unresolved.append(path)
    if unresolved:
        git("merge", "--abort")
        print(f"Conflicts outside the version lines: {' '.join(unresolved)}", file=sys.stderr)
        sys.exit(2)
    for path in VERSIONED_FILES:
        set_version(path, name, version)
    git("commit", "--message", f"Backport {main_ref} into develop as v{version}")
    print(version)


def main():
    if len(sys.argv) != 2:
        sys.exit("Usage: python3 backport_merge.py MAIN_REF")
    try:
        backport(sys.argv[1])
    except (subprocess.CalledProcessError, OSError) as e:
        if merge_in_progress():
            git("merge", "--abort", check=False)
        stderr = e.stderr.strip() if isinstance(e, subprocess.CalledProcessError) else ""
        sys.exit(stderr or str(e))


if __name__ == "__main__":
    main()
