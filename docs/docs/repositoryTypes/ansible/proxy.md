# Ansible Galaxy Proxy Repositories

Ansible proxy repositories are read-only and proxy upstream Galaxy APIs for both roles and collections.

## Configuration

The default route is the official Galaxy API:

```json
{
  "type": "Proxy",
  "config": {}
}
```

Equivalent to:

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

A configured route may point at another Pkgly hosted Ansible repository such as `http://pkgly:8888/repositories/default/ansible-hosted`. Routes use HTTP(S) URLs without embedded credentials, query strings, or fragments and must satisfy the instance egress policy.

## Caching and safety

- Pkgly caches metadata for `metadata_cache_ttl` seconds under `ansible-proxy-cache/metadata/`. The cache key includes the route, path, and supported query parameters. Fresh and stale entries retain the supplying route and the final metadata URL.
- When upstream routes are unavailable, Pkgly serves stale cached metadata if present and falls back to the local proxy catalog for already-cached roles and collections so cached packages remain installable offline even after metadata cache expiration or eviction.
- Relative artifact URLs resolve against the supplying route's directory, or against the final metadata URL after a redirect. For directory resolution, `/route-two/api` and `/route-two/api/` are equivalent.
- Role searches try later routes when a result set is empty. The matching route supplies the role ID and every version page. Pkgly replaces upstream role IDs with local IDs and removes GitHub fallback fields. Collection and role pagination links are root-relative and preserve the local repository path and query filters.
- Pkgly verifies each collection archive against the upstream SHA-256 and validates its tar.gz contents before indexing it. It stages archives in hidden storage and moves them atomically under the database project lock.
- Cache hits require an active package file row, a committed version at the same path, and a storage object of the indexed size. Pkgly also checks the object's SHA-256 when the storage backend provides it. Missing, truncated, or unindexed objects trigger a fresh download. A repair of an indexed version must match the committed SHA-256.
- Cached collection archives use `ansible-proxy-cache/collections/<namespace>/<name>/<namespace>-<name>-<version>.tar.gz`. Cached roles use `ansible-proxy-cache/roles/<namespace>/<name>/<version>.tar.gz`.
- Collection downloads start on the origin that supplied their metadata. Official `https://galaxy.ansible.com` collection downloads can redirect to `https://ansible-galaxy-ng.s3.dualstack.us-east-1.amazonaws.com/`. Role downloads can also use HTTPS archive URLs on `github.com` and `codeload.github.com`. Pkgly sends upstream requests without credentials.
- Proxy repositories reject uploads (`POST`/`PUT`) with `405 Method Not Allowed`.

## Client configuration

```ini
[galaxy]
server_list = pkgly

[galaxy_server.pkgly]
url = https://packages.example.com/repositories/default/ansible-proxy
```

Then use standard commands:

```bash
ansible-galaxy collection install ansible.posix:2.0.0 --server pkgly
ansible-galaxy role install geerlingguy.apache,4.2.1 --server pkgly
```
