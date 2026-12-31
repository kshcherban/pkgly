# Ansible Repository HTTP Routes

All routes are relative to the standard repository base:

```text
https://<host>/repositories/<storage>/<repository>/
```

The optional `/api/` prefix shown below is supported on every route; the repository root also serves discovery.

## Discovery

| Method | Path | Description |
|---|---|---|
| GET/HEAD | `/`, `/api/` | Returns `{"available_versions":{"v3":"v3/","v1":"v1/"}}` |

## Collections (v3)

| Method | Path | Description |
|---|---|---|
| POST | `/api/v3/artifacts/collections/` | Publish collection tarball (`file` plus optional `sha256` multipart fields) |
| GET | `/api/v3/imports/collections/{task-id}/` | Poll collection import task; returns `finished_at` after persistence (`task-id` is the catalog version UUID returned by publish) |
| GET | `/api/v3/collections/{namespace}/{name}/` | Collection metadata (`created_at`, `updated_at`, `versions_url`) |
| GET | `/api/v3/collections/{namespace}/{name}/versions/?limit=N&offset=M` | Version list with `data` and rewritten local `links` |
| GET | `/api/v3/collections/{namespace}/{name}/versions/{version}/` | Version metadata with dependencies, artifact SHA-256, signatures, and local download URL |
| GET | `/api/v3/collections/artifacts/{namespace}/{name}/{version}.tar.gz` | Download collection archive |
| GET | `/api/v3/collections/artifacts/{namespace}-{name}-{version}.tar.gz` | Download collection archive using Galaxy artifact filename |
| GET | `/api/v3/plugin/ansible/content/published/collections/index/...` | Official Galaxy plugin metadata paths |
| GET | `/api/v3/plugin/ansible/content/published/collections/artifacts/{filename}` | Official Galaxy plugin artifact path |

## Roles (v1 and upload)

| Method | Path | Description |
|---|---|---|
| GET | `/api/v1/roles/?owner__username=...&name=...` | Role lookup with stable `id` |
| GET | `/api/v1/roles/{id}/versions/?page_size=50` | Role versions with absolute local `download_url` and `next_link` |
| GET | `/api/v1/roles/artifacts/{namespace}/{name}/{version}.tar.gz` | Download role archive |
| PUT | `/roles/{namespace}/{name}/{version}.tar.gz` | Hosted role upload (requires Write permission) |

Collection version pagination `links` and role `next`/`next_link`/`previous`/`previous_link` values are root-relative paths under the local repository so `ansible-galaxy` 2.18 and newer can join them against the server origin without duplicating the scheme/host. Role search pagination preserves active `owner__username`, `name`, and `page_size` filters when upstream links only carry a page.

## Authentication and errors

- Hosted writes require authentication with `Write` permission.
- Private repositories require read permission. Repository auth configuration can additionally require authentication for all reads.
- Proxy repositories are read-only; `POST`/`PUT` return `405`.
- Invalid hosted multipart/archive data returns `400`; oversized hosted archives return `413`; duplicate versions return `409`; missing versions return `404`; upstream archive validation or integrity failures return `502`.
