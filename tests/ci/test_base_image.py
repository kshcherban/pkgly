# ABOUTME: Checks which PR changes allow integration tests to reuse the base image.
# ABOUTME: Exercises Git diffs against real commits, including renames and mixed changes.
from pathlib import Path
import subprocess
import tempfile
import unittest


SCRIPT = Path(__file__).resolve().parents[2] / "scripts/ci/base-image.sh"


class BaseImageTest(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.repo = Path(directory.name)
        self.git("init", "-q")
        self.git("config", "user.name", "CI")
        self.git("config", "user.email", "ci@example.invalid")
        (self.repo / "Dockerfile").write_text("FROM scratch\n")
        self.base = self.commit()

    def git(self, *args):
        return subprocess.check_output(["git", *args], cwd=self.repo, text=True).strip()

    def commit(self):
        self.git("add", "-A")
        self.git("commit", "-qm", "test")
        return self.git("rev-parse", "HEAD")

    def image(self, base):
        return subprocess.check_output(
            ["bash", SCRIPT, base, "ghcr.io/example/pkgly"], cwd=self.repo, text=True
        ).strip()

    def test_only_docs_charts_and_tests_reuse_exact_base(self):
        for path in ("docs/ci.md", "charts/Chart.yaml", "tests/integration/test.sh"):
            target = self.repo / path
            target.parent.mkdir(parents=True, exist_ok=True)
            target.touch()
        self.commit()
        self.assertEqual(self.image(self.base), f"ghcr.io/example/pkgly:{self.base}")

    def test_unknown_input_among_docs_requires_build(self):
        (self.repo / "docs").mkdir()
        (self.repo / "docs/ci.md").touch()
        (self.repo / ".dockerignore").touch()
        self.commit()
        self.assertEqual(self.image(self.base), "")

    def test_ci_and_root_readme_reuse_exact_base(self):
        for path in (".github/workflows/pr-checks.yml", "scripts/ci/base-image.sh", "README.md"):
            target = self.repo / path
            target.parent.mkdir(parents=True, exist_ok=True)
            target.touch()
        self.commit()
        self.assertEqual(self.image(self.base), f"ghcr.io/example/pkgly:{self.base}")

    def test_ci_changes_do_not_hide_build_inputs(self):
        for path in ("site/README.md", "crates/core/src/lib.rs", "scripts/build.sh", "Cargo.lock"):
            with self.subTest(path=path):
                base = self.git("rev-parse", "HEAD")
                (self.repo / "README.md").write_text(path)
                target = self.repo / path
                target.parent.mkdir(parents=True, exist_ok=True)
                target.touch()
                self.commit()
                self.assertEqual(self.image(base), "")

    def test_moving_build_input_into_docs_requires_build(self):
        (self.repo / "docs").mkdir()
        self.git("mv", "Dockerfile", "docs/example")
        self.commit()
        self.assertEqual(self.image(self.base), "")

    def test_runner_tag_tracks_docker_context_and_maven_pom(self):
        def runner_tag():
            return subprocess.check_output(
                ["bash", SCRIPT.with_name("runner-tag.sh")], cwd=self.repo, text=True
            ).strip()

        dockerfile = self.repo / "tests/docker/Dockerfile.test-runner"
        pom = self.repo / "tests/fixtures/maven/simple-lib/pom.xml"
        for path in (dockerfile, pom):
            path.parent.mkdir(parents=True)
            path.touch()
        self.commit()
        initial = runner_tag()
        self.assertRegex(initial, r"^test-runner-[0-9a-f]{40}$")
        (self.repo / "README.md").touch()
        self.commit()
        self.assertEqual(runner_tag(), initial)
        pom.write_text("<project/>")
        self.commit()
        updated = runner_tag()
        self.assertNotEqual(updated, initial)
        dockerfile.write_text("FROM scratch\n")
        self.commit()
        self.assertNotEqual(runner_tag(), updated)
