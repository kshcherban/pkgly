# Ansible Galaxy Repositories

Pkgly supports Ansible Galaxy roles and collections through the `ansible` repository type in **Hosted** and **Proxy** modes. A single repository can serve both roles and collections; their storage paths and catalog identities are separate even when names and versions match.

| Capability | Hosted | Proxy |
|---|---|---|
| Collections (`namespace.name`) | Yes | Yes |
| Roles (`namespace.name`) | Yes | Yes |
| `ansible-galaxy` collection publish | Yes | No |
| Authenticated role archive upload | Yes | No |
| Dependency metadata | Yes | Yes |
| SHA-256 verification | Upload and download | Upstream archive before cache |
| Metadata cache TTL | — | Yes, keyed by path and query |
| Immutable archive cache | Versioned storage | Yes |
| Package browsing and deletion | Yes | Yes |
| Local and S3 storage | Yes | Yes |

## Configuration

Hosted repositories can optionally allow replacing an existing version:

```json
{
  "type": "Hosted",
  "config": {
    "overwrite": false
  }
}
```

Proxy repositories use Galaxy API base URLs. If `routes` is omitted, the default is `https://galaxy.ansible.com/api/`. An explicit empty `routes` array is rejected.

```json
{
  "type": "Proxy",
  "config": {
    "routes": [
      {
        "url": "https://galaxy.ansible.com/api",
        "name": "Ansible Galaxy"
      }
    ],
    "metadata_cache_ttl": 3600
  }
}
```

## Discovery and client configuration

Repositories support Galaxy API discovery at the repository root and at `/api/`:

```json
{
  "available_versions": {
    "v3": "v3/",
    "v1": "v1/"
  }
}
```

Point `ansible-galaxy` at the standard repository URL:

```ini
[galaxy]
server_list = pkgly

[galaxy_server.pkgly]
url = https://packages.example.com/repositories/<storage>/<repository>
username = <username>
password = <password-or-token>
```

Basic authentication and Pkgly API tokens are supported. Role archive downloads made by `ansible-galaxy` do not send credentials, so a hosted role repository must be public with repository authentication disabled (or otherwise readable without credentials). Collection downloads use the configured server credentials.

## Limits and validation

- Uploaded and proxied archives are limited to 128 MiB compressed and 256 MiB uncompressed with at most 32768 entries and 8 MiB metadata files.
- Archives are validated without extracting to disk. Unsafe paths, traversal, sparse entries, external links, malformed tar/gzip data, and missing manifests are rejected.
- Collection uploads require exactly one regular `MANIFEST.json` and one regular `FILES.json` at the archive root. Wrapped collection root directories, `./`-prefixed metadata entries, duplicates, directories, and symlinks for those names are rejected. `MANIFEST.json` must contain `collection_info` with namespace, name, SemVer version, and dependencies; `FILES.json` must be a JSON object with a `files` array.
- Role uploads require a real role layout containing `meta/main.yml` or `meta/main.yaml`.
- Hosted role responses omit GitHub fallback coordinates (`github_user`, `github_repo`, `github_branch`), so a missing role version cannot silently install from GitHub.
- Hosted duplicate versions return `409 Conflict` unless `overwrite` is enabled. Overwrites publish to a fresh per-revision storage path and remove the replaced object only after the database commit succeeds; reads use a shared project lock while opening the referenced archive.
- Proxied collections verify the upstream SHA-256 before the archive is cached. Proxy cache hits require an active matching package row, a committed version whose path matches that row, and a complete storage object. Role downloads only follow redirects within the supplying route origin or the narrow HTTPS `github.com`/`codeload.github.com` scope. Collection redirects stay on the supplying route origin, with the exact official Galaxy S3 CDN origin allowed only for official `https://galaxy.ansible.com` metadata.

## Management

- Package records appear in the repository **Packages** tab and search with measured SHA-256 digests and sizes.
- Deleting an exact stored archive path removes its storage object, `package_files` row, and catalog version. Legacy package/version paths are matched by package-file path and metadata filename so role and collection versions remain independent.
- Rebuild the package catalog after migrations with `pkgly search reindex ansible-hosted --repository <uuid>` or `pkgly search reindex ansible-proxy --repository <uuid>`.
- Writes are staged under a hidden `.nr-meta`-suffixed object and atomically moved to their final path before SQL publication, so repository browse never exposes partial objects.

## Out of scope

- Virtual Ansible repositories
- GitHub role import service

## Guides

- [Hosted Repositories](./hosted.md)
- [Proxy Setup](./proxy.md)
- [HTTP Routes](./routes.md)
