# Troubleshooting Terraform Repositories

## HTTPS Requirements

Terraform requires HTTPS for network mirrors and remote service discovery. Proxy routes also require HTTPS upstream URLs.

For Docker development, see [Local HTTPS on macOS](../../development.md#local-https-on-macos). Verify the mirror with a normal HTTPS request from the same environment as Terraform. Using `curl -k` would hide certificate errors that still prevent `terraform init`.

## Measuring mirror performance

The time between two provider lookups in Terraform's debug log includes the first provider's installation. It can include downloading, verifying checksums, extracting the ZIP and hashing installed files. A lock file pins the version and hashes but does not store the provider binary.

For a public mirror, time each request separately. Adjust the mirror path, version and platform to match your project. Run twice to compare the first request with a warm cache.

```bash
base=https://localhost:8000/repositories/test/tf/registry.terraform.io/hashicorp/aws
for path in index.json 6.75.0.json 6.75.0/download/darwin/arm64; do
  printf '%s ' "$path"
  curl -fsS -o /dev/null \
    -w 'HTTP %{http_code} first_byte=%{time_starttransfer}s total=%{time_total}s bytes=%{size_download}\n' \
    "$base/$path"
done
```

On a cache miss, Pkgly fetches platform metadata and verifies the signed checksums. It also downloads and verifies a missing ZIP before serving it. If the first byte arrives quickly, compare the full transfer time with `time terraform init`. A fast transfer followed by high CPU time points to work on the client.

For repeated installs across working directories, keep `.terraform.lock.hcl` and reuse Terraform's [plugin cache](https://developer.hashicorp.com/terraform/cli/config/config-file#provider-plugin-cache):

```bash
export TF_PLUGIN_CACHE_DIR="$HOME/.terraform.d/plugin-cache"
mkdir -p "$TF_PLUGIN_CACHE_DIR"
time terraform init
```

Terraform still queries the mirror for versions. Look for `Using ... from the shared cache directory` to confirm reuse. Avoid concurrent installs into the same plugin cache.

## Private Repositories and Reverse-Proxy Query Redaction

Terraform does not send `Authorization` headers when downloading mirror archive ZIPs or registry `SHA256SUMS` / `SHA256SUMS.sig` files. For Private or Hidden repositories and repositories with required authentication, Pkgly issues short-lived download tickets in the `?ticket=...` query parameter (10-minute TTL, consumed on `GET`, reusable for `HEAD`).

Pkgly automatically redacts `ticket` query parameters from request tracing, access logs, and audit records. When running behind Nginx, Caddy, or a cloud load balancer, configure your reverse proxy to strip or redact query strings (especially `ticket`) in its access logs as well.

Ticket-bearing metadata responses return `Cache-Control: private, no-store` and should never be cached by a CDN or shared proxy.

## Upstream Allowlisting and Egress Errors

If a proxy returns `502 Bad Gateway` for an upstream registry or CDN redirect:

- Confirm the upstream URL uses HTTPS and has no embedded credentials.
- Confirm the upstream hostname and release CDN resolve to globally routable IP addresses.
- For private internal registries configured explicitly on a route, check `[security.egress]` allowlists in `pkgly.toml`.

## Discovery Returns `404`

Check that:

1. `[site].terraform_default_repository` is set to `<storage>/<repository>`.
2. The referenced repository exists, is active, and is a hosted `terraform` repository.
3. The repository's configured hostname matches the hostname of `[site].app_url`.

Invalid configuration is logged at warning level on requests to `/.well-known/terraform.json`.

## Signature Verification Failures

- Ensure `SHA256SUMS.sig` is a **binary** detached signature (use `gpg --detach-sign`, not `--armor`).
- Sign the exact bytes uploaded in the `shasums` field without modifying line endings.
- Ensure `public_key` is ASCII-armored (`gpg --armor --export`).
