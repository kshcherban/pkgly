#!/usr/bin/env bash
# ABOUTME: Identifies the integration runner by its Docker context and Maven fixture POM.
# ABOUTME: Keeps PR image selection and main image publication on the same tag.
set -euo pipefail

digest=$(git rev-parse HEAD:tests/docker HEAD:tests/fixtures/maven/simple-lib/pom.xml | git hash-object --stdin)
printf 'test-runner-%s\n' "$digest"
