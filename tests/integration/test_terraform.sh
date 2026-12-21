#!/bin/bash
# ABOUTME: Integration tests for Terraform hosted and proxy provider repositories.
# ABOUTME: Verifies repository creation, signed publishing, mirror/registry endpoints, and deletion.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
source "${SCRIPT_DIR}/common.sh"

TEST_NAME="Terraform Provider Repository Tests"
STORAGE_NAME="$TEST_STORAGE"
HOSTED_REPO="terraform-hosted-test"
PROXY_REPO="terraform-proxy-test"
TEST_HOSTNAME="providers.test"

print_section "$TEST_NAME"
for tool in jq curl openssl gpg terraform; do
    command -v "$tool" >/dev/null
done

if [ "${1:-}" = "--prepare" ]; then
    umask 077
    openssl req -x509 -newkey rsa:2048 -nodes -days 1 -subj '/CN=providers.test' \
        -addext 'subjectAltName=DNS:providers.test' -keyout /terraform/server.key -out /terraform/server.crt \
        2>/terraform/openssl.log || { cat /terraform/openssl.log >&2; exit 1; }
    sed -e 's|^app_url = .*|app_url = "https://providers.test/"\nis_https = true|' \
        -e 's|^bind_address = .*|bind_address = "0.0.0.0:443"|' \
        /config/pkgly.test.toml > /terraform/pkgly.toml
    cat >> /terraform/pkgly.toml <<'TLS'

[web_server.tls]
certificate_chain = "/terraform/server.crt"
private_key = "/terraform/server.key"
TLS
    exit 0
fi

export PKGLY_URL=https://providers.test
export SSL_CERT_FILE=/terraform/server.crt CURL_CA_BUNDLE=/terraform/server.crt
export CHECKPOINT_DISABLE=1 TF_IN_AUTOMATION=1
curl --retry 12 --retry-connrefused --retry-delay 1 -fs "$PKGLY_URL/health" >/dev/null ||
    curl -fsS "$PKGLY_URL/health" >/dev/null

# Login over native TLS requires the client's socket address to reach authentication.
login_status=$(curl -sS -o /dev/null -w '%{http_code}' \
    -H 'Content-Type: application/json' \
    --data '{"email_or_username":"local-diagnostic-user-invalid","password":""}' \
    "$PKGLY_URL/api/user/login")
assert_http_status "401" "$login_status" "Native TLS forwards client connection info to login"

# Verify invalid proxy configuration (HTTP upstream) is rejected
bad_status=$(curl -s -o /dev/null -w "%{http_code}" \
    -X POST \
    -H "Authorization: Bearer ${TEST_TOKEN}" \
    -H "Content-Type: application/json" \
    -d '{"type":"Proxy","config":{"routes":[{"hostname":"registry.terraform.io","url":"http://registry.terraform.io"}]}}' \
    "${PKGLY_URL}/api/repository/config/terraform/validate")
assert_http_status "400" "$bad_status" "HTTP proxy route validation must fail"

# The configured default must be discoverable without a frontend redirect.
curl -fsS "$PKGLY_URL/.well-known/terraform.json" |
    jq -e --arg path "/repositories/$STORAGE_NAME/$HOSTED_REPO/v1/providers/" '.["providers.v1"] == $path'

# Verify path traversal is rejected
traversal_status=$(curl --path-as-is -s -o /dev/null -w "%{http_code}" \
    -H "Authorization: Bearer ${TEST_TOKEN}" \
    "${PKGLY_URL}/repositories/${STORAGE_NAME}/${HOSTED_REPO}/${TEST_HOSTNAME}/../evil/index.json")
if [ "$traversal_status" != "400" ] && [ "$traversal_status" != "404" ]; then
    echo "FAIL: expected 400 or 404 for traversal path, got ${traversal_status}"
    exit 1
fi

# Verify missing hosted provider returns 404
missing_status=$(curl -s -o /dev/null -w "%{http_code}" \
    -H "Authorization: Bearer ${TEST_TOKEN}" \
    "${PKGLY_URL}/repositories/${STORAGE_NAME}/${HOSTED_REPO}/${TEST_HOSTNAME}/acme/missing/index.json")
assert_http_status "404" "$missing_status" "Missing hosted provider returns 404"

# Verify proxy rejects unconfigured upstream hostnames
unconfigured_host_status=$(curl -s -o /dev/null -w "%{http_code}" \
    -H "Authorization: Bearer ${TEST_TOKEN}" \
    "${PKGLY_URL}/repositories/${STORAGE_NAME}/${PROXY_REPO}/evil.example.com/hashicorp/null/index.json")
assert_http_status "404" "$unconfigured_host_status" "Unconfigured proxy hostname returns 404"

# Verify proxy rejects direct registry endpoints
proxy_registry_status=$(curl -s -o /dev/null -w "%{http_code}" \
    -H "Authorization: Bearer ${TEST_TOKEN}" \
    "${PKGLY_URL}/repositories/${STORAGE_NAME}/${PROXY_REPO}/v1/providers/hashicorp/null/versions")
assert_http_status "404" "$proxy_registry_status" "Proxy repository rejects direct registry endpoints"

# Verify proxy rejects upload
proxy_upload_status=$(curl -s -o /dev/null -w "%{http_code}" \
    -X POST \
    -H "Authorization: Bearer ${TEST_TOKEN}" \
    "${PKGLY_URL}/repositories/${STORAGE_NAME}/${PROXY_REPO}/upload")
assert_http_status "405" "$proxy_upload_status" "Proxy repository rejects uploads"

work=$(mktemp -d)
cd "$work"
trap 'cd / && rm -rf "$work"' EXIT
export TF_CLI_CONFIG_FILE="$work/terraform.rc"
umask 077

terraform_install() {
    local mode=$1 source=$2 mirror=$3
    mkdir "$mode"
    printf 'credentials "providers.test" {\n  token = "%s"\n}\n' "$TEST_TOKEN" > "$TF_CLI_CONFIG_FILE"
    if [ -n "$mirror" ]; then
        printf 'provider_installation {\n  network_mirror {\n    url = "https://providers.test/repositories/%s/"\n  }\n}\n' \
            "$mirror" >> "$TF_CLI_CONFIG_FILE"
    fi
    cat > "$mode/main.tf" <<HCL
terraform {
  required_providers {
    null = {
      source = "$source"
      version = "3.2.3"
    }
  }
}
HCL
    if [ "$mode" = "offline" ]; then
        cp /results/terraform-provider.lock.hcl "$mode/.terraform.lock.hcl"
    fi
    if ! terraform -chdir="$mode" init -no-color -backend=false -input=false > "$mode/init.log" 2>&1; then
        sed -E 's/ticket=[^ &"]+/ticket=REDACTED/g' "$mode/init.log"
        exit 1
    fi
    if grep -q '^Warning:' "$mode/init.log"; then
        # A first install from a network mirror only locks the current platform.
        test "$mode" = proxy || test "$mode" = mirror
        test "$(grep -c '^Warning:' "$mode/init.log")" = 1
        grep -q 'Warning: Incomplete lock file information for providers' "$mode/init.log"
    fi
    terraform -chdir="$mode" validate
}

# Repeat in a clean working directory against a restarted server with upstream DNS disabled.
if [ "${1:-}" = "--offline" ]; then
    terraform_install offline hashicorp/null "$STORAGE_NAME/$PROXY_REPO"
    cmp /results/terraform-provider.lock.hcl offline/.terraform.lock.hcl
    exit 0
fi
terraform_install proxy hashicorp/null "$STORAGE_NAME/$PROXY_REPO"
cp proxy/.terraform.lock.hcl /results/terraform-provider.lock.hcl
# Reuse the real verified distribution for hosted publication, with a test publisher signature.
arch=$(terraform version -json | jq -er '.platform | sub("^linux_"; "")')
zip="terraform-provider-null_3.2.3_linux_$arch.zip"
proxy="$PKGLY_URL/repositories/$STORAGE_NAME/$PROXY_REPO/registry.terraform.io/hashicorp/null"
curl -fsS "$proxy/3.2.3/download/linux/$arch" -o "$zip"
other=amd64
if [ "$arch" = amd64 ]; then other=arm64; fi
second="terraform-provider-null_3.2.3_linux_$other.zip"
second_url="$proxy/3.2.3/download/linux/$other"
curl -fsS -D first.headers "$second_url" -o "$second"
curl -fsSI "$second_url" > repeat.headers
for headers in first.headers repeat.headers; do
    grep -iE '^(etag|content-length):' "$headers" | sort > "$headers.metadata"
    test "$(wc -l < "$headers.metadata")" -eq 2
done
cmp first.headers.metadata repeat.headers.metadata
curl -fsS "$second_url" -o repeat.zip
cmp "$second" repeat.zip
sha256sum "$zip" "$second" > SHA256SUMS
export GNUPGHOME="$work/gnupg"
mkdir -m 700 "$GNUPGHOME"
gpg --batch --passphrase '' --quick-generate-key "Pkgly Test <test@example.com>" rsa2048 sign 1d
gpg --armor --export > publisher.asc
gpg --batch --detach-sign SHA256SUMS

publish_release() {
    curl -sS -o response -w '%{http_code}' -H "$(get_auth_header)" \
        -F "namespace=$namespace" -F type=null -F version=3.2.3 -F protocols=5.0 \
        -F "archives=@$zip" -F "archives=@$second" -F shasums=@SHA256SUMS -F signature=@SHA256SUMS.sig \
        -F public_key=@publisher.asc "$1/upload"
}

namespace="acme$(date +%s)"
hosted="$PKGLY_URL/repositories/$STORAGE_NAME/$HOSTED_REPO"
s3="$PKGLY_URL/repositories/test-s3-storage/terraform-s3-test"
cp SHA256SUMS original
printf '\n' >> SHA256SUMS
assert_http_status 400 "$(publish_release "$hosted")"
mv original SHA256SUMS
for repo in "$hosted" "$s3"; do
    assert_http_status 201 "$(publish_release "$repo")" || { cat response; exit 1; }
    assert_http_status 409 "$(publish_release "$repo")"
done

# Private visibility protects the origin even when the auth configuration is disabled.
artifact="$hosted/v1/providers/$namespace/null/3.2.3"
assert_http_status 401 "$(curl -sS -o /dev/null -w '%{http_code}' "$artifact/archives/linux/$arch")"
ticket=$(curl -fsS -H "$(get_auth_header)" "$artifact/download/linux/$arch" | jq -er '.download_url | split("?ticket=")[1]')
link="$artifact/archives/linux/$arch?ticket=$ticket"
curl -fsSI "$link" >/dev/null
curl -fsS "$link" -o verified.zip
cmp "$zip" verified.zip
assert_http_status 401 "$(curl -sS -o /dev/null -w '%{http_code}' "$link")"

terraform_install origin "providers.test/$namespace/null" ""
terraform -chdir=origin providers lock -platform="linux_$arch" -platform="linux_$other"
terraform_install mirror "providers.test/$namespace/null" test-s3-storage/terraform-s3-test

for entry in '1 providers.test' '3 providers.test'; do
    id="74444444-0000-0000-0000-00000000000${entry%% *}"
    path="providers/${entry#* }/$namespace/null/3.2.3/$zip"
    curl -fsS -X DELETE -H "$(get_auth_header)" -H 'Content-Type: application/json' \
        -d "$(jq -cn --arg path "$path" '{paths:[$path]}')" "$PKGLY_URL/api/repository/$id/packages" |
        jq -e '.deleted == 1'
done
assert_http_status 404 "$(curl -sS -o /dev/null -w '%{http_code}' -H "$(get_auth_header)" "$artifact/download/linux/$arch")"
echo "PASS: $TEST_NAME"
