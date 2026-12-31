#!/bin/bash
# ABOUTME: End-to-end tests for Ansible Galaxy hosted and proxy repositories.
# ABOUTME: Uses real ansible-galaxy clients to publish and install collections and roles.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
source "${SCRIPT_DIR}/common.sh"

print_section "Ansible Galaxy Integration Tests"

ANSIBLE_218="${ANSIBLE_GALAXY_218:-/opt/ansible-2.18/bin/ansible-galaxy}"
ANSIBLE_222="${ANSIBLE_GALAXY_222:-/opt/ansible-2.22/bin/ansible-galaxy}"
if [ ! -x "$ANSIBLE_218" ]; then
    ANSIBLE_218="$(command -v ansible-galaxy || true)"
fi
if [ ! -x "$ANSIBLE_222" ]; then
    ANSIBLE_222="$ANSIBLE_218"
fi
for tool in "${ANSIBLE_218}" "${ANSIBLE_222}" curl jq python3 tar sha256sum; do
    if [ -z "$tool" ] || ! command -v "$tool" >/dev/null 2>&1; then
        echo "Missing required tool: $tool" >&2
        exit 1
    fi
done

WORKSPACE=$(create_workspace "ansible")
cd "$WORKSPACE"
trap 'cd / && rm -rf "$WORKSPACE"' EXIT

RUN_ID="$(date +%s)"
NS="pkglytest"
DEP="dep${RUN_ID}"
TOP="top${RUN_ID}"
ROLE_NAME="dep${RUN_ID}"
HOSTED="ansible-h-${RUN_ID}"
EMPTY="ansible-empty-${RUN_ID}"
PROXY="ansible-p-${RUN_ID}"
PAGES_PROXY="ansible-pages-${RUN_ID}"
REAL_PROXY="ansible-r-${RUN_ID}"
STORAGE="${TEST_STORAGE}"

create_repo() {
    local type="$1" name="$2" config="$3" storage="${4:-$STORAGE}"
    local payload
    payload=$(jq -cn --arg name "$name" --arg storage "$storage" --argjson cfg "$config" \
        '{name:$name, storage_name:$storage, configs:{ansible:$cfg, auth:{enabled:false}}}')
    api_post "/api/repository/new/${type}" -H "Content-Type: application/json" -d "$payload" | jq -er '.id'
}

print_test "Create hosted, proxy, and real-upstream Ansible repositories"
HOSTED_ID=$(create_repo ansible "$HOSTED" '{"type":"Hosted","config":{}}')
EMPTY_ID=$(create_repo ansible "$EMPTY" '{"type":"Hosted","config":{}}')
HOSTED_PROXY_CONFIG=$(jq -cn --arg empty "${PKGLY_URL}/repositories/${STORAGE}/${EMPTY}" \
    --arg url "${PKGLY_URL}/repositories/${STORAGE}/${HOSTED}" \
    '{type:"Proxy",config:{routes:[{url:$empty,name:"empty"},{url:$url,name:"hosted"}],metadata_cache_ttl:3600}}')
PROXY_ID=$(create_repo ansible "$PROXY" "$HOSTED_PROXY_CONFIG")
REAL_PROXY_ID=$(create_repo ansible "$REAL_PROXY" '{"type":"Proxy","config":{}}')
if [ -n "$HOSTED_ID" ] && [ -n "$EMPTY_ID" ] && [ -n "$PROXY_ID" ] && [ -n "$REAL_PROXY_ID" ]; then
    pass
else
    fail "Repository creation failed"
    exit 1
fi

write_ansible_cfg() {
    local path="$1" repo="$2"
    cat > "$path" <<EOF
[galaxy]
server_list = pkgly

[galaxy_server.pkgly]
url = ${PKGLY_URL}/repositories/${STORAGE}/${repo}
username = ${TEST_USER}
password = ${TEST_PASSWORD}
EOF
}

build_collection() {
    local galaxy_bin="$1" name="$2" version="$3" deps_json="$4" out="$5"
    local dir="$WORKSPACE/${name}-${version}"
    mkdir -p "$dir/plugins/modules" "$dir/meta"
    cat > "$dir/galaxy.yml" <<EOF
namespace: ${NS}
name: ${name}
version: ${version}
readme: README.md
authors:
  - Pkgly Test
description: Pkgly Ansible integration fixture
license:
  - MIT
tags:
  - pkgly
  - test
dependencies: ${deps_json}
repository: https://example.invalid/${name}
EOF
    printf '# %s\n' "$name" > "$dir/README.md"
    cat > "$dir/plugins/modules/demo.py" <<'PY'
#!/usr/bin/python
DOCUMENTATION = r'''
module: demo
'''
PY
    (cd "$dir" && "$galaxy_bin" collection build --force --output-path "$out") >/dev/null
}

print_test "Build and publish collections with ansible-core 2.18 and 2.22"
write_ansible_cfg "$WORKSPACE/ansible.cfg" "$HOSTED"
export ANSIBLE_CONFIG="$WORKSPACE/ansible.cfg"
export ANSIBLE_GALAXY_CACHE_DIR="$WORKSPACE/galaxy-cache"
mkdir -p "$WORKSPACE/build218" "$WORKSPACE/build222" "$WORKSPACE/galaxy-cache" "$WORKSPACE/collections"
build_collection "$ANSIBLE_218" "$DEP" "1.0.0" "{}" "$WORKSPACE/build218"
build_collection "$ANSIBLE_222" "$TOP" "1.0.0" "{\"${NS}.${DEP}\":\">=1.0.0\"}" "$WORKSPACE/build222"
if run_cmd timeout 120 "$ANSIBLE_218" collection publish "$WORKSPACE/build218/${NS}-${DEP}-1.0.0.tar.gz" --server pkgly --import-timeout 30 && \
   run_cmd timeout 120 "$ANSIBLE_222" collection publish "$WORKSPACE/build222/${NS}-${TOP}-1.0.0.tar.gz" --server pkgly --import-timeout 30; then
    pass
else
    fail "Collection publish failed"
fi

print_test "Install hosted collection with dependency resolution"
if run_cmd "$ANSIBLE_222" collection install "${NS}.${TOP}:1.0.0" --server pkgly -p "$WORKSPACE/collections" --force; then
    if [ -f "$WORKSPACE/collections/ansible_collections/${NS}/${TOP}/MANIFEST.json" ] && \
       [ -f "$WORKSPACE/collections/ansible_collections/${NS}/${DEP}/MANIFEST.json" ]; then
        pass
    else
        fail "Collection or dependency missing after install"
    fi
else
    fail "Hosted collection install failed"
fi

print_test "Upload hosted role with real layout and install it"
role_root="$WORKSPACE/role-src/${NS}.${ROLE_NAME}"
mkdir -p "$role_root/meta" "$role_root/tasks"
cat > "$role_root/meta/main.yml" <<EOF
galaxy_info:
  author: Pkgly Test
  description: Pkgly Ansible role fixture
  license: MIT
dependencies: []
EOF
cat > "$role_root/tasks/main.yml" <<EOF
- name: Pkgly test task
  ansible.builtin.debug:
    msg: pkgly-role-${RUN_ID}
EOF
tar -C "$WORKSPACE/role-src" -czf "$WORKSPACE/role.tar.gz" "${NS}.${ROLE_NAME}"
role_status=$(curl -sS -o "$WORKSPACE/role-response" -w '%{http_code}' \
    -X PUT -H "$(get_auth_header)" \
    --data-binary "@$WORKSPACE/role.tar.gz" \
    "${PKGLY_URL}/repositories/${STORAGE}/${HOSTED}/roles/${NS}/${ROLE_NAME}/1.0.0.tar.gz")
if assert_http_status "201" "$role_status"; then
    duplicate_status=$(curl -sS -o /dev/null -w '%{http_code}' \
        -X PUT -H "$(get_auth_header)" \
        --data-binary "@$WORKSPACE/role.tar.gz" \
        "${PKGLY_URL}/repositories/${STORAGE}/${HOSTED}/roles/${NS}/${ROLE_NAME}/1.0.0.tar.gz")
    if [ "$duplicate_status" = "409" ] && \
       run_cmd "$ANSIBLE_222" role install "${NS}.${ROLE_NAME},1.0.0" --server pkgly -p "$WORKSPACE/roles" --force; then
        if [ -f "$WORKSPACE/roles/${NS}.${ROLE_NAME}/tasks/main.yml" ]; then
            pass
        else
            fail "Role files missing after install"
        fi
    else
        fail "Duplicate role check or role install failed (status $duplicate_status)"
    fi
else
    fail "Role upload failed with status $role_status"
fi

print_test "Hosted role metadata omits GitHub fallback coordinates"
if curl -fsS "${PKGLY_URL}/repositories/${STORAGE}/${HOSTED}/api/v1/roles/?owner__username=${NS}&name=${ROLE_NAME}" \
    | jq -e '.results | length == 1 and (.[0] | (has("github_user") or has("github_repo") or has("github_branch")) | not)' >/dev/null; then
    pass
else
    fail "Hosted role metadata still permits a GitHub fallback"
fi

verify_chunked_role_upload_limit() {
    local status
    status=$(head -c "$((100 * 1024 * 1024 + 1))" /dev/zero \
        | curl -sS --max-time 45 -o /dev/null -w '%{http_code}' \
            -H "$(get_auth_header)" -H 'Transfer-Encoding: chunked' --upload-file - \
            "${PKGLY_URL}/repositories/${STORAGE}/${HOSTED}/roles/${NS}/limit-check/1.0.0.tar.gz") || return 1
    assert_http_status 413 "$status"
}

print_test "Streamed role uploads honor the 100 MiB instance limit"
if run_cmd verify_chunked_role_upload_limit; then
    pass
else
    fail "Chunked role upload did not return HTTP 413"
fi

print_test "Proxy read-only enforcement"
proxy_write_status=$(get_http_status \
    "${PKGLY_URL}/repositories/${STORAGE}/${PROXY}/v3/artifacts/collections/" \
    -X POST -H "$(get_auth_header)" --data-binary '{}')
if assert_http_status "405" "$proxy_write_status"; then
    pass
else
    fail "Proxy write returned $proxy_write_status"
fi

write_ansible_cfg "$WORKSPACE/proxy.cfg" "$PROXY"
print_test "Install collections and role through proxy repository and verify cache"
mkdir -p "$WORKSPACE/proxy-collections" "$WORKSPACE/proxy-roles"
export ANSIBLE_CONFIG="$WORKSPACE/proxy.cfg"
export ANSIBLE_GALAXY_CACHE_DIR="$WORKSPACE/galaxy-cache-proxy"
mkdir -p "$ANSIBLE_GALAXY_CACHE_DIR"
if run_cmd "$ANSIBLE_222" collection install "${NS}.${TOP}:1.0.0" --server pkgly -p "$WORKSPACE/proxy-collections" --force && \
   run_cmd "$ANSIBLE_222" role install "${NS}.${ROLE_NAME},1.0.0" --server pkgly -p "$WORKSPACE/proxy-roles" --force; then
    proxy_root="/pkgly-storage/${STORAGE}/${PROXY_ID}"
    collection_cache="${proxy_root}/ansible-proxy-cache/collections/${NS}/${TOP}/${NS}-${TOP}-1.0.0.tar.gz"
    dependency_cache="${proxy_root}/ansible-proxy-cache/collections/${NS}/${DEP}/${NS}-${DEP}-1.0.0.tar.gz"
    role_cache="${proxy_root}/ansible-proxy-cache/roles/${NS}/${ROLE_NAME}/1.0.0.tar.gz"
    metadata_count=$(find "${proxy_root}/ansible-proxy-cache/metadata" -type f 2>/dev/null | wc -l)
    if [ -f "$collection_cache" ] && [ -f "$dependency_cache" ] && [ -f "$role_cache" ] && [ "$metadata_count" -gt 0 ] && \
       cmp -s "$collection_cache" "$WORKSPACE/build222/${NS}-${TOP}-1.0.0.tar.gz" && \
       cmp -s "$dependency_cache" "$WORKSPACE/build218/${NS}-${DEP}-1.0.0.tar.gz" && \
       cmp -s "$role_cache" "$WORKSPACE/role.tar.gz"; then
        cache_hash=$(sha256sum "$collection_cache" | awk '{print $1}')
        role_hash=$(sha256sum "$role_cache" | awk '{print $1}')
        mkdir -p "$WORKSPACE/proxy-collections-2" "$WORKSPACE/proxy-roles-2"
        if run_cmd "$ANSIBLE_222" collection install "${NS}.${TOP}:1.0.0" --server pkgly -p "$WORKSPACE/proxy-collections-2" --force-with-deps && \
           run_cmd "$ANSIBLE_222" role install "${NS}.${ROLE_NAME},1.0.0" --server pkgly -p "$WORKSPACE/proxy-roles-2" --force && \
           [ "$(sha256sum "$collection_cache" | awk '{print $1}')" = "$cache_hash" ] && \
           [ "$(sha256sum "$role_cache" | awk '{print $1}')" = "$role_hash" ]; then
            pass
        else
            fail "Repeated proxy install failed or changed cache bytes"
        fi
    else
        fail "Proxy cache files missing, invalid, or differ from originals (metadata=$metadata_count)"
    fi
else
    fail "Proxy collection or role install failed"
fi

verify_role_search_pages() {
    local proxy_path="/repositories/${STORAGE}/${PROXY}/api/v1/roles/"
    local owner_query="owner__username=${NS}"
    local first_page second_page next_link previous_link
    curl -fsS -o /dev/null -X PUT -H "$(get_auth_header)" --data-binary "@$WORKSPACE/role.tar.gz" \
        "${PKGLY_URL}/repositories/${STORAGE}/${HOSTED}/roles/${NS}/second${RUN_ID}/1.0.0.tar.gz" || return 1
    first_page=$(curl -fsS "${PKGLY_URL}${proxy_path}?${owner_query}&page_size=1") || return 1
    next_link=$(jq -er --arg role "$ROLE_NAME" '.results[0].name as $name | select($name == $role) | .next_link' \
        <<< "$first_page") || return 1
    [ "$next_link" = "${proxy_path}?${owner_query}&page=2&page_size=1" ] || return 1
    second_page=$(curl -fsS "${PKGLY_URL}${next_link}") || return 1
    previous_link=$(jq -er --arg role "second${RUN_ID}" '.results[0].name as $name | select($name == $role) | .previous_link' \
        <<< "$second_page") || return 1
    [ "$previous_link" = "${proxy_path}?${owner_query}&page=1&page_size=1" ]
}

print_test "Proxy role search rewrites next and previous links across route fallback"
if run_cmd verify_role_search_pages; then
    pass
else
    fail "Proxy role search did not preserve the local path or pagination query"
fi

delete_repo() {
    local id="$1" status
    status=$(curl -sS -o /dev/null -w "%{http_code}" -X DELETE \
        -H "$(get_auth_header)" "${PKGLY_URL}/api/repository/${id}") || return 1
    [ "$status" = "204" ]
}

verify_s3_replacement_and_cache() {
    local hosted="ansible-s3-h-${RUN_ID}" proxy="ansible-s3-p-${RUN_ID}"
    local s3_url="${PKGLY_URL}/repositories/test-s3-storage"
    local hosted_url="${s3_url}/${hosted}" proxy_url="${s3_url}/${proxy}"
    local upload_path="roles/${NS}/${ROLE_NAME}/1.0.0.tar.gz"
    local download_path="api/v1/roles/artifacts/${NS}/${ROLE_NAME}/1.0.0.tar.gz"
    local proxy_config hosted_id="" proxy_id="" rc=0
    proxy_config=$(jq -cn --arg url "$hosted_url" \
        '{type:"Proxy",config:{routes:[{url:$url,name:"hosted"}]}}') || return 1
    hosted_id=$(create_repo ansible "$hosted" '{"type":"Hosted","config":{"overwrite":true}}' test-s3-storage) || return 1
    proxy_id=$(create_repo ansible "$proxy" "$proxy_config" test-s3-storage) || rc=$?
    if [ "$rc" -eq 0 ]; then
        {
            curl -fsS -o /dev/null -X PUT -H "$(get_auth_header)" --data-binary "@$WORKSPACE/role.tar.gz" \
                "${hosted_url}/${upload_path}" && \
            curl -fsS "${proxy_url}/${download_path}" -o "$WORKSPACE/s3-cold.tar.gz" && \
            cmp "$WORKSPACE/role.tar.gz" "$WORKSPACE/s3-cold.tar.gz" && \
            printf '\n# Updated archive\n' >> "$role_root/tasks/main.yml" && \
            tar -C "$WORKSPACE/role-src" -czf "$WORKSPACE/role-replacement.tar.gz" "${NS}.${ROLE_NAME}" && \
            curl -fsS -o /dev/null -X PUT -H "$(get_auth_header)" --data-binary "@$WORKSPACE/role-replacement.tar.gz" \
                "${hosted_url}/${upload_path}" && \
            curl -fsS "${hosted_url}/${download_path}" -o "$WORKSPACE/s3-hosted.tar.gz" && \
            cmp "$WORKSPACE/role-replacement.tar.gz" "$WORKSPACE/s3-hosted.tar.gz" && \
            curl -fsS "${proxy_url}/${download_path}" -o "$WORKSPACE/s3-warm.tar.gz" && \
            cmp "$WORKSPACE/role.tar.gz" "$WORKSPACE/s3-warm.tar.gz"
        } || rc=$?
    fi
    if [ -n "$proxy_id" ]; then
        delete_repo "$proxy_id" || rc=1
    fi
    if [ -n "$hosted_id" ]; then
        delete_repo "$hosted_id" || rc=1
    fi
    return "$rc"
}

print_test "S3 hosted replacement preserves the indexed proxy archive"
if run_cmd verify_s3_replacement_and_cache; then
    pass
else
    fail "S3 hosted overwrite or proxy cache integrity check failed"
fi

write_ansible_cfg "$WORKSPACE/real.cfg" "$REAL_PROXY"
print_test "Install real upstream collection and role through proxy"
mkdir -p "$WORKSPACE/real-collections" "$WORKSPACE/real-roles"
export ANSIBLE_CONFIG="$WORKSPACE/real.cfg"
export ANSIBLE_GALAXY_CACHE_DIR="$WORKSPACE/galaxy-cache-real"
mkdir -p "$ANSIBLE_GALAXY_CACHE_DIR"
if run_cmd "$ANSIBLE_218" collection install "ansible.posix:2.0.0" --server pkgly -p "$WORKSPACE/real-collections" --force; then
    real_collection_cache="/pkgly-storage/${STORAGE}/${REAL_PROXY_ID}/ansible-proxy-cache/collections/ansible/posix/ansible-posix-2.0.0.tar.gz"
    if [ -f "$real_collection_cache" ] && tar -tzf "$real_collection_cache" > "$WORKSPACE/real-collection.list" && grep -qx MANIFEST.json "$WORKSPACE/real-collection.list"; then
        pass
    else
        fail "Real upstream collection was not cached correctly"
    fi
else
    fail "Real upstream collection install failed"
fi

print_test "Install real upstream role through GitHub/codeload redirect"
if run_cmd "$ANSIBLE_222" role install "geerlingguy.apache,4.2.1" --server pkgly -p "$WORKSPACE/real-roles" --force; then
    real_role_cache="/pkgly-storage/${STORAGE}/${REAL_PROXY_ID}/ansible-proxy-cache/roles/geerlingguy/apache/4.2.1.tar.gz"
    if [ -f "$real_role_cache" ] && tar -tzf "$real_role_cache" > "$WORKSPACE/real-role.list" && grep -q 'meta/main.yml' "$WORKSPACE/real-role.list"; then
        pass
    else
        fail "Real upstream role was not cached correctly"
    fi
else
    fail "Real upstream role install failed"
fi

publish_collection_pages() {
    local archive
    mkdir -p "$WORKSPACE/pages" || return 1
    # Keep the files and their checksums from the CLI-built collection. Only the version changes.
    python3 - "$WORKSPACE/build218/${NS}-${DEP}-1.0.0.tar.gz" "$WORKSPACE/pages" <<'PY' || return 1
import io
import json
from pathlib import Path
import sys
import tarfile

with tarfile.open(sys.argv[1], "r:gz") as source:
    manifest = json.load(source.extractfile("MANIFEST.json"))
    members = [(member, source.extractfile(member).read() if member.isfile() else None)
               for member in source.getmembers() if member.name != "MANIFEST.json"]
    for patch in range(1, 101):
        manifest["collection_info"]["version"] = f"1.0.{patch}"
        payload = json.dumps(manifest).encode()
        entry = tarfile.TarInfo("MANIFEST.json")
        entry.size = len(payload)
        with tarfile.open(Path(sys.argv[2]) / f"1.0.{patch}.tar.gz", "w:gz") as target:
            target.addfile(entry, io.BytesIO(payload))
            for member, content in members:
                target.addfile(member, io.BytesIO(content) if content is not None else None)
PY
    for archive in "$WORKSPACE"/pages/*.tar.gz; do
        curl -fsS -o /dev/null -H "$(get_auth_header)" -F "file=@${archive}" \
            "${PKGLY_URL}/repositories/${STORAGE}/${HOSTED}/api/v3/artifacts/collections/" || return 1
    done
}

verify_collection_pages() {
    local repo="$1" config="$2" galaxy="$3" install_path="$4" first_page
    first_page=$(curl -fsS "${PKGLY_URL}/repositories/${STORAGE}/${repo}/api/v3/collections/${NS}/${DEP}/versions/?limit=100") || return 1
    jq -e '(.data | length == 100) and (.data | all(.version != "1.0.0"))' \
        <<< "$first_page" >/dev/null || return 1
    ANSIBLE_CONFIG="$config" ANSIBLE_GALAXY_CACHE_DIR="${install_path}-cache" \
        "$galaxy" collection install "${NS}.${DEP}:1.0.0" --server pkgly -p "$install_path" --force || return 1
    jq -e --arg link "/repositories/${STORAGE}/${repo}/api/v3/collections/${NS}/${DEP}/versions/?limit=100&offset=100" \
        '.links.next == $link' <<< "$first_page" >/dev/null || return 1
    jq -e '.collection_info.version == "1.0.0"' \
        "$install_path/ansible_collections/${NS}/${DEP}/MANIFEST.json" >/dev/null
}

print_test "Install a collection from the second page with both Galaxy clients"
write_ansible_cfg "$WORKSPACE/pages-proxy.cfg" "$PAGES_PROXY"
if create_repo ansible "$PAGES_PROXY" "$HOSTED_PROXY_CONFIG" >/dev/null && \
   run_cmd publish_collection_pages && \
   run_cmd verify_collection_pages "$HOSTED" "$WORKSPACE/ansible.cfg" "$ANSIBLE_218" "$WORKSPACE/pages-hosted-218" && \
   run_cmd verify_collection_pages "$HOSTED" "$WORKSPACE/ansible.cfg" "$ANSIBLE_222" "$WORKSPACE/pages-hosted-222" && \
   run_cmd verify_collection_pages "$PAGES_PROXY" "$WORKSPACE/pages-proxy.cfg" "$ANSIBLE_218" "$WORKSPACE/pages-proxy-218" && \
   run_cmd verify_collection_pages "$PAGES_PROXY" "$WORKSPACE/pages-proxy.cfg" "$ANSIBLE_222" "$WORKSPACE/pages-proxy-222"; then
    pass
else
    fail "The oldest published collection version could not be installed through pagination"
fi

print_summary
