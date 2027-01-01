# ABOUTME: Guards CI workflow optimizations, Compose healthchecks, and test runner planning.
# ABOUTME: Verifies parallel/serial suite partitioning, .pypirc isolation, and workflow caching.
from pathlib import Path
import re
import subprocess
import unittest


REPO_ROOT = Path(__file__).resolve().parents[2]
RUN_SCRIPT = REPO_ROOT / "tests/run_integration_tests.sh"
EXPECTED_PARALLEL = [
    "ansible",
    "python_virtual",
    "npm",
    "maven",
    "nuget",
    "docker_proxy",
    "ruby",
    "php",
    "python",
    "go",
    "cargo",
    "helm",
    "docker",
    "debian",
    "mcp",
    "security",
    "web_refresh",
    "access_logs",
]
EXPECTED_SERIAL = ["s3", "storage_deletion", "terraform"]


def parse_plan(stdout):
    plan = {}
    for line in stdout.strip().splitlines():
        if "=" in line:
            key, value = line.split("=", 1)
            plan[key] = value
    return plan


def extract_yaml_job(workflow_text, job_name):
    match = re.search(rf"^  {re.escape(job_name)}:\n(.*?)(?=^  [a-zA-Z0-9_-]+:\n|\Z)", workflow_text, re.DOTALL | re.MULTILINE)
    if not match:
        raise AssertionError(f"Job '{job_name}' not found")
    return match.group(1)


class CiOptimizationsTest(unittest.TestCase):
    def run_list_plan(self, *args):
        return subprocess.run(
            ["bash", str(RUN_SCRIPT), "--list-plan", *args],
            capture_output=True,
            text=True,
            check=False,
        )

    def test_default_plan_orders_parallel_slowest_first_and_serial_last(self):
        result = self.run_list_plan()
        self.assertEqual(result.returncode, 0, result.stderr)
        plan = parse_plan(result.stdout)
        self.assertEqual(plan.get("jobs"), "4")
        self.assertEqual(plan.get("parallel", "").split(), EXPECTED_PARALLEL)
        self.assertEqual(plan.get("serial", "").split(), EXPECTED_SERIAL)

    def test_mixed_subset_partitions_and_deduplicates(self):
        result = self.run_list_plan("terraform", "maven", "s3", "npm", "maven")
        self.assertEqual(result.returncode, 0, result.stderr)
        plan = parse_plan(result.stdout)
        self.assertEqual(plan.get("parallel", "").split(), ["npm", "maven"])
        self.assertEqual(plan.get("serial", "").split(), ["s3", "terraform"])

    def test_jobs_and_results_dir_options_and_validation(self):
        ok_short = self.run_list_plan("-j", "1", "--results-dir", "/tmp/example", "maven")
        self.assertEqual(ok_short.returncode, 0, ok_short.stderr)
        self.assertEqual(parse_plan(ok_short.stdout).get("jobs"), "1")

        ok_long = self.run_list_plan("--jobs", "2", "maven")
        self.assertEqual(ok_long.returncode, 0, ok_long.stderr)
        self.assertEqual(parse_plan(ok_long.stdout).get("jobs"), "2")

        for bad in ("0", "abc", "-2", "65", "9223372036854775808"):
            with self.subTest(jobs=bad):
                res = self.run_list_plan("-j", bad)
                self.assertNotEqual(res.returncode, 0)

    def test_python_tests_isolate_pypirc_inside_workspace(self):
        for rel_path in ("tests/integration/test_python.sh", "tests/integration/test_python_virtual.sh"):
            with self.subTest(script=rel_path):
                content = (REPO_ROOT / rel_path).read_text()
                self.assertNotIn("$HOME/.pypirc", content)
                self.assertIn('PYPIRC_FILE="$WORKSPACE/.pypirc"', content)
                twine_lines = [line for line in content.splitlines() if "run_cmd twine upload" in line]
                self.assertGreater(len(twine_lines), 0)
                for line in twine_lines:
                    self.assertIn('--config-file "$PYPIRC_FILE"', line)

    def test_compose_healthcheck_intervals_are_2s(self):
        compose = (REPO_ROOT / "tests/docker/docker-compose.test.yml").read_text()
        for service in ("postgres", "rustfs", "docker"):
            with self.subTest(service=service):
                block = extract_yaml_job(compose, service)
                self.assertRegex(block, r"interval:\s*2s")

    def test_pr_checks_workflow_optimizations(self):
        workflow = (REPO_ROOT / ".github/workflows/pr-checks.yml").read_text()
        self.assertNotIn("ghcr.io/kshcherban/pkgly", workflow)
        self.assertNotIn("  chart-changes:\n", workflow)

        cargo_test = extract_yaml_job(workflow, "cargo-test")
        self.assertIn("cargo test --workspace --no-fail-fast", cargo_test)

        integration = extract_yaml_job(workflow, "integration-tests")
        self.assertIn("cache-to: type=gha,scope=pkgly-pr-amd64,mode=min,ignore-error=true", integration)
        self.assertIn("test-runner-buildcache", integration)
        self.assertIn("if: steps.images.outputs.check_runner_tools == 'true'", integration)
        self.assertIn("PKGLY_INTEGRATION_RESULTS_DIR:", integration)
        self.assertIn("PKGLY_TEST_JOBS:", integration)
        self.assertIn("if: failure()", integration)
        self.assertIn("path: tests/results", integration)
        self.assertIn("python_fixture_changed=true", integration)
        self.assertIn("git diff --quiet HEAD^1 HEAD -- tests/fixtures/python", integration)

        helm_lint = extract_yaml_job(workflow, "helm-lint")
        self.assertIn("fetch-depth: 2", helm_lint)
        self.assertNotIn("fetch-depth: 0", helm_lint)
        self.assertIn("if: github.event_name == 'pull_request'", helm_lint)

    def test_test_runner_cache_workflow_uses_registry_layer_cache(self):
        workflow = (REPO_ROOT / ".github/workflows/test-runner-cache.yml").read_text()
        login_pos = workflow.index("docker/login-action@")
        build_pos = workflow.index("docker/build-push-action@")
        self.assertLess(login_pos, build_pos)
        self.assertIn("cache-from:", workflow)
        self.assertIn("cache-to:", workflow)
        self.assertIn("test-runner-buildcache", workflow)

    def test_docker_image_and_release_workflow_optimizations(self):
        docker_image = (REPO_ROOT / ".github/workflows/docker-image.yml").read_text()
        pkglyctl = extract_yaml_job(docker_image, "pkglyctl")
        self.assertIn('CARGO_INCREMENTAL: "0"', pkglyctl)
        manifest = extract_yaml_job(docker_image, "manifest")
        self.assertNotIn("docker/setup-buildx-action@", manifest)

        release = (REPO_ROOT / ".github/workflows/release.yml").read_text()
        publish = extract_yaml_job(release, "publish")
        self.assertNotIn("docker/setup-buildx-action@", publish)

    def test_seed_database_waits_for_pkgly_health_and_loads_atomically(self):
        seeder = (REPO_ROOT / "tests/docker/seed-database.sh").read_text()
        self.assertNotIn("SELECT 1 FROM users LIMIT 1", seeder)
        self.assertIn("/dev/tcp/pkgly/8888", seeder)
        self.assertIn("GET /health HTTP/1.0", seeder)
        self.assertIn("-v ON_ERROR_STOP=1", seeder)
        self.assertIn("--single-transaction", seeder)

    def test_runner_results_isolation_startup_logs_terraform_logs_and_s3_docker_config(self):
        runner = RUN_SCRIPT.read_text()
        self.assertIn('mktemp -d "${RESULTS_DIR}/run-XXXXXX"', runner)
        self.assertNotIn('rm -f "${RESULTS_DIR}"/*.meta', runner)

        init_pos = runner.index('RUN_RESULTS_DIR="$(mktemp -d')
        up_pos = runner.index('"${COMPOSE_CMD[@]}" up -d')
        self.assertLess(init_pos, up_pos)

        self.assertIn("pkgly-terraform.log", runner)
        self.assertIn("pkgly-pre-terraform.log", runner)
        pre_tf_pos = runner.index('append_pkgly_phase_logs "pre-terraform"')
        tls_up_pos = runner.index('"${tls_compose[@]}" up -d --no-deps pkgly')
        self.assertLess(pre_tf_pos, tls_up_pos)
        self.assertIn('append_pkgly_phase_logs "terraform tls"', runner)
        self.assertIn('append_pkgly_phase_logs "terraform offline"', runner)
        self.assertIn('append_pkgly_phase_logs "post-terraform"', runner)
        self.assertIn('rm -f "${RUN_RESULTS_DIR}/pkgly-pre-terraform.log" "${RUN_RESULTS_DIR}/pkgly-terraform.log"', runner)

        for phase in ("PKGLY_S3_PHASE=post_restart", "PKGLY_S3_PHASE=cleanup"):
            with self.subTest(phase=phase):
                phase_pos = runner.index(phase)
                window = runner[max(0, phase_pos - 120):phase_pos + 120]
                self.assertIn("DOCKER_CONFIG=", window)

        self.assertIn('! python3 "$REPORT_SCRIPT"', runner)
        self.assertIn("stop_environment_if_requested", runner)

