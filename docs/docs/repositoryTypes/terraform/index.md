# Terraform Provider Repositories

::: warning Experimental
Terraform provider repository support is currently marked experimental until the full end-to-end Terraform CLI acceptance suite passes.
:::

Pkgly supports Terraform providers through the `terraform` repository type in **Hosted** and **Proxy** modes.

| Capability | Hosted | Proxy |
|---|---|---|
| Terraform network mirror | Yes | Yes |
| Direct provider registry | Yes | No |
| Preserve existing provider addresses | Yes | Yes |
| Authenticated downloads | Yes | Yes |
| Provider publishing | Yes | No |
| SHA-256 verification | Yes | Yes |
| Publisher-signed releases | Yes | Upstream verification |
| Package browsing and search | Yes | Yes |
| Retention and deletion | Yes | Yes |
| Local and S3 storage | Yes | Yes |

## Out of scope for v1

- Terraform modules
- Virtual repositories
- Upstream registry authentication
- Server-managed signing keys
- Web-based uploads
- Terraform state storage

## Guides

- [Hosted Repositories](./hosted.md)
- [Proxy Setup](./proxy.md)
- [Troubleshooting](./troubleshooting.md)
