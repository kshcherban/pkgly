# Minimum Release Age

Proxy repositories can hold back upstream versions until they have been
published for a minimum amount of time. Malicious or compromised releases are
usually detected and unpublished within hours or days, so a cooldown period
keeps them out of builds without pinning every dependency.

The policy is available on **proxy** repositories only. It is configured in the
proxy section of the **NPM Repository Config** and the **NuGet Repository
Config**. Hosted repositories are not affected. A virtual repository serves its
proxy members' filtered results, so set the policy on each proxy member.

## Configuration

| Field | Type | Default | Description |
| --- | --- | --- | --- |
| `minimum_release_age_hours` | integer | `0` | Hours since the upstream publish time before a version is served. `0` disables the policy. |
| `release_age_exclusions` | list of strings | `[]` | Package names exempt from the policy. Case-insensitive. A trailing `*` matches by prefix, for example `@my-org/*` or `Contoso.*`. |

Changes apply as soon as the repository config is saved, with no restart.

## Behaviour

- **Fails closed.** A version with no publish time, or one that cannot be
  parsed, counts as too new and is hidden.
- **Hidden versions** are removed from package metadata, so a version range
  resolves to the newest eligible version.
- **Blocked downloads.** Direct requests for a too-new version, such as an
  exact-version manifest or a lockfile that already pins the tarball or
  `.nupkg`, return `404` with a message that names the minimum release age policy.
- **Trailing slashes.** `<path>/` gets the same decision as `<path>` for `GET`
  and `HEAD`. A trailing slash is removed before the request is classified, so
  it cannot turn a tarball or `.nupkg` request into an unchecked passthrough.
- **Already-cached artifacts.** The policy applies on every request, so an
  artifact cached before the policy was enabled is still refused until it is old
  enough.

### npm

- Uses the packument `time` map (`version -> ISO timestamp`).
- `dist-tags` that point at a hidden version move to the highest remaining
  version that is not above it. Stable tags only move to stable versions. If no
  version qualifies, the tag is removed. If every version of a package is too
  new, installs fail with `ETARGET` / "No matching version".
- Exact-version manifests (`GET /<package>/<version-or-tag>`) are served from
  the filtered packument, so `npm view pkg@latest` matches what `npm install`
  would pick.
- While the policy is enabled, the proxy does not fall back to unfiltered
  upstream passthrough responses.
- Tarball requests are checked against the real package name taken from the
  trailing `<name>/-/<file>.tgz` segments of the URL, so exclusions and the
  `404` message use `vite`, not an upstream path such as
  `javascript-upstream/vite`.

### NuGet

- The flat container version list (`v3/flatcontainer/<id>/index.json`) has no
  timestamps. Publish times come from the upstream SemVer 2.0 registration hive
  (`RegistrationsBaseUrl/3.6.0`, which falls back to the first
  `RegistrationsBaseUrl`) and are cached in memory for 10 minutes per package.
  Every NuGet document is filtered against those times, so the flat container,
  the registration and direct downloads always agree.
- Registration indexes, registration pages
  (`v3/registration/<id>/page/<lower>/<upper>.json`) and leaves are filtered.
  The `lower`, `upper` and `count` of each page are recomputed from the
  versions that remain, and a page with no eligible version is removed from the
  index and answers `404` when requested directly. A page keeps its original
  `@id`, which is derived from the upstream page range.
- `.nupkg` and `.nuspec` downloads of too-new versions return `404`.
- **Unlisted versions.** nuget.org reports a publish date of `1900-01-01` for
  unlisted versions. That placeholder is never treated as a publish time,
  otherwise a version published and then unlisted inside the cooldown would
  download freely. Instead:
  - if the version's catalog entry (`catalogEntry.@id`) was committed before
    the cutoff, the version is old enough and is served;
  - otherwise the real creation time is read from that catalog leaf (its
    `created` field) and checked like any other publish time. Only catalog
    URLs under the upstream's `Catalog/3.0.0` resource are fetched, through the
    normal egress policy. Results are cached for 24 hours, and at most 16
    lookups are made per package each time its publish times are refreshed;
  - a version whose real time cannot be established (no catalog, lookup
    failed, lookup budget used up) stays hidden.
- If the upstream registration cannot be reached, the request fails with
  `502` and the message `Minimum release age could not be verified` instead of
  serving unverified versions.

## Choosing a value

Common choices are 24 to 72 hours for fast-moving JavaScript dependencies and
about 7 days (`168`) for stricter environments. Add internal scopes and
packages you publish yourself to `release_age_exclusions`. Use the same list to
pull an urgent security fix early.
