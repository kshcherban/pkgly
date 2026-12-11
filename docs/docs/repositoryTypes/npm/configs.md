# NPM Configs

NPM repositories are configured under the `npm` config type.

## Hosted

```json
{
  "type": "Hosted"
}
```

## Proxy

```json
{
  "type": "Proxy",
  "config": {
    "routes": [{ "url": "https://registry.npmjs.org", "name": "npmjs" }],
    "minimum_release_age_hours": 72,
    "release_age_exclusions": ["@my-org/*"]
  }
}
```

- `routes` are tried in order. An empty list uses `https://registry.npmjs.org`.
- `minimum_release_age_hours` (optional, default `0` = disabled) hides upstream
  versions published more recently than this many hours.
- `release_age_exclusions` (optional) lists package names exempt from that policy.

See [Minimum Release Age](/knowledge/minimum-release-age) for details.

### Tarball URLs

Clients of a proxy always receive standard npm tarball URLs,
`<repository>/<name>/-/<file>.tgz` (scoped: `<repository>/@scope/<name>/-/<file>.tgz`),
whatever layout the upstream uses. The upstream host and any upstream path
prefix (for example Chainguard's `javascript-upstream/`) never appear in the
URLs written to package metadata, and cached tarballs and catalog entries are
keyed by the real package name.

When a tarball is requested and is not cached, the proxy tries these upstream
locations in order and caches the first that succeeds:

1. The `dist.tarball` URL the upstream packument declares for that version,
   when it is on the same scheme, host and port as a configured route.
2. `<route>/<name>/-/<file>.tgz` on each configured route. This keeps downloads
   on the configured route when the packument advertises another host, which
   matters when the route is a gateway that adds upstream credentials.
3. The declared `dist.tarball` URL on another host (a CDN).

Every location, and every redirect it answers with, is subject to the
[egress policy](/sysAdmin/#security-sensitive-configuration).

Client URLs issued by earlier releases, which carried the upstream path prefix
(`<repository>/javascript/<name>/-/<file>.tgz`), keep working: the package name
and file are read from the trailing `<name>/-/<file>.tgz` segments, so lockfiles
do not need to be regenerated.

## Virtual

See [Virtual](/repositoryTypes/npm/virtual).
