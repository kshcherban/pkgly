#!/usr/bin/env python3
# ABOUTME: Resolves and applies Pkgly release versions for the release workflow.
# ABOUTME: Keeps workspace, lockfile, chart, docs, and site package versions in sync.

from __future__ import annotations

import argparse
import re
import subprocess
from pathlib import Path

SEMVER_RE = re.compile(
    r"(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)"
    r"(?:-((?:0|[1-9]\d*|\d*[A-Za-z-][0-9A-Za-z-]*)"
    r"(?:\.(?:0|[1-9]\d*|\d*[A-Za-z-][0-9A-Za-z-]*))*))?"
    r"(?:\+([0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*))?",
    re.ASCII,
)

VERSION_FILES = (
    "Cargo.toml",
    "Cargo.lock",
    "charts/pkgly/Chart.yaml",
    "charts/pkgly/values.yaml",
    "docs/package.json",
    "docs/package-lock.json",
    "site/package.json",
    "site/package-lock.json",
)


def fail(message: str) -> None:
    raise SystemExit(f"error: {message}")


def parse_semver(value: str) -> re.Match[str] | None:
    return SEMVER_RE.fullmatch(value)


def normalize_version(raw: str) -> str:
    value = raw.strip()
    if not value:
        fail("version must not be empty")

    if value.startswith("v"):
        value = value[1:]

    if value.startswith("v"):
        fail("version must not contain a double 'v' prefix")

    if not parse_semver(value):
        fail(f"invalid semantic version: {raw.strip()}")

    return value


def workspace_version_from_text(text: str) -> str:
    section = ""
    for line in text.splitlines():
        stripped = line.strip()
        if stripped.startswith("[") and stripped.endswith("]"):
            section = stripped
            continue

        if section == "[workspace.package]":
            match = re.match(r'^version\s*=\s*"([^"]+)"', line)
            if match:
                value = match.group(1)
                if not parse_semver(value):
                    fail(f"workspace version is not semver: {value}")
                return value

    fail("could not find [workspace.package].version in Cargo.toml")


def workspace_version(root: Path) -> str:
    return workspace_version_from_text(
        (root / "Cargo.toml").read_text(encoding="utf-8")
    )


def latest_release_version(root: Path) -> str:
    result = subprocess.run(
        [
            "gh",
            "release",
            "list",
            "--exclude-drafts",
            "--limit",
            "1",
            "--json",
            "tagName",
            "--jq",
            ".[0].tagName // \"\"",
        ],
        cwd=root,
        capture_output=True,
        text=True,
    )
    if result.returncode != 0:
        fail(f"could not list GitHub releases: {result.stderr.strip()}")

    tag = result.stdout.strip()
    if not tag:
        return workspace_version(root)

    return normalize_version(tag)


def command_verify_tag(args: argparse.Namespace) -> None:
    root = Path(args.root)
    tag = args.version.strip()
    if not tag.startswith("v"):
        tag = f"v{tag}"
    bare_version = normalize_version(tag)

    result = subprocess.run(
        ["git", "rev-parse", "--verify", f"refs/tags/{tag}^{{commit}}"],
        cwd=root,
        capture_output=True,
        text=True,
    )
    if result.returncode != 0:
        fail(f"tag does not exist: {tag}")
    commit_sha = result.stdout.strip()

    result = subprocess.run(
        ["git", "show", f"{tag}:Cargo.toml"],
        cwd=root,
        capture_output=True,
        text=True,
    )
    if result.returncode != 0:
        fail(f"could not read Cargo.toml from tag {tag}")

    tagged_version = workspace_version_from_text(result.stdout)
    if tagged_version != bare_version:
        fail(f"tag {tag} contains version {tagged_version}, expected {bare_version}")

    print(commit_sha)


def bump_version(version: str, bump: str) -> str:
    match = parse_semver(version)
    if not match:
        fail(f"invalid semantic version: {version}")

    major, minor, patch = (int(match.group(index)) for index in range(1, 4))

    if bump == "major":
        major, minor, patch = major + 1, 0, 0
    elif bump == "minor":
        minor, patch = minor + 1, 0
    elif bump == "patch":
        patch += 1
    else:
        fail(f"unsupported bump type: {bump}")

    return f"{major}.{minor}.{patch}"


def write_output(path: str, values: dict[str, str]) -> None:
    with open(path, "a", encoding="utf-8") as handle:
        for key, value in values.items():
            handle.write(f"{key}={value}\n")


def replace_once(
    path: Path, pattern: str, replacement: str, label: str, **values: str
) -> None:
    text = path.read_text(encoding="utf-8")
    updated, count = re.subn(
        pattern,
        replacement.format(**values),
        text,
        count=1,
        flags=re.MULTILINE,
    )
    if count != 1:
        fail(f"could not find {label} in {path}")
    path.write_text(updated, encoding="utf-8")


def replace_count(
    path: Path, pattern: str, replacement: str, count: int, label: str, **values: str
) -> None:
    text = path.read_text(encoding="utf-8")
    updated, replaced = re.subn(
        pattern,
        replacement.format(**values),
        text,
        count=count,
        flags=re.MULTILINE,
    )
    if replaced != count:
        fail(f"expected {count} {label} entries in {path}, found {replaced}")
    path.write_text(updated, encoding="utf-8")


def update_cargo_toml(path: Path, version: str) -> None:
    lines = path.read_text(encoding="utf-8").splitlines(keepends=True)
    section = ""
    replaced = 0

    for index, line in enumerate(lines):
        stripped = line.strip()
        if stripped.startswith("[") and stripped.endswith("]"):
            section = stripped
            continue

        if section == "[workspace.package]" and re.match(r"^version\s*=", line):
            updated = re.sub(
                r'^(version\s*=\s*")[^"]*(")',
                lambda match: f"{match.group(1)}{version}{match.group(2)}",
                line,
                count=1,
            )
            if updated != line:
                lines[index] = updated
                replaced += 1

    if replaced != 1:
        fail(f"expected one [workspace.package].version in {path}, found {replaced}")

    path.write_text("".join(lines), encoding="utf-8")


def update_cargo_lock(path: Path, version: str) -> None:
    blocks = re.split(r"(?m)(?=^\[\[package\]\]$)", path.read_text(encoding="utf-8"))
    remaining = {"pkgly", "pkgly-cli"}

    for index, block in enumerate(blocks):
        name = re.search(r'(?m)^name = "([^"]+)"$', block)
        if not name or name[1] not in remaining or re.search(r"(?m)^source = ", block):
            continue

        updated, count = re.subn(
            r'(?m)^version = "[^"]*"$',
            f'version = "{version}"',
            block,
            count=1,
        )
        if count:
            blocks[index] = updated
            remaining.remove(name[1])

    if remaining:
        fail(f"missing package versions in {path}: {', '.join(sorted(remaining))}")

    path.write_text("".join(blocks), encoding="utf-8")


def command_resolve(args: argparse.Namespace) -> None:
    root = Path(args.root)

    if args.version:
        bare_version = normalize_version(args.version)
    else:
        previous = latest_release_version(root)
        bare_version = bump_version(previous, args.bump)

    version = f"v{bare_version}"
    write_output(args.output, {"version": version, "bare_version": bare_version})
    print(f"Resolved {version}")


def command_update(args: argparse.Namespace) -> None:
    root = Path(args.root)
    bare_version = normalize_version(args.version)

    update_cargo_toml(root / "Cargo.toml", bare_version)
    update_cargo_lock(root / "Cargo.lock", bare_version)
    replace_once(
        root / "charts/pkgly/Chart.yaml",
        r"^(appVersion:\s*).*$",
        r"\g<1>{version}",
        "appVersion",
        version=bare_version,
    )
    replace_once(
        root / "charts/pkgly/values.yaml",
        r'^(\s*serviceVersion:\s*)"[^"]*"',
        r'\g<1>"{version}"',
        "serviceVersion",
        version=bare_version,
    )
    replace_once(
        root / "docs/package.json",
        r'^(\s*"version"\s*:\s*")[^"]*(")',
        r"\g<1>{version}\g<2>",
        "package version",
        version=bare_version,
    )
    replace_count(
        root / "docs/package-lock.json",
        r'^(\s*"version"\s*:\s*")[^"]*(")',
        r"\g<1>{version}\g<2>",
        2,
        "package-lock version",
        version=bare_version,
    )
    replace_once(
        root / "site/package.json",
        r'^(\s*"version"\s*:\s*")[^"]*(")',
        r"\g<1>{version}\g<2>",
        "package version",
        version=bare_version,
    )
    replace_count(
        root / "site/package-lock.json",
        r'^(\s*"version"\s*:\s*")[^"]*(")',
        r"\g<1>{version}\g<2>",
        2,
        "package-lock version",
        version=bare_version,
    )

    for relative_path in VERSION_FILES:
        print(f"Updated {root / relative_path}")


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser()
    parser.add_argument("--root", default=".", help="repository root")
    subparsers = parser.add_subparsers(dest="command", required=True)

    resolve = subparsers.add_parser("resolve", help="resolve the release version")
    resolve.add_argument("--version", default="", help="explicit semver version")
    resolve.add_argument(
        "--bump", choices=("major", "minor", "patch"), default="minor"
    )
    resolve.add_argument("--output", required=True, help="GitHub output file")
    resolve.set_defaults(func=command_resolve)

    update = subparsers.add_parser("update", help="update version occurrences")
    update.add_argument("--version", required=True, help="release version")
    update.set_defaults(func=command_update)

    verify_tag = subparsers.add_parser(
        "verify-tag", help="verify an existing tag and print its commit"
    )
    verify_tag.add_argument("--version", required=True, help="release tag")
    verify_tag.set_defaults(func=command_verify_tag)

    return parser


def main() -> None:
    args = build_parser().parse_args()
    args.func(args)


if __name__ == "__main__":
    main()
