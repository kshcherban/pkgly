# Pkgly Architecture Overview

Pkgly is split into a Rust back end (multi-crate workspace) and a Vue/Vite front end.

At runtime, Pkgly is a three-part system:
- **Rust application**: serves both the JSON API (`/api/**`) and protocol-specific repository endpoints (for example Docker Registry under `/v2/**`).
- **Postgres**: stores users/auth, repository configuration, and the **package catalog** used for search and package listings.
- **Storage backend**: holds artifact blobs (local filesystem or S3).

## Crate Layout
- `pkgly/`: main server binary (Axum) and CLI. Hosts HTTP server, repository dispatch, authentication, OpenAPI, metrics, search, and background tasks.
- `crates/core`: shared domain types (database entities, repository metadata, project models, security utilities).
- `crates/storage`: abstraction over storage backends (local filesystem, S3). Provides `DynStorage` trait object used by repositories.
- `crates/macros`: derives like `DynRepositoryHandler`.
- `crates/nr-api`: Rust client library for interacting with a Pkgly instance over HTTP.

## Repository Abstractions
- `Repository` trait: defines HTTP handling (`handle_get`, `handle_put`, etc.), metadata (id, visibility, configs).
- `RepositoryType`: factory interface handling descriptor metadata, config validation, repository instantiation from DB.
- Dynamic dispatch via `DynRepository` enum produced by `DynRepositoryHandler` macro.
- Config descriptors (implementing `RepositoryConfigType`) supply schemars schemas, validation, defaults; registered in `REPOSITORY_CONFIG_TYPES`.

## Repository Implementations
- Maven (`maven`): hosted + proxy.
- NPM (`npm`): hosted + proxy + virtual registry; implements the npm publish and login flows.
- Cargo (`cargo`): hosted registry with sparse index support (publish API, index files, crate downloads).
- Python (`python`): hosted + proxy (pip/simple endpoints and cached upstream artifacts).
- PHP Composer (`php`): hosted + proxy (Composer V2 metadata and dist serving).
- RubyGems (`ruby`): hosted + proxy (Compact Index endpoints, `.gem` downloads, publish/yank in hosted mode).
- Docker (`docker`): hosted + proxy, including registry Bearer token auth support.
- Helm (`helm`): hosted chart repository support.
- Go (`go`): hosted + proxy, including module proxy endpoints.
- Debian (`deb`): package repository endpoints and catalog integration.
- NuGet (`nuget`): hosted + proxy + virtual, including V3 service index, flat-container downloads, registration documents, hosted publish, and virtual publish forwarding to a hosted member.

## HTTP Flow
- `repository_router` in `repo_http.rs`: resolves storage/repo by path, constructs `RepositoryRequest` (HTTP parts, body, parsed `StoragePath`, authentication).
- Repository-specific handler invoked via matching HTTP method.
- `RepoResponse` converts storage/file metadata or custom responses into Axum responses. Shared tracing instrumentation ties into `RepositoryRequestTracing`.

## Authentication
- Session cookies power the browser experience (`/api/user/login` manually verifies credentials and issues a 24h session).
- API tokens expose scoped automation access and authenticate via the `Authorization: Bearer <token>` header.
- Optional SSO support is exposed through `/api/user/sso/login`. When enabled (`SecuritySettings.sso`), Pkgly expects the upstream SSO proxy to forward identity headers (`X-Forwarded-User` by default) and can auto-provision users when `auto_create_users` is true and the identity provider asserts `email_verified: true` in the JWT. Administrators can update these settings at runtime via `/api/security/sso` (exposed in the Admin UI) and the values persist in the `application_settings` table.
- Docker Registry clients use the standard Bearer token flow: any write request that reaches `/v2/**` without credentials is answered with a `WWW-Authenticate: Bearer …` challenge whose `realm` points at `/v2/token` and whose `scope` reflects the concrete repository path resolved for the request. The `/v2/token` handler (in `repository::docker::auth`) inspects the incoming authentication (session, password, or long-lived API token), validates the requested repository scopes, and mints a short-lived repository token (`NewRepositoryToken`). The token is hashed at rest, carries its allowed actions, and is returned to the Docker client as the Bearer token that must accompany the retried request.

## Data Persistence
- Postgres via `sqlx` and `nr_core::database::entities`.
- Repository configuration stored in `repository_configs`; retrieved through `DBRepositoryConfig`.
- **Package catalog** stored in `projects` + `project_versions` (includes `repository_id`, `path`, `version`, and JSON metadata in `extra`).
- Repository lookup/registration handled by `Pkgly` state with in-memory caches keyed by UUID and name pair.

## Catalog, Search, and Package Listings
Pkgly’s search and package listing flows are **database-backed** (no storage directory traversal in the hot path).

- Hosted repositories write catalog rows as part of publish/upload handlers.
- Proxy repositories write catalog rows when artifacts are cached/evicted (via `proxy_indexing` and the `DatabaseProxyIndexer` implementation).
- `/api/search/packages` and `/api/repository/<id>/packages` query the catalog; repositories that are present but not yet indexed are surfaced via `X-Pkgly-Warning`.

Operational and query details live in `docs/docs/knowledge/search.md`.

### npm registry metadata

npm handlers validate requests and use `DBNpmProjectMetadata` from `crates/core/src/database/entities/project/npm.rs` for persistence.
This API owns distribution tags, legacy version queries, and transactional deprecation updates.
The generic `DBProject` and `DBProjectVersion` APIs do not expose npm-specific operations.
Tag reads select a project by ID and load its JSONB map.
Tag writes merge or remove keys atomically within PostgreSQL.
Legacy packages infer `latest` from stable versions in upload order without loading version manifests.

The distribution-tag handlers check Read permission and token scope for protected tag reads.
Tag changes require Write permission and token scope.
These checks preserve existing metadata, version, and tarball read behavior.

The shared HTTP audit context identifies tag list/set/delete operations and deprecation updates before dispatch.
Handler spans skip request bodies and credentials.
npm retains the shared case-insensitive catalog paths and indexes.
Versions whose paths differ only by letter case cannot coexist.
The npm documentation records this compatibility difference from npmjs.

npm proxies store package and version metadata in separate cache paths under `metadata-v2`.
Both package documents and exact-version manifests advertise tarball URLs through the proxy.
Readers retain fallback access to both previous metadata cache layouts, including when the upstream is unavailable.

## Storage and Proxy Caching
- Artifact bytes live in the configured storage backend (local filesystem or S3).
- The S3 implementation includes disk caching and defensive behavior for production (for example retrying transient deletion failures and using adaptive buffering for large response bodies under memory pressure).
- Proxy repository behaviors are designed around caching being mandatory for correctness (search, retention, and policy enforcement rely on catalog/indexing).

## Observability
- Request-scoped tracing is wired through repository handling (`RepositoryRequestTracing`) and exported via OpenTelemetry.
- A separate audit stream is emitted at `info` level under the `pkgly::audit` target. It records successful and denied business actions rather than raw transport events, so operators can distinguish package downloads/uploads/deletes, CRUD on users/repositories/storages, security changes, and search/list activity from the lower-level `pkgly::access` request log.
- When running via the dev compose stack, traces are viewable in Jaeger (see `docker-compose.dev.yml` and the project dev workflow).

## Webhook Flow
- Package publish/delete producers resolve a logical package/version snapshot after a successful operation.
- Matching webhook subscriptions are stored in `webhooks`; each emitted job is snapshotted into `webhook_deliveries` with the resolved URL, headers, payload, and retry state.
- A background `WebhookService` in `Pkgly` wakes immediately on enqueue and also polls for retryable rows.
- The dispatcher claims rows with lease-based DB coordination, performs the outbound `POST`, and marks each delivery as delivered, rescheduled, or failed without blocking the original package request.

## Front End Integration
- Vue components under `site/`: repository type configs (`types/<repo>/`), helper views, admin panel integration.
- `site/src/types/repository.ts`: registry of repository types/config components used in UI when creating/managing repositories.

### Browse downloads and directory counts

Browse lists storage entries for the selected repository. Virtual repositories resolve requests through members and do not combine member storage trees. Both file clicks and **Download Selected** use `createBrowseFileRoute` to build registry URLs. Hosted npm tarballs use `name/-/file.tgz` (including the scope when present), Cargo archives use `api/v1/crates/name/version/download`, and Go proxy requests omit the `go-proxy-cache/` prefix. Internal npm metadata cache files and legacy Go cache keys have no direct download action. Registry access checks are unchanged.

In HTTP and WebSocket directory entries, `number_of_files` is a number when measured, including zero for an empty local directory. S3 child prefixes return `null` because the parent listing does not include child counts. Browse leaves these details blank without making additional requests. The WebSocket `OpenedDirectory` total remains numeric.

## Build/Test Notes
- Rust workspace managed via Cargo; `cargo build` requires system `pkg-config` + OpenSSL headers (`libssl-dev`/`openssl-devel`).
- Maven models and XML parsing come from the pinned `maven-rs` fork with default features disabled. Pkgly does not enable its optional `editor` feature, so `edit-xml` is absent from Pkgly's dependency graph and lockfile.
- Front end built separately with Vite (not covered in this summary).
- Project helpers: `./dev.sh` for full rebuild/start, `./dev.sh -b` for backend rebuild, `npm --prefix site run build` for frontend build.
