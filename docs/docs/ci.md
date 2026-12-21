# CI build caching

PR integration checks use read-only access to published images and run the full
suite against the checked-out scripts and fixtures. Pushing another commit
cancels the superseded checks for that PR.

## Cargo tests

Pushes to `main` that change Rust manifests, the lockfile, toolchain settings,
Cargo configuration or the PR workflow warm the `workspace-tests` cache with
`cargo test --workspace --no-run` on a cache miss. PRs can restore that cache
and always run the full workspace tests. Caches saved by a PR are scoped to
that PR. Both jobs disable incremental compilation and test debug information
to reduce artifact size. Backtraces may have less source detail.

The `v1-rust` cache prefix separates test and macOS CLI caches from older
entries missing Cargo V2 fingerprints for packages with hyphenated names.

To diagnose recompilation, rerun the Cargo job once after its first run saves
the cache. Attempt 2 enables Cargo fingerprint logging. Check the cache restore
step for a hit and the test step for stale files or missing fingerprints.

## Pkgly image

For changes confined to `charts/`, `docs/`, `tests/`, `.github/`, `scripts/ci/`
and the root `README.md`, CI pulls the
application image tagged with the exact PR base SHA and uses it as `pkgly:test`.
These paths are outside the application's build inputs. Update the
allowlist in `scripts/ci/base-image.sh` if the Dockerfile starts consuming them.

Any other changed path, unavailable base commit, or failed image pull falls
back to building the PR checkout. That build imports the upstream GHCR
`buildcache-amd64` and uses the same `CARGO_INCREMENTAL=0` setting as main.
Main exports the per-architecture caches. PRs only read them.

The Rust builder and Pkgly runtime install Debian packages over HTTPS. The
runtime bootstraps trust from the Node base image's CA bundle.

Each PR also saves its own BuildKit cache in GitHub Actions. The
`pkgly-pr-amd64` scope includes intermediate stages so a rerun can reuse a
dependency recipe that main hasn't built yet. A fallback runner build uses
the separate `test-runner-pr-amd64` scope. A failed cache export does not
fail the tests. The first build pays the cost of uploading the layers.

Main exports the cargo-chef dependency layer and the `rust-libs` stage with
`mode=max`. Releases read the same per-architecture cache without overwriting it.
The first main build populates the library cache. A cold build compiles it locally
on the runner.

The `rust-libs` stage builds the library targets from `crates/` before copying
the release manifests, server source and frontend bundle. Its compiled artifacts
and Cargo fingerprints seed the final build's target directories. Changes under
`crates/` or to the dependency recipe invalidate this layer. Mutable Cargo
registry and Git mounts remain local to the builder.

Only `pkgly` and `pkgly-cli` follow the workspace release version. Maintain the
versions of `nr-core`, `nr-storage`, `nr-api` and `nr-macros` in their own
manifests and update their lockfile entries when changing those versions.

## Image publishing

The main branch build and release workflows use `github.repository` to select the GHCR image name.
They convert the name to lowercase. A fork publishes under its own repository name when Actions and package writes are enabled.
Builds, build caches, binary extraction, and release tags use that same name.
PR integration builds can still read the shared upstream cache.

Main builds both architectures with the final commit ID embedded in Pkgly.
For releases, each native Linux build extracts both `pkgly` and `pkglyctl` from
the tagged commit's image, strips the CLI, runs its help command, and uploads
the SHA-named binaries. Only releases run the native macOS CLI build.

## Test-runner image

On main, the `Test runner cache` workflow builds the amd64 runner, checks its
package tools, and publishes the tested image to the repository's GHCR package.
Both workflows use `scripts/ci/runner-tag.sh` to hash the `tests/docker/`
Git tree ID and the Maven fixture POM's blob ID into the runner tag.
An unpublished context or failed pull triggers a local build of that checkout.

Changes to either build input, the tag script, the Python smoke fixture, or
the publisher workflow trigger publication. The weekly rebuild refreshes
upstream packages under the same tag after smoke checks pass. Maintainers
can also run the publisher manually on main.

The runner installs Debian packages over HTTPS and uses the headless Java 21 JDK.
It copies .NET 8 from Microsoft's SDK image and downloads Go for the runner's
architecture so the same Dockerfile can build on amd64 and arm64.
If the Debian archive CDN is unreliable, pass `--build-arg DEBIAN_ARCHIVE=<https-mirror-url>`
to the runner build to select another Debian archive mirror.
Python packaging commands run through `/opt/python`, a virtual environment that
can access Debian's setuptools and wheel packages without modifying the managed
system Python environment.

The runner preloads Maven plugins by running the fixture POM through the
`deploy` phase with installation and deployment disabled. This avoids plugin
prefix lookups and keeps the fixture out of the local repository. The smoke
check repeats the lifecycle offline with the Java sources. The integration
suite also packages the fixture offline. Deployments, consumer resolution and
the Maven proxy check use the integration stack; the proxy fetches the fixture
from `maven-hosted` instead of Maven Central. Only a cold runner build requires
Maven Central.

The repository tests use a surviving Maven artifact for the unauthenticated
upload check, credentials when reading metadata from the authenticated NPM
repository, and explicit control-directory permissions when building Debian
fixtures. These checks retain their protocol assertions across tool versions.

## Validation

Both the PR and runner publishing workflows execute `tests/docker/test-runner.sh` in
the built image to check the package tools and build and install a Python wheel.
PR checks then run the full Docker-backed repository integration suite.

The shared Rust test logger writes through the test harness. Passing tests keep
expected failure-path diagnostics captured; failed tests display their logs.
Use `cargo test -q -- --nocapture` to display logs from passing tests as well.

Actual speedups must be measured in GitHub Actions after the runner image is
published. Expect cold builds when dependency recipes or upstream base images
change.
