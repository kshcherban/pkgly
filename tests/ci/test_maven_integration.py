# ABOUTME: Guards the Maven integration suite against external upstream dependencies.
# ABOUTME: Confirms the seeded Maven proxy resolves artifacts from the local hosted repository.
import json
from pathlib import Path
import re
import unittest


class MavenIntegrationTest(unittest.TestCase):
    def test_proxy_route_uses_local_hosted_repository(self):
        root = Path(__file__).resolve().parents[1]
        seed = (root / "docker/seed-data.sql").read_text()
        repository = re.search(
            r"'([0-9a-f-]+)'::uuid,\s*'[0-9a-f-]+'::uuid,\s*'maven-proxy'",
            seed,
            re.DOTALL,
        )
        self.assertIsNotNone(repository)
        proxy_id = repository.group(1)
        config = re.search(
            rf"'{re.escape(proxy_id)}'::uuid,\s*'maven',\s*'([^']+)'::jsonb",
            seed,
            re.DOTALL,
        )
        self.assertIsNotNone(config)
        proxy = json.loads(config.group(1))
        self.assertEqual(proxy["type"], "Proxy")
        self.assertEqual(
            [route["url"] for route in proxy["config"]["routes"]],
            ["http://pkgly:8888/repositories/test-storage/maven-hosted"],
        )

        script = (root / "integration/test_maven.sh").read_text()
        self.assertNotIn("repo1.maven.org", script)
        self.assertNotIn("commons-lang3", script)
