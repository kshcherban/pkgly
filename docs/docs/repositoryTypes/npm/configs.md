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

### Where tarballs are fetched from

Package metadata comes from the upstream, so the `dist.tarball` URL in it is
untrusted input. The proxy only fetches from the **repository scope**:

- every configured route: its scheme, host, port and path prefix;
- every entry of `trusted_tarball_origins`, an optional list of URLs (scheme,
  host, port and path prefix) of registries or CDNs this repository may
  download tarballs from.

```json
{
  "type": "Proxy",
  "config": {
    "routes": [{ "url": "https://registry.example.com/npm", "name": "example" }],
    "trusted_tarball_origins": ["https://cdn.example.com/tarballs/"]
  }
}
```

A path prefix matches whole path segments: `https://cdn.example.com/tarballs/`
covers `/tarballs/a.tgz` but not `/tarballs-private/a.tgz` or `/other/a.tgz`.

When a tarball is requested and is not cached, the proxy tries these upstream
locations in order and caches the first that succeeds:

1. The `dist.tarball` URL the upstream packument declares for that version,
   when it is under a configured route.
2. `<route>/<name>/-/<file>.tgz` on each configured route. This keeps downloads
   on the configured route when the packument advertises another host, which
   matters when the route is a gateway that adds upstream credentials.
3. The declared `dist.tarball` URL, when it is under a
   `trusted_tarball_origins` entry.

A declared URL outside the repository scope is never requested and nothing is
cached for it. The request falls through to step 2 and answers `404` if the
routes do not have the file.

Redirects are followed one hop at a time, at most 5 per request, and each hop
is checked:

- A hop inside the repository scope is allowed under the instance
  [egress policy](/sysAdmin/#security-sensitive-configuration), including its
  `allowed_hosts` and `allowed_cidrs` exceptions for private destinations.
- A request that started on a configured route (steps 1 and 2, and metadata
  requests) may be redirected outside the scope only to a **public**
  destination. This is what lets a registry answer with a presigned object
  storage URL (Cloudflare R2, S3) without extra configuration. The
  `allowed_hosts` and `allowed_cidrs` exceptions do not apply outside the
  scope, so an internal service that was allowed for another integration is
  not reachable through this repository, neither directly nor by redirect.
- A request that started from a metadata-declared URL (step 3) must stay
  inside the repository scope on every hop. Add the redirect target to
  `trusted_tarball_origins` if such a CDN redirects elsewhere.

If a route itself redirects to a private object store, list that store in
`trusted_tarball_origins` (and allow it in the egress policy).

Client URLs issued by earlier releases, which carried the upstream path prefix
(`<repository>/javascript/<name>/-/<file>.tgz`), keep working: the package name
and file are read from the trailing `<name>/-/<file>.tgz` segments, so lockfiles
do not need to be regenerated.

## Virtual

See [Virtual](/repositoryTypes/npm/virtual).
