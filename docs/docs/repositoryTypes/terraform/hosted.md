# Hosted Terraform Repositories

Hosted Terraform repositories store publisher-signed provider releases uploaded via multipart HTTP or `pkglyctl`.

## Configuration

```json
{
  "type": "Hosted",
  "config": {
    "hostname": "packages.example.com"
  }
}
```

When `hostname` is omitted, Pkgly defaults to the hostname parsed from `[site].app_url`.

## Direct Registry Discovery

Direct provider registry access (`required_providers` without a network mirror) is optional and disabled by default. Enable it in `pkgly.toml`:

```toml
[site]
app_url = "https://packages.example.com/"
terraform_default_repository = "default/terraform-hosted"
```

When configured, `GET /.well-known/terraform.json` advertises:

```json
{
  "providers.v1": "/repositories/default/terraform-hosted/v1/providers/"
}
```

Only an active hosted `terraform` repository whose configured hostname matches `site.app_url` is advertised.

## Publishing a Signed Release

Set `GPG_KEY` to the publisher's key fingerprint. Sign the checksums for the exact ZIPs you intend to upload with a **binary** detached signature. On macOS you can substitute `shasum -a 256` for `sha256sum`.

```bash
sha256sum terraform-provider-example_1.0.0_linux_amd64.zip \
  terraform-provider-example_1.0.0_darwin_arm64.zip > terraform-provider-example_1.0.0_SHA256SUMS
gpg --local-user "${GPG_KEY:?Set GPG_KEY}" --detach-sign --output terraform-provider-example_1.0.0_SHA256SUMS.sig \
  terraform-provider-example_1.0.0_SHA256SUMS
gpg --armor --export "$GPG_KEY" > publisher.asc
```

Upload all platforms in one request using **either** command below.

### Publish with pkglyctl

```bash
pkglyctl package upload terraform \
  default/terraform-hosted \
  acme example 1.0.0 \
  --protocols 5.0 \
  --archive terraform-provider-example_1.0.0_linux_amd64.zip \
  --archive terraform-provider-example_1.0.0_darwin_arm64.zip \
  --shasums terraform-provider-example_1.0.0_SHA256SUMS \
  --signature terraform-provider-example_1.0.0_SHA256SUMS.sig \
  --public-key publisher.asc
```

### Publish with curl

Set `PKGLY_URL` to your server URL without a trailing slash and `PKGLY_TOKEN` to an API token with write access to the repository. Repeat the `archives` field for each ZIP. Supply plugin protocol versions as one comma-separated field.

```bash
curl --fail-with-body --show-error --include \
  -H "Authorization: Bearer ${PKGLY_TOKEN:?Set PKGLY_TOKEN}" \
  -F 'namespace=acme' -F 'type=example' -F 'version=1.0.0' \
  -F 'protocols=5.0' \
  -F 'archives=@terraform-provider-example_1.0.0_linux_amd64.zip' \
  -F 'archives=@terraform-provider-example_1.0.0_darwin_arm64.zip' \
  -F 'shasums=@terraform-provider-example_1.0.0_SHA256SUMS' \
  -F 'signature=@terraform-provider-example_1.0.0_SHA256SUMS.sig' \
  -F 'public_key=@publisher.asc' \
  "${PKGLY_URL:?Set PKGLY_URL}/repositories/default/terraform-hosted/upload"
```

### Upload results

Pkgly returns `201 Created` on success and `409 Conflict` for an existing release. It verifies the detached signature against the exact `SHA256SUMS` bytes, validates each archive's ZIP structure and expected executable without extracting or executing it, and rejects duplicate platforms.

Pkgly stages the ZIPs on temporary disk before publishing. The configured web server upload limit applies to the whole multipart request. Each ZIP is limited to 1 GiB and each metadata field to 4 MiB. Allow enough temporary disk space for concurrent releases.

The catalog commits all platforms together. After a failed upload, retry the same release. A successful upload is immutable until the whole release is deleted.

## Client Configuration

**Direct hosted installation**

```hcl
terraform {
  required_providers {
    example = {
      source  = "packages.example.com/acme/example"
      version = "1.0.0"
    }
  }
}
```

**Private repository authentication**

```hcl
credentials "packages.example.com" {
  token = "<pkgly-api-token>"
}
```

**Hosted network mirror**

```hcl
provider_installation {
  network_mirror {
    url     = "https://packages.example.com/repositories/default/terraform-hosted/"
    include = ["packages.example.com/*/*"]
  }
}
```

## Deletion

Deleting a hosted provider release removes the entire signed unit (all platform ZIPs, `SHA256SUMS`, `SHA256SUMS.sig`, `signing-key.asc`, and `release.json`).
