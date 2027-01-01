#!/usr/bin/env python3
# ABOUTME: Summarizes integration test results and extracts ANSI-stripped failure excerpts.
# ABOUTME: Emits terminal tables, GitHub Actions annotations, and Markdown step summaries.
import argparse
from pathlib import Path
import re
import secrets
import sys


ANSI_ESCAPE = re.compile(r"\x1b\[[0-9;]*[A-Za-z]")
REQUEST_ID_PATTERN = re.compile(r"x-request-id:\s*([A-Za-z0-9-]+)", re.IGNORECASE)
FAILURE_MARKERS = ("✗ FAIL", "Error:", "      | ", "AssertionError", "Traceback", "FAILED")
MAX_EXCERPT_LINES = 80
FALLBACK_TAIL_LINES = 40
PKGLY_LOG_TAIL_LINES = 200
PKGLY_HIGHLIGHT_LIMIT = 200


def strip_ansi(text):
    return ANSI_ESCAPE.sub("", text)


def load_records(records_path):
    records = []
    if not records_path.exists():
        return records
    for raw_line in records_path.read_text(errors="replace").splitlines():
        line = raw_line.strip()
        if not line:
            continue
        parts = line.split("\t")
        if len(parts) != 4:
            continue
        suite, phase, status, duration = parts
        records.append({
            "suite": suite,
            "phase": phase,
            "status": status,
            "duration": duration,
        })
    return records


def extract_failure_excerpt(log_path):
    if not log_path.exists():
        return [f"(log file not found: {log_path})"]
    lines = strip_ansi(log_path.read_text(errors="replace")).splitlines()
    if not lines:
        return ["(empty log file)"]

    selected_indices = set()
    for idx, line in enumerate(lines):
        if any(marker in line for marker in FAILURE_MARKERS):
            selected_indices.add(idx)
            if "✗ FAIL" in line and "Testing:" not in line and idx > 0 and "Testing:" in lines[idx - 1]:
                selected_indices.add(idx - 1)

    if selected_indices:
        excerpt = [lines[i] for i in sorted(selected_indices)]
        if len(excerpt) > MAX_EXCERPT_LINES:
            excerpt = excerpt[:MAX_EXCERPT_LINES] + [f"... (truncated; see {log_path})"]
        return excerpt

    return lines[-FALLBACK_TAIL_LINES:]


def pick_annotation_message(excerpt):
    for line in excerpt:
        stripped = line.strip()
        if "Error:" in stripped:
            return sanitize_command_data(stripped)
    for line in excerpt:
        stripped = line.strip()
        if stripped:
            return sanitize_command_data(stripped)
    return "Suite failed; see logs for details."


def sanitize_command_data(value):
    return value.replace("%", "%25").replace("\r", "%0D").replace("\n", "%0A")


def print_terminal_table(records, wall_seconds):
    suite_w = max([len("Suite")] + [len(r["suite"]) for r in records])
    phase_w = max([len("Phase")] + [len(r["phase"]) for r in records])
    status_w = max([len("Status")] + [len(r["status"]) for r in records])
    dur_w = max([len("Duration")] + [len(f"{r['duration']}s") for r in records])

    header = f"{'Suite':<{suite_w}}  {'Phase':<{phase_w}}  {'Status':<{status_w}}  {'Duration':>{dur_w}}"
    sep = "-" * len(header)
    print("")
    print(header)
    print(sep)
    for record in records:
        duration_label = f"{record['duration']}s"
        print(
            f"{record['suite']:<{suite_w}}  {record['phase']:<{phase_w}}  "
            f"{record['status']:<{status_w}}  {duration_label:>{dur_w}}"
        )
    print(sep)
    passed = sum(1 for r in records if r["status"] == "PASS")
    failed = sum(1 for r in records if r["status"] != "PASS")
    print(f"Total: {len(records)}  Passed: {passed}  Failed: {failed}  Wall time: {wall_seconds}s")


def extract_request_ids(failed_entries):
    request_ids = set()
    for _, _, excerpt in failed_entries:
        for line in excerpt:
            for match in REQUEST_ID_PATTERN.finditer(line):
                request_ids.add(match.group(1))
    return request_ids


def extract_pkgly_highlights(pkgly_lines, request_ids, limit=PKGLY_HIGHLIGHT_LIMIT):
    matches = [
        line for line in pkgly_lines
        if " WARN " in line or " ERROR " in line or any(req_id in line for req_id in request_ids)
    ]
    return matches[-limit:]


def emit_safe_raw_lines(lines, github_actions):
    if not github_actions:
        for line in lines:
            print(line)
        return
    token = secrets.token_hex(16)
    print(f"::stop-commands::{token}")
    for line in lines:
        print(line)
    print(f"::{token}::")


def print_failure_details(failed_entries, github_actions=False):
    if not failed_entries:
        return
    print("")
    print("Failure Details")
    print("===============")
    for suite, log_path, excerpt in failed_entries:
        print(f"\n--- {suite} ({log_path}) ---")
        emit_safe_raw_lines(excerpt, github_actions)


def emit_github_actions_output(failed_entries, results_dir):
    if not failed_entries:
        return
    print("")
    for suite, log_path, excerpt in failed_entries:
        message = pick_annotation_message(excerpt)
        print(f"::error title=Integration suite failed: {suite}::{message}")
        print(f"::group::Full log: {suite}")
        if log_path.exists():
            raw_lines = strip_ansi(log_path.read_text(errors="replace")).splitlines()
            emit_safe_raw_lines(raw_lines, True)
        else:
            print(f"(log file not found: {log_path})")
        print("::endgroup::")

    pkgly_log = results_dir / "pkgly.log"
    if pkgly_log.exists():
        pkgly_lines = strip_ansi(pkgly_log.read_text(errors="replace")).splitlines()
        request_ids = extract_request_ids(failed_entries)
        highlights = extract_pkgly_highlights(pkgly_lines, request_ids)
        if highlights:
            print("::group::Pkgly warnings/errors and matching requests")
            emit_safe_raw_lines(highlights, True)
            print("::endgroup::")
        print(f"::group::Pkgly server logs (tail {PKGLY_LOG_TAIL_LINES})")
        emit_safe_raw_lines(pkgly_lines[-PKGLY_LOG_TAIL_LINES:], True)
        print("::endgroup::")


def write_github_summary(summary_path, records, wall_seconds, failed_entries):
    passed = sum(1 for r in records if r["status"] == "PASS")
    failed = sum(1 for r in records if r["status"] != "PASS")
    lines = [
        "## Integration Test Results",
        "",
        f"Total: {len(records)} | Passed: {passed} | Failed: {failed} | Wall time: {wall_seconds}s",
        "",
        "| Suite | Phase | Status | Duration |",
        "| --- | --- | --- | --- |",
    ]
    for record in records:
        lines.append(
            f"| {record['suite']} | {record['phase']} | {record['status']} | {record['duration']}s |"
        )
    for suite, _, excerpt in failed_entries:
        lines.extend([
            "",
            f"<details><summary>Failure details: <code>{suite}</code></summary>",
            "",
            "```text",
            *excerpt,
            "```",
            "",
            "</details>",
        ])
    lines.append("")
    summary_path.parent.mkdir(parents=True, exist_ok=True)
    with summary_path.open("a", encoding="utf-8") as handle:
        handle.write("\n".join(lines))


def parse_args(argv):
    parser = argparse.ArgumentParser(description="Summarize integration test results.")
    parser.add_argument("--results-dir", type=Path, required=True)
    parser.add_argument("--records", type=Path, required=True)
    parser.add_argument("--wall-seconds", type=int, required=True)
    parser.add_argument("--github-summary", default="")
    parser.add_argument("--github-actions", action="store_true")
    return parser.parse_args(argv)


def main(argv=None):
    args = parse_args(argv)
    records = load_records(args.records)
    print_terminal_table(records, args.wall_seconds)

    failed_entries = []
    for record in records:
        if record["status"] != "PASS":
            log_path = args.results_dir / f"{record['suite']}.log"
            failed_entries.append((record["suite"], log_path, extract_failure_excerpt(log_path)))

    print_failure_details(failed_entries, args.github_actions)
    if args.github_actions:
        emit_github_actions_output(failed_entries, args.results_dir)
    if args.github_summary:
        write_github_summary(Path(args.github_summary), records, args.wall_seconds, failed_entries)
    return 0


if __name__ == "__main__":
    sys.exit(main())
