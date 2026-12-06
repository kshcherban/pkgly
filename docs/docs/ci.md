# CI build caching

PR integration checks use read-only access to published images and run the full
suite against the checked-out scripts and fixtures. Pushing another commit
cancels the superseded checks for that PR.

## Pkgly image

For changes confined to `charts/`, `docs/`, and `tests/`, CI pulls the
application image tagged with the exact PR base SHA and uses it as `pkgly:test`.
These directories are outside the application's build inputs. Update the
allowlist in `scripts/ci/base-image.sh` if the Dockerfile starts consuming them.

Any other changed path, unavailable base commit, or failed image pull falls
back to building the PR checkout. That build imports the upstream GHCR
`buildcache-amd64` and uses the same `CARGO_INCREMENTAL=0` setting as main.
Main exports the per-architecture caches. PRs only read them.

The cargo-chef dependency layer is exported with `mode=max`. BuildKit's mutable
cache mounts, including the final Rust compilation's target directories, are not
persisted by this exporter. A cache hit on the dependency layer avoids rebuilding
unchanged dependencies; it does not preserve all incremental compiler state.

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
Its tag is `test-runner-<git-tree-id>`, where the tree is the complete
`tests/docker/` build context. PRs compute the tag from their own checkout.
An unpublished context or failed pull triggers a local build of that checkout.

Changes to the context, the Python smoke fixture, or the publisher workflow
trigger publication. The weekly rebuild refreshes upstream packages under the
same tag after smoke checks pass. Maintainers can also run the publisher
manually on main.

The runner installs Java 21 and uses Debian's Docker and .NET package feeds.
Python packaging commands run through `/opt/python`, a virtual environment that
can access Debian's setuptools and wheel packages without modifying the managed
system Python environment.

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
