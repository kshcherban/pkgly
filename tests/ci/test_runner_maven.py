# ABOUTME: Checks Maven cache preparation in the integration runner.
# ABOUTME: Guards against plugin prefix lookups on a cold Maven repository.
from pathlib import Path
import shlex
import unittest


class RunnerMavenTest(unittest.TestCase):
    def test_preload_avoids_plugin_prefix_resolution(self):
        dockerfile = Path(__file__).resolve().parents[1] / "docker/Dockerfile.test-runner"
        lines = dockerfile.read_text().replace("\\\n", " ").splitlines()
        command = next(line for line in lines if line.startswith("RUN mvn "))
        args = shlex.split(command)
        for arg in args:
            self.assertNotEqual(arg.count(":"), 1, arg)
        self.assertIn("deploy", args)
        self.assertIn("-Dmaven.install.skip=true", args)
        self.assertIn("-Dmaven.deploy.skip=true", args)
