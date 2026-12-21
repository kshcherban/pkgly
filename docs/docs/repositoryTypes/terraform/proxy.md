# Terraform Proxy Repositories

Terraform proxy repositories expose upstream public registries as a Terraform network mirror, verifying OpenPGP signatures and SHA-256 checksums before caching archives locally.

## Configuration

```json
{
  "type": "Proxy",
  "config": {
    "routes": [
      {
        "hostname": "registry.terraform.io",
        "url": "https://registry.terraform.io"
      }
    ],
    "metadata_cache_ttl": 3600
  }
}
```

### Route rules

- Match routes by exact normalized hostname.
- Hostnames must be unique across routes.
- Upstream URLs must use HTTPS without embedded credentials, query strings, or fragments.
- Destinations are enforced against Pkgly's outbound egress policy (`OutOfScope::PublicOnly` for redirects and release hosts).
- Pkgly never forwards user credentials upstream.

## Client Configuration

Configure Terraform to use Pkgly as a network mirror:

For local Docker testing, follow [Local HTTPS on macOS](../../development.md#local-https-on-macos) and use a URL such as `https://localhost:8000/repositories/test/tf/` in your Terraform CLI configuration. Replace `test/tf` with your storage and repository names. Keep the trailing slash as required for [mirror URL resolution](https://developer.hashicorp.com/terraform/internals/provider-network-mirror-protocol).

```hcl
provider_installation {
  network_mirror {
    url     = "https://packages.example.com/repositories/default/terraform-proxy/"
    include = ["registry.terraform.io/*/*"]
  }
}
```

For private repositories, add credentials for the Pkgly host:

```hcl
credentials "packages.example.com" {
  token = "<pkgly-api-token>"
}
```

Pkgly mints short-lived, single-use opaque download tickets for mirror ZIP downloads so Terraform can fetch archives without forwarding your API token.

## Caching and Eviction

For slow installs, see [Measuring mirror performance](./troubleshooting.md#measuring-mirror-performance).

- Discovery, version lists, and package metadata are cached under `terraform-proxy-cache/{hostname}/` for `metadata_cache_ttl` seconds.
- Verified archives are stored under `providers/{hostname}/{namespace}/{type}/{version}/` and treated as immutable until evicted.
- Verified platform listings are cached separately from downloaded archives. A fresh listing needs no request to the upstream signing service.
- On the first download, Pkgly verifies the ZIP and saves it to storage before streaming the staged bytes to Terraform. Repeat requests on local storage use the verified size and SHA-256 from `release.json` while storage computes additional file hashes in the background. A size mismatch stops the download.
- The version lookup and ZIP request can reuse verified signed checksums for up to 60 seconds, capped by `metadata_cache_ttl`. Both checksum URLs and the publisher keys must match. Every newly downloaded ZIP still undergoes SHA-256 verification.
- During transient outages Pkgly can reuse stale verified listings and locally cached ZIPs. A client still needs an upstream connection for any platform that has never been downloaded. Signature and checksum failures stop the request.
- Each provider ZIP streams through a temporary file with a 1 GiB limit. Only verified archives are stored. The local `release.json` tracks the sizes and digests of cached platforms.
- Individual platform ZIPs can be evicted without removing sibling platforms; when the last platform is evicted, the release metadata is removed too.
- Lockfiles (`terraform providers lock`) remain valid across cache refreshes; changed upstream checksums for a cached release are rejected with `502 Bad Gateway`.
