# NuGet Configs

NuGet repositories are configured under the `nuget` config type.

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
    "upstream_url": "https://api.nuget.org/v3/index.json"
  }
}
```

`upstream_url` should point at a NuGet V3 service index. Pkgly discovers the required resources from that index automatically.

Registration documents (`v3/registration/<id>/index.json`, the pages
`v3/registration/<id>/page/<lower>/<upper>.json` that large packages split
their versions into, and `v3/registration/<id>/<version>.json`) are served from
the upstream SemVer 2.0 hive (`RegistrationsBaseUrl/3.6.0`) when the upstream
has one, so they list the same versions as the flat container. The first
`RegistrationsBaseUrl` is used when there is no SemVer 2.0 hive, and as a
fallback for a document the SemVer 2.0 hive does not have.

The service index is upstream metadata, and the resources it lists
(registrations, flat container, catalog) may live on other hosts, as they do
on nuget.org. Requests to the scheme, host and port of `upstream_url` follow
the instance [egress policy](/sysAdmin/#security-sensitive-configuration),
including its `allowed_hosts` and `allowed_cidrs` exceptions. A resource, or a
redirect, on any other host is only fetched when that host is public: the
private-destination exceptions do not apply outside the upstream origin, so
upstream metadata cannot point the proxy at an internal service. An upstream
feed on a private network must therefore serve its resources from the same
origin as its service index. Redirects are followed one hop at a time, at most
5 per request.

URLs inside registration documents are rewritten to point at the proxy, with
one exception: `catalogEntry.@id` keeps the upstream catalog URL. It is an
identifier that NuGet clients do not download, and the proxy does not serve the
catalog.

### Minimum release age

Proxy repositories can hold back newly published upstream versions:

```json
{
  "type": "Proxy",
  "config": {
    "upstream_url": "https://api.nuget.org/v3/index.json",
    "minimum_release_age_hours": 168,
    "release_age_exclusions": ["Contoso.*"]
  }
}
```

Both fields are optional. `0` (the default) disables the policy. See
[Minimum Release Age](/knowledge/minimum-release-age) for details.

## Virtual

```json
{
  "type": "Virtual",
  "config": {
    "member_repositories": [
      {
        "repository_id": "11111111-1111-1111-1111-111111111111",
        "repository_name": "nuget-hosted",
        "priority": 0,
        "enabled": true
      },
      {
        "repository_id": "22222222-2222-2222-2222-222222222222",
        "repository_name": "nuget-proxy",
        "priority": 10,
        "enabled": true
      }
    ],
    "resolution_order": "Priority",
    "cache_ttl_seconds": 60,
    "publish_to": "11111111-1111-1111-1111-111111111111"
  }
}
```

Notes:
- `member_repositories` must not be empty.
- `publish_to` is optional. When omitted, Pkgly auto-selects the highest-priority enabled hosted member.
- `cache_ttl_seconds` controls virtual member-resolution caching and must be greater than zero.
