#!/bin/bash
# ABOUTME: Verifies the integration image runs its package tools on Debian Trixie.
# ABOUTME: Checks APT sources, Java discovery, offline Maven builds, and Python packaging.
set -euo pipefail

source /etc/os-release
if [ "$ID" != debian ] || [ "$VERSION_CODENAME" != trixie ]; then
    echo "Expected Debian Trixie, got $PRETTY_NAME" >&2
    exit 1
fi

apt_sites=$(apt-get indextargets --no-release-info --format '$(SITE)')
if [[ -z "$apt_sites" || "$apt_sites" == *http://* ]]; then
    echo "Expected HTTPS APT sources, got: $apt_sites" >&2
    exit 1
fi

test -x "${JAVA_HOME}/bin/javac"
test "$(readlink -f "${JAVA_HOME}/bin/java")" = "$(readlink -f "$(command -v java)")"

workspace=$(mktemp -d)
trap 'rm -rf "$workspace"' EXIT
commands=(
    'mvn --version' 'node --version' 'npm --version' 'yarn --version'
    'docker --version' 'python3 -m pip --version' 'twine --version'
    'ruby --version' 'bundle --version' 'php --version' 'composer --version'
    'go version' 'helm version --short' 'dotnet --version' 'cargo --version'
    'rustfmt --version' 'dpkg-deb --version' \
    '/opt/ansible-2.18/bin/ansible-galaxy --version' '/opt/ansible-2.22/bin/ansible-galaxy --version'
)
for command in "${commands[@]}"; do
    if ! bash -c "$command" >"$workspace/tool.log" 2>&1; then
        cat "$workspace/tool.log" >&2
        echo "Failed: $command" >&2
        exit 1
    fi
done

test "$(go env GOHOSTARCH)" = "$(dpkg --print-architecture)"
dotnet --list-sdks >"$workspace/dotnet-sdks"
grep -q '^8\.' "$workspace/dotnet-sdks"

cp -r /fixtures/maven/simple-lib "$workspace/simple-lib"
mvn -B -ntp -o -q -f "$workspace/simple-lib/pom.xml" clean deploy \
    -Dmaven.install.skip=true -Dmaven.deploy.skip=true \
    org.apache.maven.plugins:maven-dependency-plugin:3.6.1:resolve

cp -r /fixtures/python/test-pkg "$workspace/python-package"
cd "$workspace/python-package"
if ! python3 setup.py sdist bdist_wheel >"$workspace/build.log" 2>&1; then
    cat "$workspace/build.log" >&2
    exit 1
fi
python3 -m venv "$workspace/venv"
if ! "$workspace/venv/bin/pip" install --no-index dist/*.whl >"$workspace/install.log" 2>&1; then
    cat "$workspace/install.log" >&2
    exit 1
fi
"$workspace/venv/bin/python" -c 'from pkgly_test_pkg import greet; assert greet("Pkgly") == "Hello, Pkgly!"'
echo "Test-runner image checks passed"
