# Hosted Ansible Repositories

Hosted Ansible repositories store roles and collections natively in Pkgly storage, catalog them in the package index, and expose Galaxy v1/v3 APIs under:

```text
https://<host>/repositories/<storage>/<repository>/
```

Discovery is available at the repository root and at `.../api/`.

## Publishing a collection

Use the real `ansible-galaxy` client. Basic auth or a token can be configured in `ansible.cfg`:

```ini
[galaxy]
server_list = pkgly

[galaxy_server.pkgly]
url = https://packages.example.com/repositories/default/ansible-hosted
username = admin
password = <password-or-token>
```

Build and publish:

```bash
ansible-galaxy collection build
ansible-galaxy collection publish ./acme-demo-1.0.0.tar.gz --server pkgly
```

Pkgly accepts both `multipart/form-data` file bodies used by ansible-core 2.18 (base64 `Content-Transfer-Encoding`) and 2.22+ (binary). The optional `sha256` form field is verified when present. Pkgly parses `MANIFEST.json`, stores dependencies and collection metadata, and returns a task URL. Polling the task URL reports `state: "completed"` with `finished_at` once the archive and catalog rows are persisted.

Install collections, including dependencies, against the same server:

```bash
ansible-galaxy collection install acme.top:1.0.0 --server pkgly
```

## Uploading a role

Roles are uploaded as `.tar.gz` archives containing a `meta/main.yml` (or `meta/main.yaml`) in either the archive root or a single top-level role directory:

```bash
curl --fail-with-body \
  -X PUT \
  -H "Authorization: Bearer ${PKGLY_TOKEN}" \
  --data-binary @acme.demo-1.0.0.tar.gz \
  "https://packages.example.com/repositories/default/ansible-hosted/roles/acme/demo/1.0.0.tar.gz"
```

Install the role with the real client:

```bash
ansible-galaxy role install acme.demo,1.0.0 --server pkgly
```

Role downloads do not forward the client credentials. Keep the repository publicly readable with repository authentication disabled when using unauthenticated role installs.

## Storage layout

- First collection publish uses `collections/<namespace>/<name>/<namespace>-<name>-<version>.tar.gz`.
- First role publish uses `roles/<namespace>/<name>/<version>.tar.gz`.
- Revisions use `<project>/revisions/<uuid>/<archive filename>`.

Pkgly stages uploads in hidden storage and moves them atomically before committing the catalog records. It uses a fresh revision path for overwrites and when the first-publish path is already occupied. A single SQL transaction switches the version path and updates the package file index. Pkgly keeps the previous object until the replacement commits.

After a database error, Pkgly checks the committed path under the project lock before removing any files. Downloads take a shared project lock while looking up and opening the archive, so a concurrent overwrite can safely retire the old path.

Role and collection catalog project keys are distinct (`role:...` and `collection:...`), so both can share the same `namespace.name` and version. Both write standard `package_files` rows with measured SHA-256 digests and sizes. Admin package deletion removes the exact archive and catalog version.
