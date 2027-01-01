#!/bin/bash
# ABOUTME: Exercises hosted and proxied Python packages through a virtual repository.
# ABOUTME: Verifies merged indexes, downloads, and publish forwarding with real clients.
# Python Virtual Repository integration tests
# Tests Python virtual repositories end-to-end (merge semantics, proxy compatibility, publish forwarding)

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
source "${SCRIPT_DIR}/common.sh"

# Python-specific configuration
PYTHON_HOSTED_REPO="${TEST_STORAGE}/python-hosted"
PYTHON_PROXY_REPO="${TEST_STORAGE}/python-proxy"
PYTHON_HOSTED_2_REPO="${TEST_STORAGE}/python-hosted-2"
PYTHON_VIRTUAL_REPO="${TEST_STORAGE}/python-virtual"
FIXTURE_DIR="/fixtures/python/test-pkg"

print_section "Python Virtual Repository Integration Tests"

WORKSPACE=$(create_workspace "python-virtual")
cd "$WORKSPACE"

RUN_ID="$(date +%s)"
PACKAGE_NAME="pkgly-virtual-test-pkg-${RUN_ID}"
VERSION_1="1.0.0.post${RUN_ID}"
VERSION_2="1.0.1.post${RUN_ID}"
VERSION_3="1.0.2.post${RUN_ID}"

report_virtual_http_failure() {
    local route_label="$1"
    local member_label="$2"
    local requested_url="$3"
    local status="$4"
    local headers_file="$5"
    local body_file="$6"
    local failure_reason="$7"
    local body_size
    local headers

    body_size=$(stat -c %s "$body_file" 2>/dev/null || printf '0')
    headers=$(cat "$headers_file" 2>/dev/null || printf '<headers unavailable>')
    record_output "$(printf 'route=%s member=%s failure=%s\nrequested_url=%s\nstatus=%s\nbody_size=%s\nheaders:\n%s\n' \
        "$route_label" "$member_label" "$failure_reason" "$requested_url" "$status" "$body_size" "$headers")"
    return 1
}

assert_artifact_2xx() {
    local route_label="$1"
    local member_label="$2"
    local artifact_url="$3"
    local artifact_id="$4"
    local artifact_dir="${WORKSPACE}/artifact-validation"
    local head_headers_file
    local get_headers_file
    local get_body_file
    local head_status
    local get_status
    local body_size

    mkdir -p "$artifact_dir"
    head_headers_file=$(mktemp "${artifact_dir}/${artifact_id}.head.XXXXXX")
    get_headers_file=$(mktemp "${artifact_dir}/${artifact_id}.get.XXXXXX")
    get_body_file=$(mktemp "${artifact_dir}/${artifact_id}.body.XXXXXX")

    if ! head_status=$(curl -sS -L -I -D "$head_headers_file" -o /dev/null -w '%{http_code}' "$artifact_url"); then
        report_virtual_http_failure "$route_label" "$member_label" "$artifact_url" "000" \
            "$head_headers_file" "$get_body_file" "artifact HEAD connectivity"
        return 1
    fi
    if [[ ! "$head_status" =~ ^2[0-9]{2}$ ]]; then
        report_virtual_http_failure "$route_label" "$member_label" "$artifact_url" "$head_status" \
            "$head_headers_file" "$get_body_file" "artifact HEAD status"
        return 1
    fi

    if ! get_status=$(curl -sS -L -D "$get_headers_file" -o "$get_body_file" -w '%{http_code}' "$artifact_url"); then
        report_virtual_http_failure "$route_label" "$member_label" "$artifact_url" "000" \
            "$get_headers_file" "$get_body_file" "artifact GET connectivity"
        return 1
    fi
    body_size=$(stat -c %s "$get_body_file" 2>/dev/null || printf '0')
    if [[ ! "$get_status" =~ ^2[0-9]{2}$ ]]; then
        report_virtual_http_failure "$route_label" "$member_label" "$artifact_url" "$get_status" \
            "$get_headers_file" "$get_body_file" "artifact GET status"
        return 1
    fi
    if [[ ! "$body_size" =~ ^[1-9][0-9]*$ ]]; then
        report_virtual_http_failure "$route_label" "$member_label" "$artifact_url" "$get_status" \
            "$get_headers_file" "$get_body_file" "artifact GET empty body"
        return 1
    fi
}

fetch_virtual_index() {
    local route_label="$1"
    local member_label="$2"
    local index_url="$3"
    local index_body="$4"
    local index_headers="$5"
    local status
    local body_size

    if ! status=$(curl -sS -L -D "$index_headers" -o "$index_body" -w '%{http_code}' "$index_url"); then
        status="000"
    fi
    body_size=$(stat -c %s "$index_body" 2>/dev/null || printf '0')
    if [[ ! "$status" =~ ^2[0-9]{2}$ ]]; then
        report_virtual_http_failure "$route_label" "$member_label" "$index_url" "$status" \
            "$index_headers" "$index_body" "virtual index status"
        return 1
    fi
    if [[ "$body_size" -le 0 ]]; then
        report_virtual_http_failure "$route_label" "$member_label" "$index_url" "$status" "$index_headers" "$index_body" "empty virtual index"
        return 1
    fi
}

assert_virtual_trailing_slash_redirect() {
    local route_label="$1"
    local route_prefix="$2"
    local package_name="$3"
    local redirect_id="$4"
    local requested_url="${PKGLY_URL}${route_prefix}/simple/${package_name}"
    local expected_location="/repositories/${PYTHON_VIRTUAL_REPO}/simple/${package_name}/"
    local headers_file="${WORKSPACE}/${redirect_id}.headers"
    local status
    local location

    print_test "Virtual: ${route_label} route redirects a package index without a trailing slash to the canonical URL"
    # Check the redirect response itself, so curl must not follow it with -L.
    if ! status=$(curl -sS -D "$headers_file" -o /dev/null -w '%{http_code}' "$requested_url"); then
        status="000"
    fi
    location=$(sed -n -E 's/^[Ll]ocation:[[:space:]]*([^\r]*)\r?$/\1/p' "$headers_file" | tail -n 1)

    if [[ "$status" == "301" && "$location" == "$expected_location" ]]; then
        clear_last_log
        pass
        return 0
    fi

    record_output "$(printf 'route=%s\nrequested_url=%s\nstatus=%s\nlocation=%s\nexpected_location=%s\n' \
        "$route_label" "$requested_url" "$status" "$location" "$expected_location")"
    fail "Virtual ${route_label} route did not return a 301 redirect to ${expected_location}"
}

extract_selected_wheel_href() {
    local route_label="$1"
    local member_label="$2"
    local index_body="$3"
    local canonical_prefix="${4:-/repositories/${PYTHON_VIRTUAL_REPO}/}"
    local href
    local wheel_hrefs=()

    mapfile -t wheel_hrefs < <(
        grep -Eo 'href="[^"]+\.whl[^"]*"' "$index_body" |
            sed -E 's/^href="([^"]+)".*$/\1/' |
            sort -u || true
    )
    if [ "${#wheel_hrefs[@]}" -eq 0 ]; then
        record_output "route=${route_label} member=${member_label}\nindex_body_size=$(stat -c %s "$index_body" 2>/dev/null || printf '0')\nNo wheel href found in ${index_body}"
        return 1
    fi

    for href in "${wheel_hrefs[@]}"; do
        if [[ "$href" != "$canonical_prefix"* ]]; then
            record_output "route=${route_label} member=${member_label}\nNon-canonical wheel href: ${href}\nRequired prefix: ${canonical_prefix}"
            return 1
        fi
    done
    SELECTED_WHEEL_HREF="${wheel_hrefs[0]}"
}

check_virtual_index_and_artifact() {
    local route_label="$1"
    local member_label="$2"
    local route_prefix="$3"
    local package_name="$4"
    local check_id="$5"
    local index_body="${WORKSPACE}/${check_id}.index.html"
    local index_headers="${WORKSPACE}/${check_id}.index.headers"
    local index_url="${PKGLY_URL}${route_prefix}/simple/${package_name}/"

    print_test "Virtual: ${member_label} member via ${route_label} route validates index and artifact"
    if fetch_virtual_index "$route_label" "$member_label" "$index_url" "$index_body" "$index_headers" &&
        extract_selected_wheel_href "$route_label" "$member_label" "$index_body" &&
        assert_artifact_2xx "$route_label" "$member_label" "${PKGLY_URL}${SELECTED_WHEEL_HREF}" "$check_id"; then
        clear_last_log
        pass
    else
        fail "Virtual ${member_label}/${route_label} index or artifact validation failed"
    fi
}

check_virtual_proxy_request_and_cached_index() {
    local request_label="$1"
    local request_path="$2"
    local package_name="$3"
    local first_body="${WORKSPACE}/${request_label}.first.html"
    local cached_body="${WORKSPACE}/${request_label}.cached.html"
    local phase
    local index_body

    # Fetch both indexes before checking links, so a broken first response cannot skip the cache check.
    print_test "Virtual: ${request_label} proxy index and subsequent canonical request succeed"
    if fetch_virtual_index "$request_label" "live-pypi" "${PKGLY_URL}${request_path}" \
        "$first_body" "${WORKSPACE}/${request_label}.first.headers" &&
        fetch_virtual_index "canonical-after-${request_label}" "live-pypi" \
            "${PKGLY_URL}/repositories/${PYTHON_VIRTUAL_REPO}/simple/${package_name}/" \
            "$cached_body" "${WORKSPACE}/${request_label}.cached.headers"; then
        clear_last_log
        pass
    else
        fail "Could not fetch both virtual indexes for ${request_label}"
        return
    fi

    for phase in first cached; do
        index_body="${WORKSPACE}/${request_label}.${phase}.html"
        print_test "Virtual: ${request_label}/${phase} has canonical links and downloadable artifacts"
        if extract_selected_wheel_href "$request_label/$phase" "live-pypi" "$index_body" &&
            assert_artifact_2xx "$request_label/$phase" "live-pypi" \
                "${PKGLY_URL}${SELECTED_WHEEL_HREF}" "${request_label}-${phase}"; then
            clear_last_log
            pass
        else
            fail "Invalid virtual artifact link for ${request_label}/${phase}"
        fi
    done
}

install_from_virtual_index() {
    local route_label="$1"
    local route_prefix="$2"
    local package_spec="$3"
    local expected_version="$4"
    local venv_name="$5"
    local venv_dir="${WORKSPACE}/${venv_name}"
    local index_url="${PKGLY_URL}${route_prefix}/simple"
    local installed_version

    print_test "Virtual: pip installs ${package_spec} through ${route_label} route"
    if ! python3 -m venv "$venv_dir"; then
        fail "Failed to create virtualenv ${venv_name}"
        return
    fi
    source "${venv_dir}/bin/activate"
    if run_cmd pip install --no-cache-dir --force-reinstall --index-url="$index_url" \
        --trusted-host=pkgly "$package_spec"; then
        if [ -n "$expected_version" ]; then
            cd "$WORKSPACE"
            if installed_version=$(python3 -c "import importlib.metadata as m; print(m.version('${PACKAGE_NAME}'))"); then
                record_output "$installed_version"
                if [ "$installed_version" = "$expected_version" ]; then
                    clear_last_log
                    pass
                else
                    fail "Wrong version installed through ${route_label}: ${installed_version}"
                fi
            else
                fail "Could not read installed version through ${route_label}"
            fi
        else
            pass
        fi
    else
        fail "Failed to install ${package_spec} through ${route_label}"
    fi
    deactivate
}

ensure_python_repo() {
    local repo_name="$1"
    local existing_id="$2"
    local storage_name="$3"

    if [ -n "$existing_id" ] && [ "$existing_id" != "null" ]; then
        echo "$existing_id"
        return 0
    fi

    local payload
    payload=$(cat <<JSON
{
  "name": "${repo_name}",
  "storage_name": "${storage_name}",
  "configs": {
    "python": { "type": "Hosted" },
    "auth": { "enabled": false }
  }
}
JSON
)
    local create_response
    create_response=$(api_post "/api/repository/new/python" -H "Content-Type: application/json" -d "$payload")
    echo "$create_response" | jq -r '.id'
}

ensure_python_virtual_repo() {
    local virtual_id="$1"
    local storage_name="$2"

    if [ -z "$virtual_id" ] || [ "$virtual_id" = "null" ]; then
        local payload
        payload=$(cat <<JSON
{
  "name": "python-virtual",
  "storage_name": "${storage_name}",
  "configs": {
    "python": {
      "type": "Virtual",
      "config": {
        "member_repositories": [
          {"repository_name": "python-hosted", "priority": 1, "enabled": true},
          {"repository_name": "python-hosted-2", "priority": 2, "enabled": true},
          {"repository_name": "python-proxy", "priority": 10, "enabled": true}
        ],
        "resolution_order": "Priority",
        "cache_ttl_seconds": 60,
        "publish_to": "python-hosted"
      }
    },
    "auth": { "enabled": false }
  }
}
JSON
)
        local create_response
        create_response=$(api_post "/api/repository/new/python" -H "Content-Type: application/json" -d "$payload")
        virtual_id=$(echo "$create_response" | jq -r '.id')
    fi

    if [ -z "$virtual_id" ] || [ "$virtual_id" = "null" ]; then
        fail "Failed to create or resolve python-virtual repository"
        cleanup_workspace "$WORKSPACE"
        exit 1
    fi

    local update_payload
    update_payload=$(cat <<JSON
{
  "members": [
    {"repository_name": "python-hosted", "priority": 1, "enabled": true},
    {"repository_name": "python-hosted-2", "priority": 2, "enabled": true},
    {"repository_name": "python-proxy", "priority": 10, "enabled": true}
  ],
  "resolution_order": "Priority",
  "cache_ttl_seconds": 60,
  "publish_to": "python-hosted"
}
JSON
)
    api_post "/api/repository/${virtual_id}/virtual/members" -H "Content-Type: application/json" -d "$update_payload" > /dev/null

    echo "$virtual_id"
}

print_test "Ensure python-hosted/python-proxy/python-hosted-2/python-virtual exist"
REPO_LIST=$(api_get "/api/repository/list" || echo "[]")
record_output "$REPO_LIST"

HOSTED_ID=$(echo "$REPO_LIST" | jq -r '.[] | select(.name=="python-hosted") | .id')
PROXY_ID=$(echo "$REPO_LIST" | jq -r '.[] | select(.name=="python-proxy") | .id')
HOSTED2_ID=$(echo "$REPO_LIST" | jq -r '.[] | select(.name=="python-hosted-2") | .id')
VIRTUAL_ID=$(echo "$REPO_LIST" | jq -r '.[] | select(.name=="python-virtual") | .id')
STORAGE_NAME=$(echo "$REPO_LIST" | jq -r '.[] | select(.name=="python-hosted") | .storage_name')

if [ -z "$HOSTED_ID" ] || [ "$HOSTED_ID" = "null" ] || [ -z "$PROXY_ID" ] || [ "$PROXY_ID" = "null" ]; then
    fail "Seeded python-hosted or python-proxy repository missing"
    cleanup_workspace "$WORKSPACE"
    exit 1
fi

HOSTED2_ID=$(ensure_python_repo "python-hosted-2" "$HOSTED2_ID" "$STORAGE_NAME")
VIRTUAL_ID=$(ensure_python_virtual_repo "$VIRTUAL_ID" "$STORAGE_NAME")

VIRTUAL_CFG=$(api_get "/api/repository/${VIRTUAL_ID}/virtual/members" || echo "{}")
record_output "$VIRTUAL_CFG"
MEMBER_COUNT=$(echo "$VIRTUAL_CFG" | jq '.members | length')
if [ "$MEMBER_COUNT" -ge 3 ]; then
    clear_last_log
    pass
else
    fail "Virtual members not configured"
fi

# Copy fixture
cp -r "$FIXTURE_DIR" "$WORKSPACE/test-pkg"
cd "$WORKSPACE/test-pkg"

# Make package name/version unique per run
sed -i "s/name='pkgly-test-pkg'/name='${PACKAGE_NAME}'/" setup.py
sed -i "s/version='1.0.0'/version='${VERSION_1}'/" setup.py
sed -i "s/__version__ = '1.0.0'/__version__ = '${VERSION_1}'/" pkgly_test_pkg/__init__.py

print_test "Build Python distribution package (${PACKAGE_NAME} ${VERSION_1})"
if run_cmd python3 setup.py sdist bdist_wheel; then
    pass
else
    fail "Failed to build package"
fi

print_test "Upload ${VERSION_1} to python-hosted (member 1)"
PYPIRC_FILE="$WORKSPACE/.pypirc"
cat > "$PYPIRC_FILE" <<EOF
[distutils]
index-servers =
    pkgly-hosted
    pkgly-hosted-2
    pkgly-virtual

[pkgly-hosted]
repository: ${PKGLY_URL}/repositories/${PYTHON_HOSTED_REPO}
username: ${TEST_USER}
password: ${TEST_PASSWORD}

[pkgly-hosted-2]
repository: ${PKGLY_URL}/repositories/${PYTHON_HOSTED_2_REPO}
username: ${TEST_USER}
password: ${TEST_PASSWORD}

[pkgly-virtual]
repository: ${PKGLY_URL}/repositories/${PYTHON_VIRTUAL_REPO}
username: ${TEST_USER}
password: ${TEST_PASSWORD}
EOF

if run_cmd twine upload --config-file "$PYPIRC_FILE" --repository pkgly-hosted dist/*; then
    pass
else
    fail "twine upload to python-hosted failed"
fi

print_test "Upload ${VERSION_2} to python-hosted-2 (member 2)"
sed -i "s/version='${VERSION_1}'/version='${VERSION_2}'/" setup.py
sed -i "s/__version__ = '${VERSION_1}'/__version__ = '${VERSION_2}'/" pkgly_test_pkg/__init__.py
rm -rf dist/ build/ *.egg-info

if ! run_cmd python3 setup.py sdist bdist_wheel; then
    fail "Failed to rebuild package artifacts"
else
    if run_cmd twine upload --config-file "$PYPIRC_FILE" --repository pkgly-hosted-2 dist/*; then
        pass
    else
        fail "twine upload to python-hosted-2 failed"
    fi
fi

# Verify that the virtual package index contains versions from both hosted members.
print_test "Virtual: merged /simple/<pkg>/ includes ${VERSION_1} and ${VERSION_2}"
SIMPLE_VIRTUAL_PATH="/repositories/${PYTHON_VIRTUAL_REPO}/simple/${PACKAGE_NAME}/"
MERGED_INDEX_BODY="${WORKSPACE}/merged.index.html"
MERGED_INDEX_HEADERS="${WORKSPACE}/merged.index.headers"
if fetch_virtual_index "canonical" "hosted" "${PKGLY_URL}${SIMPLE_VIRTUAL_PATH}" \
    "$MERGED_INDEX_BODY" "$MERGED_INDEX_HEADERS"; then
    VIRTUAL_INDEX=$(cat "$MERGED_INDEX_BODY")
    record_output "$VIRTUAL_INDEX"
fi

if [ -s "$MERGED_INDEX_BODY" ] &&
    grep -q "${VERSION_1}" "$MERGED_INDEX_BODY" &&
    grep -q "${VERSION_2}" "$MERGED_INDEX_BODY"; then
    clear_last_log
    pass
else
    fail "Virtual index did not contain both member versions"
fi

# Verify the canonical route redirects a package index without a trailing slash.
assert_virtual_trailing_slash_redirect "canonical" \
    "/repositories/${PYTHON_VIRTUAL_REPO}" "$PACKAGE_NAME" "redirect-canonical"
# Verify the storages alias redirects to the canonical package index URL.
assert_virtual_trailing_slash_redirect "storages" \
    "/storages/${PYTHON_VIRTUAL_REPO}" "$PACKAGE_NAME" "redirect-storages"
# Verify the direct route redirects to the canonical package index URL.
assert_virtual_trailing_slash_redirect "direct" \
    "/${PYTHON_VIRTUAL_REPO}" "$PACKAGE_NAME" "redirect-direct"

# Verify hosted member links and artifact GET/HEAD through the canonical route.
check_virtual_index_and_artifact "canonical" "hosted" \
    "/repositories/${PYTHON_VIRTUAL_REPO}" "$PACKAGE_NAME" "hosted-canonical"
# Verify hosted member links and artifact GET/HEAD through the storages alias.
check_virtual_index_and_artifact "storages" "hosted" \
    "/storages/${PYTHON_VIRTUAL_REPO}" "$PACKAGE_NAME" "hosted-storages"
# Verify hosted member links and artifact GET/HEAD through the direct route.
check_virtual_index_and_artifact "direct" "hosted" \
    "/${PYTHON_VIRTUAL_REPO}" "$PACKAGE_NAME" "hosted-direct"

# Verify a direct proxy request with an encoded path uses the proxy's own artifact URLs.
print_test "Proxy: encoded package path keeps artifact links under the proxy repository"
PROXY_INDEX_BODY="${WORKSPACE}/proxy-encoded.html"
if fetch_virtual_index "direct-proxy" "live-pypi" \
    "${PKGLY_URL}/repositories/${PYTHON_PROXY_REPO}/simple/i%64na/" \
    "$PROXY_INDEX_BODY" "${WORKSPACE}/proxy-encoded.headers" &&
    extract_selected_wheel_href "direct-proxy" "live-pypi" "$PROXY_INDEX_BODY" \
        "/repositories/${PYTHON_PROXY_REPO}/" &&
    assert_artifact_2xx "direct-proxy" "live-pypi" \
        "${PKGLY_URL}${SELECTED_WHEEL_HREF}" "proxy-encoded"; then
    clear_last_log
    pass
else
    fail "Direct proxy request did not produce a valid proxy artifact link"
fi

# Each variant must be the first virtual request for its package, before the cache hides URL rewriting.
# Case sensitivity: send an uppercase storage name and a mixed-case repository name.
# The helper then requests the lowercase canonical URL to check the cached links too.
check_virtual_proxy_request_and_cached_index "case-insensitive-repository-names" \
    "/repositories/${TEST_STORAGE^^}/Python-Virtual/simple/requests/" "requests"
# Verify an encoded package path produces valid virtual links before and after caching.
check_virtual_proxy_request_and_cached_index "percent-encoded" \
    "/repositories/${PYTHON_VIRTUAL_REPO}/simple/i%64na/" "idna"
# Combine casing, encoding, and a missing trailing slash before this package enters the cache.
check_virtual_proxy_request_and_cached_index "canonical-case-and-percent-encoded" \
    "/repositories/${TEST_STORAGE^^}/Python-Virtual/simple/charset%2Dnormalizer" "charset-normalizer"
# Check encoding and a missing trailing slash through the lowercase storages alias.
check_virtual_proxy_request_and_cached_index "storages-percent-encoded" \
    "/storages/${PYTHON_VIRTUAL_REPO}/simple/u%72llib3" "urllib3"
# Check encoding and a missing trailing slash through the lowercase direct alias.
check_virtual_proxy_request_and_cached_index "direct-percent-encoded" \
    "/${PYTHON_VIRTUAL_REPO}/simple/s%69x" "six"

# Combine mixed-case repository lookup and encoded package paths through the storages alias.
# Use a new package so this request builds the index before its canonical cache check.
check_virtual_proxy_request_and_cached_index "storages-case-and-percent-encoded" \
    "/storages/${TEST_STORAGE^^}/Python-Virtual/simple/c%65rtifi/" "certifi"
# Check the same combination through the direct alias with another uncached package.
check_virtual_proxy_request_and_cached_index "direct-case-and-percent-encoded" \
    "/${TEST_STORAGE^^}/Python-Virtual/simple/p%61ckaging/" "packaging"

# Verify the URL fix does not accept paths that the repository path validator rejects.
print_test "Virtual: repeated slashes remain invalid repository paths"
STATUS=$(get_http_status "${PKGLY_URL}/repositories/${PYTHON_VIRTUAL_REPO}/simple//certifi/")
if assert_http_status "400" "$STATUS"; then
    pass
else
    fail "Expected 400 for repeated slashes, got ${STATUS}"
fi

# Verify proxy member links and artifact GET/HEAD through the canonical route.
check_virtual_index_and_artifact "canonical" "live-pypi" \
    "/repositories/${PYTHON_VIRTUAL_REPO}" "requests" "proxy-canonical"
# Verify proxy member links and artifact GET/HEAD through the storages alias.
check_virtual_index_and_artifact "storages" "live-pypi" \
    "/storages/${PYTHON_VIRTUAL_REPO}" "requests" "proxy-storages"
# Verify proxy member links and artifact GET/HEAD through the direct route.
check_virtual_index_and_artifact "direct" "live-pypi" \
    "/${PYTHON_VIRTUAL_REPO}" "requests" "proxy-direct"

# Verify pip installs the first hosted version through the canonical virtual URL.
install_from_virtual_index "canonical" \
    "/repositories/${PYTHON_VIRTUAL_REPO}" "${PACKAGE_NAME}==${VERSION_1}" \
    "$VERSION_1" "venv-v1"
# Verify pip installs the second hosted version through the direct virtual URL.
install_from_virtual_index "direct" \
    "/${PYTHON_VIRTUAL_REPO}" "${PACKAGE_NAME}==${VERSION_2}" \
    "$VERSION_2" "venv-v2"
# Verify pip installs a proxied package through the canonical virtual URL.
install_from_virtual_index "canonical" \
    "/repositories/${PYTHON_VIRTUAL_REPO}" "requests==2.31.0" "" "venv-proxy"
# Verify pip installs a proxied package through the direct virtual URL.
install_from_virtual_index "direct" \
    "/${PYTHON_VIRTUAL_REPO}" "requests==2.31.0" "" "venv-proxy-direct"

print_test "Virtual: GET and HEAD return 404 for an absent project"
ABSENT_URL="${PKGLY_URL}/repositories/${PYTHON_VIRTUAL_REPO}/simple/${PACKAGE_NAME}-absent/"
GET_STATUS=$(get_http_status "$ABSENT_URL")
HEAD_STATUS=$(get_http_status "$ABSENT_URL" -I)
if [[ "$GET_STATUS" == 404 && "$HEAD_STATUS" == 404 ]]; then
    pass
else
    fail "Expected GET and HEAD 404, got GET ${GET_STATUS} and HEAD ${HEAD_STATUS}"
fi

print_test "Virtual: the large NumPy index survives a cold read and the cache"
NUMPY_INDEX_URL="${PKGLY_URL}/repositories/${PYTHON_VIRTUAL_REPO}/simple/numpy/"
if run_cmd curl -fsS "$NUMPY_INDEX_URL" -o "${WORKSPACE}/numpy-cold.html" &&
    run_cmd curl -fsS "$NUMPY_INDEX_URL" -o "${WORKSPACE}/numpy-warm.html" &&
    run_cmd cmp "${WORKSPACE}/numpy-cold.html" "${WORKSPACE}/numpy-warm.html" &&
    run_cmd curl -fsS "${PKGLY_URL}/repositories/${PYTHON_PROXY_REPO}/simple/numpy/" \
        -o "${WORKSPACE}/numpy-proxy.html" &&
    python3 - "${WORKSPACE}/numpy-proxy.html" "${WORKSPACE}/numpy-cold.html" <<'PY'
from html.parser import HTMLParser
from pathlib import Path
import sys

class Index(HTMLParser):
    def __init__(self, path):
        super().__init__()
        self.files = {}
        self.feed(Path(path).read_text())

    def handle_starttag(self, tag, attrs):
        if tag == "a":
            attrs = dict(attrs)
            filename = attrs["href"].rsplit("/", 1)[-1].split("#", 1)[0]
            self.files[filename] = attrs.get("data-yanked")

proxy, virtual = (Index(path) for path in sys.argv[1:])
assert proxy.files, "Expected files in the upstream PyPI index"
assert proxy.files == virtual.files, "The virtual index lost files or withdrawal metadata"
PY
then
    pass
else
    fail "Failed to fetch identical cold and warm NumPy indexes"
fi

print_test "Virtual: pip installs a hosted wheel and a NumPy wheel from one index"
MIXED_VENV="${WORKSPACE}/mixed-venv"
NUMPY_VERSION="2.2.6"
MIXED_INDEX="${PKGLY_URL}/repositories/${PYTHON_VIRTUAL_REPO}/simple"
if run_cmd python3 -m venv "$MIXED_VENV" &&
    run_cmd env PIP_CONFIG_FILE=/dev/null PIP_EXTRA_INDEX_URL= PIP_FIND_LINKS= PIP_NO_INDEX= \
        "${MIXED_VENV}/bin/python" -m pip install --no-cache-dir --disable-pip-version-check \
        --no-deps --only-binary=:all: --trusted-host=pkgly --index-url="$MIXED_INDEX" \
        --report "${WORKSPACE}/mixed-report.json" "${PACKAGE_NAME}==${VERSION_1}" "numpy==${NUMPY_VERSION}" &&
    run_cmd jq -e --arg hosted "$PACKAGE_NAME" --arg hosted_version "$VERSION_1" \
        --arg numpy_version "$NUMPY_VERSION" --arg prefix "${MIXED_INDEX%/simple}/" '
        .install | length == 2 and
        any(.[]; .metadata.name == $hosted and .metadata.version == $hosted_version) and
        any(.[]; .metadata.name == "numpy" and .metadata.version == $numpy_version) and
        all(.[]; .download_info.url | startswith($prefix))
        ' "${WORKSPACE}/mixed-report.json"; then
    pass
else
    fail "pip did not install both expected wheels through the virtual repository"
fi

print_test "Virtual: an unavailable proxy yields 502 for a miss and still serves hosted files"
OUTAGE_PROXY="python-outage-proxy-${RUN_ID}"
OUTAGE_VIRTUAL="python-outage-virtual-${RUN_ID}"
OUTAGE_URL="${PKGLY_URL}/repositories/${TEST_STORAGE}/${OUTAGE_VIRTUAL}/simple"
if api_post "/api/repository/new/python" -H "Content-Type: application/json" -d "{
    \"name\": \"${OUTAGE_PROXY}\",
    \"storage_name\": \"${STORAGE_NAME}\",
    \"configs\": {
        \"python\": {\"type\": \"Proxy\", \"config\": {\"routes\": [{\"url\": \"https://pkgly-unavailable.invalid/simple\"}]}},
        \"auth\": {\"enabled\": false}
    }
}" >/dev/null &&
    api_post "/api/repository/new/python" -H "Content-Type: application/json" -d "{
    \"name\": \"${OUTAGE_VIRTUAL}\",
    \"storage_name\": \"${STORAGE_NAME}\",
    \"configs\": {
        \"python\": {\"type\": \"Virtual\", \"config\": {\"cache_ttl_seconds\": 3600, \"member_repositories\": [
            {\"repository_name\": \"python-hosted\", \"priority\": 1, \"enabled\": true},
            {\"repository_name\": \"${OUTAGE_PROXY}\", \"priority\": 2, \"enabled\": true}
        ]}},
        \"auth\": {\"enabled\": false}
    }
}" >/dev/null &&
    api_get "/repositories/${TEST_STORAGE}/${OUTAGE_VIRTUAL}/simple/${PACKAGE_NAME}/" > "${WORKSPACE}/partial.html" &&
    run_cmd grep -Fq "$VERSION_1" "${WORKSPACE}/partial.html"; then
    OUTAGE_STATUS=$(get_http_status "${OUTAGE_URL}/${PACKAGE_NAME}-absent/" -H "$(get_auth_header)")
    if [[ "$OUTAGE_STATUS" == 502 ]]; then
        pass
    else
        fail "Expected 502 for an unresolved project during the outage, got ${OUTAGE_STATUS}"
    fi
else
    fail "Could not serve a hosted index while its sibling proxy was unavailable"
fi

print_test "Virtual: publish forwards to hosted publish target"
cd "$WORKSPACE/test-pkg"
sed -i "s/version='${VERSION_2}'/version='${VERSION_3}'/" setup.py
sed -i "s/__version__ = '${VERSION_2}'/__version__ = '${VERSION_3}'/" pkgly_test_pkg/__init__.py
rm -rf dist/ build/ *.egg-info

if ! run_cmd python3 setup.py sdist bdist_wheel; then
    fail "Failed to rebuild publish-forwarding artifacts"
else
    if run_cmd twine upload --config-file "$PYPIRC_FILE" --repository pkgly-virtual dist/*; then
        pass
    else
        fail "twine upload to python-virtual failed"
    fi
fi

# Verify the hosted target's package index contains the version published through virtual.
print_test "Hosted: /simple/<pkg>/ contains forwarded ${VERSION_3}"
SIMPLE_HOSTED_PATH="/repositories/${PYTHON_HOSTED_REPO}/simple/${PACKAGE_NAME}/"
FORWARDED_INDEX_BODY="${WORKSPACE}/forwarded.index.html"
FORWARDED_INDEX_HEADERS="${WORKSPACE}/forwarded.index.headers"
if fetch_virtual_index "canonical" "hosted" "${PKGLY_URL}${SIMPLE_HOSTED_PATH}" \
    "$FORWARDED_INDEX_BODY" "$FORWARDED_INDEX_HEADERS"; then
    HOSTED_INDEX=$(cat "$FORWARDED_INDEX_BODY")
    record_output "$HOSTED_INDEX"
fi

if [ -s "$FORWARDED_INDEX_BODY" ] && grep -q "${VERSION_3}" "$FORWARDED_INDEX_BODY"; then
    clear_last_log
    pass
else
    fail "Hosted publish target did not contain forwarded version"
fi

print_test "Virtual: an index served during an upstream outage is not cached"
if api_get "/repositories/${TEST_STORAGE}/${OUTAGE_VIRTUAL}/simple/${PACKAGE_NAME}/" > "${WORKSPACE}/partial-after-publish.html" &&
    run_cmd grep -Fq "$VERSION_3" "${WORKSPACE}/partial-after-publish.html"; then
    pass
else
    fail "The next virtual response did not include the hosted release published during the outage"
fi

# Cleanup
cleanup_workspace "$WORKSPACE"

print_summary
