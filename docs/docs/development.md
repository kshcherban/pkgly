# Development

## Build from source

Use the Rust toolchain specified in `rust-toolchain.toml` and the Node.js version in `site/.node-version`. On Linux, install `pkg-config` and the OpenSSL development headers (`libssl-dev` on Debian or Ubuntu, `openssl-devel` on Fedora or RHEL).

Run these commands from the repository root to build the server with the web UI embedded.

```bash
npm --prefix site ci
npm --prefix site run build
cargo build --release --features frontend
```

The server binary is `target/release/pkgly`. See [Installation and Configuration](./sysAdmin/index.md) for PostgreSQL and server setup.

## Run the development stack

With Docker and Docker Compose available, run `./dev.sh` from the repository root after installing the frontend dependencies. On macOS, the script uses Zig and `cargo-zigbuild` to build for `aarch64-unknown-linux-gnu`.

The app is available at `http://localhost:8000` and the API documentation at `http://localhost:8000/api/docs`. Use `./dev.sh -b` to reuse the frontend assets after changing only the backend.

## Local HTTPS on macOS

For a single development host, a self-signed certificate trusted by your login account is enough. If you already have a trusted local CA, use it to issue a certificate for `localhost` instead. See [Let's Encrypt's localhost guidance](https://letsencrypt.org/docs/certificates-for-localhost/).

From the repository root, generate a certificate and an unencrypted PKCS#8 key **only if you don't already have them**. These paths are ignored by Git and mounted read-only into the container. Keep the key private.

```bash
(
  umask 077
  openssl req -x509 -newkey rsa:2048 -nodes -days 90 -sha256 \
    -subj '/CN=localhost' -addext 'subjectAltName=DNS:localhost' \
    -addext 'extendedKeyUsage=serverAuth' \
    -keyout docker/localhost.key -out docker/localhost.crt
)
```

For the self-signed certificate above, grant SSL trust to the current user. Omit `-d` to avoid changing administrator trust settings. Only trust a certificate you generated yourself.

```bash
security add-trusted-cert -r trustRoot -p ssl \
  -k "$HOME/Library/Keychains/login.keychain-db" docker/localhost.crt
```

Start the stack and verify HTTPS from the machine running the client:

```bash
./dev.sh --ssl
curl -fsS -o /dev/null https://localhost:8000/
```

The app is then available at `https://localhost:8000` and the API documentation at `https://localhost:8000/api/docs`. Use `localhost` because the certificate's subject alternative name covers only that name. Clients running inside containers need their own trust configuration. Without `--ssl`, the stack continues to serve HTTP on port 8000.

To remove the user trust setting, run `security remove-trusted-cert docker/localhost.crt` before replacing or discarding the certificate.

## Terraform integration tests

Run `./tests/run_integration_tests.sh terraform` with the integration images built. The suite generates a one-day certificate inside Docker and starts Pkgly with native TLS at `https://providers.test` on the test network. The runner trusts that certificate for this suite only. No host Keychain changes are needed.

The suite checks that login requests reach authentication over native HTTPS. It repeats the mirror installation with upstream DNS blocked, checks the lock file and restores the shared HTTP endpoint for subsequent suites.

## Ansible integration tests

Run `./tests/run_integration_tests.sh ansible` with the integration images built. The runner installs real `ansible-core` 2.18 and 2.22 clients in `/opt/ansible-2.18` and `/opt/ansible-2.22` and exercises hosted collection publishing/polling/install with dependencies, hosted role upload/install, proxy collection and role installs from a hosted Pkgly upstream (including an empty first upstream route and paginated role search), real public Galaxy collection/role installs including GitHub codeload redirects, page-two collection installs with both clients, and S3 hosted overwrite preservation of an already indexed proxy cache. Cache files are verified under `/pkgly-storage/<storage>/<repository-id>/ansible-proxy-cache/`; hosted overwrite revisions are stored under the project's `revisions/` directory until commit succeeds.

## Tracing and logging

The development stack enables OpenTelemetry tracing and sends traces to Jaeger. Open `http://localhost:16686` and select the `pkgly` service to inspect requests.

View application logs with the development Compose configuration.

```bash
docker compose -f docker-compose.yml -f docker-compose.dev.yml logs pkgly
```

Set the default and per-target log levels under `[log.levels]` and `[log.levels.others]` in the server configuration. The development stack uses `docker/config.dev.toml`. To export logs via OpenTelemetry, set `enabled = true` and `logs = true` in the `[opentelemetry]` section and configure the collector endpoint.

When instrumenting Axum handlers, skip application state, authentication objects, and request bodies in `#[instrument]`. Record small identifiers such as repository or user IDs as explicit span fields.
