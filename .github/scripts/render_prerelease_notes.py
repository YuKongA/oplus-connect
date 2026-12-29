#!/usr/bin/env python3
"""Render dynamic title and release notes for the rolling pre-release."""

from __future__ import annotations

import argparse
from datetime import datetime, timezone
import hashlib
from pathlib import Path
import subprocess
import sys
import tomllib
from urllib.parse import quote

MAX_RANGE_COMMITS = 30
RECENT_COMMITS_LIMIT = 10


def run_git(*args: str, check: bool = True) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        ["git", *args],
        check=check,
        capture_output=True,
        text=True,
        encoding="utf-8",
    )


def escape_md(text: str) -> str:
    return text.replace("&", "&amp;").replace("<", "&lt;").replace(">", "&gt;")


def escape_code_in_table(text: str) -> str:
    return text.replace("|", "\\|")


def format_utc(timestamp: int, *, date_only: bool = False) -> str:
    dt = datetime.fromtimestamp(timestamp, tz=timezone.utc)
    if date_only:
        return dt.strftime("%Y-%m-%d")
    return dt.strftime("%Y-%m-%d %H:%M:%S UTC")


def format_size(num_bytes: int) -> str:
    if num_bytes < 1024:
        return f"{num_bytes} B"
    units = ("KiB", "MiB", "GiB", "TiB")
    value = float(num_bytes)
    for unit in units:
        value /= 1024.0
        if value < 1024.0 or unit == units[-1]:
            return f"{value:.2f} {unit}"
    return f"{num_bytes} B"


def file_sha256(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as fh:
        while chunk := fh.read(1024 * 1024):
            digest.update(chunk)
    return digest.hexdigest()


def classify_asset(name: str) -> tuple[int, str]:
    if name.endswith(".pkg.tar.zst"):
        return (0, "Arch Linux (`x86_64`)")
    if name.endswith(".nar.zst"):
        return (1, "Nix (`x86_64-linux`)")
    if name.endswith(".dmg"):
        return (2, "macOS 14+ (`arm64`)")
    if name == "SHA256SUMS":
        return (99, "SHA-256 checksums")
    return (50, "Package")


def resolve_commit(ref: str) -> str | None:
    ref = ref.strip()
    if not ref:
        return None
    res = run_git("rev-parse", "--verify", "--quiet", f"{ref}^{{commit}}", check=False)
    if res.returncode != 0:
        return None
    return res.stdout.strip() or None


def is_ancestor(ancestor: str, descendant: str) -> bool:
    res = run_git("merge-base", "--is-ancestor", ancestor, descendant, check=False)
    return res.returncode == 0


def parse_commits(raw: str) -> list[dict[str, object]]:
    commits: list[dict[str, object]] = []
    for line in raw.splitlines():
        if not line:
            continue
        parts = line.split("\x1f", 4)
        if len(parts) != 5:
            continue
        sha, short_sha, ts_str, author, subject = parts
        commits.append(
            {
                "sha": sha,
                "short": short_sha,
                "timestamp": int(ts_str),
                "author": author,
                "subject": subject,
            }
        )
    return commits


def get_commit_info(commit: str) -> dict[str, object]:
    res = run_git(
        "show",
        "-s",
        "--abbrev=7",
        "--format=%H%x1f%h%x1f%ct%x1f%an%x1f%s",
        commit,
    )
    commits = parse_commits(res.stdout)
    if not commits:
        raise RuntimeError(f"Failed to read git metadata for commit {commit}")
    return commits[0]


def get_commits(rev_spec: str, limit: int) -> list[dict[str, object]]:
    res = run_git(
        "log",
        f"-n{limit}",
        "--abbrev=7",
        "--format=%H%x1f%h%x1f%ct%x1f%an%x1f%s",
        rev_spec,
    )
    return parse_commits(res.stdout)


def compute_pkgver(manifest_path: Path, commit: str) -> str:
    with manifest_path.open("rb") as fh:
        base_ver = tomllib.load(fh)["package"]["version"]
    rev_count = run_git("rev-list", "--count", commit).stdout.strip()
    short_sha = run_git("rev-parse", "--short=7", commit).stdout.strip()
    return f"{base_ver}.r{rev_count}.g{short_sha}"


def format_commit_bullet(commit: dict[str, object], repo_url: str) -> str:
    sha = str(commit["sha"])
    short = str(commit["short"])
    date = format_utc(int(commit["timestamp"]), date_only=True)
    author = escape_md(str(commit["author"])).replace("*", "\\*")
    subject = escape_md(str(commit["subject"]))
    return f"- [`{short}`]({repo_url}/commit/{sha}) {subject} — *{author}* (`{date}`)"


def render_notes(args: argparse.Namespace) -> tuple[str, str]:
    server_url = args.server_url.rstrip("/")
    repo_url = f"{server_url}/{args.repo}"

    commit_sha = resolve_commit(args.commit)
    if not commit_sha:
        raise RuntimeError(f"Unable to resolve commit: {args.commit}")

    prev_sha = resolve_commit(args.prev_commit or "")
    pkgver = compute_pkgver(Path(args.manifest), commit_sha)
    head_commit = get_commit_info(commit_sha)
    head_short = str(head_commit["short"])

    title = f"Pre-release {pkgver}"
    build_time = datetime.now(timezone.utc).strftime("%Y-%m-%d %H:%M:%S UTC")

    lines: list[str] = [
        f"Automated rolling pre-release build from `{args.branch}`.",
        "",
        "## Build Info",
        "",
        f"- **Version**: `{pkgver}`",
        f"- **Branch**: `{args.branch}`",
        (
            f"- **Commit**: [`{head_short}`]({repo_url}/commit/{commit_sha}) — "
            f"{escape_md(str(head_commit['subject']))}"
        ),
        f"- **Author**: {escape_md(str(head_commit['author']))}",
        f"- **Commit Time**: `{format_utc(int(head_commit['timestamp']))}`",
        f"- **Build Time**: `{build_time}`",
    ]
    if args.run_id:
        run_label = f"#{args.run_number}" if args.run_number else args.run_id
        lines.append(
            f"- **Workflow Run**: [{run_label}]({repo_url}/actions/runs/{args.run_id})"
        )

    lines.append("")

    if prev_sha and prev_sha != commit_sha and is_ancestor(prev_sha, commit_sha):
        rev_range = f"{prev_sha}..{commit_sha}"
        total_commits = int(run_git("rev-list", "--count", rev_range).stdout.strip())
        prev_short = run_git("rev-parse", "--short=7", prev_sha).stdout.strip()
        commits = get_commits(rev_range, MAX_RANGE_COMMITS)
        lines.extend(
            [
                "## Commits",
                "",
                (
                    f"Changes since [`{prev_short}`]({repo_url}/commit/{prev_sha}) "
                    f"([compare `{prev_short}...{head_short}`]"
                    f"({repo_url}/compare/{prev_short}...{head_short})):"
                ),
                "",
            ]
        )
        for item in commits:
            lines.append(format_commit_bullet(item, repo_url))
        if total_commits > len(commits):
            remaining = total_commits - len(commits)
            lines.append(
                f"- ... and {remaining} more commit(s) (see full comparison above)."
            )
    else:
        commits = get_commits(commit_sha, RECENT_COMMITS_LIMIT)
        commit_word = "commit" if len(commits) == 1 else "commits"
        lines.extend(["## Recent Commits", ""])
        if prev_sha and prev_sha == commit_sha:
            lines.append(
                f"Rebuilt from the same commit as the previous pre-release. "
                f"Latest {len(commits)} {commit_word} on `{args.branch}`:"
            )
        else:
            lines.append(f"Latest {len(commits)} {commit_word} on `{args.branch}`:")
        lines.append("")
        for item in commits:
            lines.append(format_commit_bullet(item, repo_url))

    assets_dir = Path(args.assets_dir)
    if not assets_dir.is_dir():
        raise RuntimeError(f"Assets directory does not exist: {assets_dir}")

    asset_paths = [
        path
        for path in assets_dir.iterdir()
        if path.is_file() and not path.name.startswith(".")
    ]
    asset_paths.sort(key=lambda p: (classify_asset(p.name)[0], p.name))
    if not asset_paths:
        raise RuntimeError(f"No release assets found in {assets_dir}")

    lines.extend(
        [
            "",
            "## Files",
            "",
            "| File | Target | Size | SHA-256 |",
            "| --- | --- | --- | --- |",
        ]
    )

    encoded_tag = quote(args.tag, safe="")
    for path in asset_paths:
        _, target = classify_asset(path.name)
        size = format_size(path.stat().st_size)
        sha256 = file_sha256(path)
        download_url = (
            f"{repo_url}/releases/download/{encoded_tag}/{quote(path.name, safe='')}"
        )
        lines.append(
            f"| [`{escape_code_in_table(path.name)}`]({download_url}) | {target} | "
            f"{size} | `{sha256[:12]}` |"
        )

    checksums_path = assets_dir / "SHA256SUMS"
    if checksums_path.is_file():
        checksums_text = checksums_path.read_text(encoding="utf-8").strip()
        if checksums_text:
            lines.extend(
                [
                    "",
                    "<details>",
                    "<summary>SHA256SUMS</summary>",
                    "",
                    "```text",
                    checksums_text,
                    "```",
                    "",
                    "</details>",
                ]
            )

    notes = "\n".join(lines) + "\n"
    return title, notes


def main() -> int:
    parser = argparse.ArgumentParser(
        description="Render title and markdown notes for the rolling GitHub pre-release."
    )
    parser.add_argument("--repo", required=True, help="GitHub repository (owner/name)")
    parser.add_argument("--branch", required=True, help="Branch name (e.g. main)")
    parser.add_argument("--tag", default="pre-release", help="Release tag name")
    parser.add_argument("--commit", required=True, help="Target commit SHA or ref")
    parser.add_argument(
        "--prev-commit", default="", help="Previous pre-release commit SHA (optional)"
    )
    parser.add_argument(
        "--assets-dir", required=True, help="Directory containing staged release assets"
    )
    parser.add_argument(
        "--manifest",
        default="oplus-connect-gui/Cargo.toml",
        help="Path to Cargo.toml with base package version",
    )
    parser.add_argument("--run-id", default="", help="GitHub Actions run ID")
    parser.add_argument("--run-number", default="", help="GitHub Actions run number")
    parser.add_argument(
        "--server-url", default="https://github.com", help="GitHub server base URL"
    )
    parser.add_argument("--notes-out", required=True, help="Output file for release notes")
    parser.add_argument("--title-out", required=True, help="Output file for release title")

    args = parser.parse_args()
    title, notes = render_notes(args)

    Path(args.title_out).write_text(title + "\n", encoding="utf-8")
    Path(args.notes_out).write_text(notes, encoding="utf-8")
    return 0


if __name__ == "__main__":
    sys.exit(main())
