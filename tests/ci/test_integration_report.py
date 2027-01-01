# ABOUTME: Unit tests for the integration test summary and failure report script.
# ABOUTME: Verifies terminal tables, ANSI-stripped failure excerpts, and GitHub Actions output.
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest


REPORT_SCRIPT = Path(__file__).resolve().parents[2] / "scripts/ci/integration-report.py"


class IntegrationReportTest(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.results_dir = Path(directory.name) / "results"
        self.results_dir.mkdir()
        self.records = self.results_dir / "records.tsv"
        self.summary = Path(directory.name) / "summary.md"

    def run_report(self, wall_seconds=42, github_actions=False, github_summary=True):
        cmd = [
            sys.executable,
            str(REPORT_SCRIPT),
            "--results-dir",
            str(self.results_dir),
            "--records",
            str(self.records),
            "--wall-seconds",
            str(wall_seconds),
        ]
        if github_summary:
            cmd.extend(["--github-summary", str(self.summary)])
        if github_actions:
            cmd.append("--github-actions")
        return subprocess.run(cmd, capture_output=True, text=True, check=False)

    def test_passing_run_renders_table_and_summary_without_failure_blocks(self):
        self.records.write_text(
            "npm\tparallel\tPASS\t18\n"
            "s3\tserial\tPASS\t24\n"
        )
        (self.results_dir / "npm.log").write_text("all good\n")
        (self.results_dir / "s3.log").write_text("all good\n")

        result = self.run_report(wall_seconds=31)
        self.assertEqual(result.returncode, 0, result.stderr)

        for token in ("Suite", "Phase", "Status", "Duration", "npm", "parallel", "PASS", "18s", "s3", "serial", "24s", "31s"):
            self.assertIn(token, result.stdout)
        self.assertIn("Passed: 2", result.stdout)
        self.assertIn("Failed: 0", result.stdout)
        self.assertIn("Total: 2", result.stdout)
        self.assertNotIn("Failure Details", result.stdout)

        summary_text = self.summary.read_text()
        self.assertIn("## Integration Test Results", summary_text)
        self.assertIn("| npm | parallel | PASS | 18s |", summary_text)
        self.assertIn("| s3 | serial | PASS | 24s |", summary_text)
        self.assertIn("31s", summary_text)
        self.assertNotIn("<details>", summary_text)

    def test_failing_run_extracts_structured_failures_and_emits_gha_annotations(self):
        self.records.write_text(
            "npm\tparallel\tPASS\t12\n"
            "maven\tparallel\tFAIL\t37\n"
        )
        (self.results_dir / "npm.log").write_text("ok\n")
        (self.results_dir / "maven.log").write_text(
            "=== Maven Integration Tests ===\n"
            "  Testing: deploy artifact ... \x1b[0;32m✓ PASS\x1b[0m\n"
            "  Testing: resolve proxy artifact ... \x1b[0;31m✗ FAIL\x1b[0m\n"
            "\x1b[0;31m    Error: Expected HTTP 200, got 502\x1b[0m\n"
            "\x1b[1;33m    Command output (stored in /results/logs/pkgly-cmd-1234.log):\x1b[0m\n"
            "      | [ERROR] Failed to execute goal\n"
            "      | [ERROR] Return code is: 502\n"
            "  Tests passed: 1\n"
        )
        pkgly_lines = [f"2027-01-01 INFO line-{i}" for i in range(1, 251)]
        (self.results_dir / "pkgly.log").write_text("\n".join(pkgly_lines) + "\n")

        result = self.run_report(wall_seconds=38, github_actions=True)
        self.assertEqual(result.returncode, 0, result.stderr)

        self.assertIn("Failure Details", result.stdout)
        self.assertIn("resolve proxy artifact", result.stdout)
        self.assertIn("Expected HTTP 200, got 502", result.stdout)
        self.assertIn("[ERROR] Return code is: 502", result.stdout)
        self.assertIn(str(self.results_dir / "maven.log"), result.stdout)
        self.assertNotIn("\x1b[0;31m", result.stdout)

        self.assertIn(
            "::error title=Integration suite failed: maven::Error: Expected HTTP 200, got 502",
            result.stdout,
        )
        self.assertIn("::group::Full log: maven", result.stdout)
        self.assertIn("::endgroup::", result.stdout)
        self.assertIn("::group::Pkgly server logs (tail 200)", result.stdout)
        self.assertIn("line-250", result.stdout)
        self.assertIn("line-51", result.stdout)
        self.assertNotIn("line-50\n", result.stdout)

        summary_text = self.summary.read_text()
        self.assertIn("<details><summary>Failure details: <code>maven</code></summary>", summary_text)
        self.assertIn("Expected HTTP 200, got 502", summary_text)
        self.assertNotIn("\x1b[", summary_text)

    def test_early_crash_falls_back_to_last_40_lines(self):
        self.records.write_text("debian\tparallel\tFAIL\t9\n")
        lines = [f"output line {i}" for i in range(1, 61)]
        (self.results_dir / "debian.log").write_text("\n".join(lines) + "\n")

        result = self.run_report(wall_seconds=9)
        self.assertEqual(result.returncode, 0, result.stderr)

        self.assertIn("output line 21", result.stdout)
        self.assertIn("output line 60", result.stdout)
        self.assertNotIn("output line 20\n", result.stdout)

        summary_text = self.summary.read_text()
        self.assertIn("<details><summary>Failure details: <code>debian</code></summary>", summary_text)
        self.assertIn("output line 60", summary_text)

    def test_raw_workflow_commands_are_stopped_under_github_actions(self):
        self.records.write_text("npm\tparallel\tFAIL\t14\n")
        (self.results_dir / "npm.log").write_text(
            "  Testing: publish ... \x1b[0;31m✗ FAIL\x1b[0m\n"
            "    Error: bad response\n"
            "      | ::error::fake\n"
            "      | ::endgroup::\n"
        )
        (self.results_dir / "pkgly.log").write_text("server line\n::error::from-server\n")

        result = self.run_report(wall_seconds=14, github_actions=True)
        self.assertEqual(result.returncode, 0, result.stderr)

        lines = result.stdout.splitlines()
        active_token = None
        stopped_blocks = 0
        saw_real_error = False
        saw_real_endgroup = False
        for line in lines:
            if line.startswith("::stop-commands::"):
                self.assertIsNone(active_token, "nested stop-commands without resume")
                token = line.split("::stop-commands::", 1)[1]
                self.assertRegex(token, r"^[0-9a-f]+$")
                active_token = token
                stopped_blocks += 1
            elif active_token is not None and line == f"::{active_token}::":
                active_token = None
            elif "::error::fake" in line or line.strip().endswith("::endgroup::") and line.strip().startswith("|"):
                self.assertIsNotNone(active_token, f"raw command leaked outside stop-commands: {line}")
            elif line.startswith("::error title=Integration suite failed: npm::"):
                self.assertIsNone(active_token, "real ::error:: emitted inside stop-commands")
                saw_real_error = True
            elif line == "::endgroup::":
                self.assertIsNone(active_token, "real ::endgroup:: emitted inside stop-commands")
                saw_real_endgroup = True
            elif "::error::from-server" in line:
                self.assertIsNotNone(active_token, "pkgly.log command leaked outside stop-commands")

        self.assertIsNone(active_token, "stop-commands was never resumed")
        self.assertGreaterEqual(stopped_blocks, 3)
        self.assertTrue(saw_real_error)
        self.assertTrue(saw_real_endgroup)

    def test_pkgly_highlights_surface_warnings_errors_and_matching_request_ids(self):
        self.records.write_text("python_virtual\tparallel\tFAIL\t42\n")
        (self.results_dir / "python_virtual.log").write_text(
            "  Testing: fetch urllib3 ... \x1b[0;31m✗ FAIL\x1b[0m\n"
            "    Error: Could not fetch both virtual indexes\n"
            "      | x-request-id: 896f3b6f-c305-493b-9ad4-a0bd00807afd\n"
        )
        pkgly_lines = [
            "pkgly-1  | 2027-01-01T22:53:32Z DEBUG unrelated early line",
            "pkgly-1  | 2027-01-01T22:53:32Z  WARN pkgly::repository::python::proxy: upstream 503",
            "pkgly-1  | 2027-01-01T22:53:32Z DEBUG request_id=896f3b6f-c305-493b-9ad4-a0bd00807afd status=502",
        ] + [f"pkgly-1  | 2027-01-01T22:55:00Z DEBUG trailing-line-{i}" for i in range(1, 251)]
        (self.results_dir / "pkgly.log").write_text("\n".join(pkgly_lines) + "\n")

        result = self.run_report(wall_seconds=122, github_actions=True)
        self.assertEqual(result.returncode, 0, result.stderr)

        highlights_header = "::group::Pkgly warnings/errors and matching requests"
        tail_header = "::group::Pkgly server logs (tail 200)"
        self.assertIn(highlights_header, result.stdout)
        self.assertIn(tail_header, result.stdout)

        highlights_section = result.stdout.split(highlights_header, 1)[1].split("::endgroup::", 1)[0]
        self.assertIn("upstream 503", highlights_section)
        self.assertIn("896f3b6f-c305-493b-9ad4-a0bd00807afd", highlights_section)
        self.assertNotIn("unrelated early line", highlights_section)
        self.assertNotIn("trailing-line-250", highlights_section)
        self.assertIn("::stop-commands::", highlights_section)

