# Proxy SSO settings

Configure `security.sso` when an upstream authentication proxy supplies a signed token in a header or cookie. For deployment examples, see [Cloudflare Access](./cloudflare.md) and [Google Workspace via OAuth2 Proxy](./google-workspace-proxy.md).

## Configuration

Set `security.sso` in your Pkgly TOML configuration or open **Admin → System → Single Sign On**. This example reads a signed assertion forwarded by Cloudflare.

```toml
[security.sso]
enabled = true
login_path = "/api/user/sso/login"
login_button_text = "Sign in with SSO"
provider_login_url = "https://example.com/login"   # optional
provider_redirect_param = "redirect"               # optional
auto_create_users = true
role_claims = ["roles", "role", "groups"]        # optional global role claim keys

  [[security.sso.providers]]
  name = "cloudflare"
  issuer = "https://<team>.cloudflareaccess.com"
  audience = "<your-aud-tag>"
  jwks_url = "https://<team>.cloudflareaccess.com/cdn-cgi/access/certs"
  token_source = { kind = "header", name = "Cf-Access-Jwt-Assertion" }
  subject_claim = "sub"                # optional, defaults to preferred_username/sub
  email_claim = "email"                # optional
  display_name_claim = "name"          # optional
  role_claims = ["roles", "role"]     # optional per-provider overrides
```

- Define one or more providers. Each token is verified against the provider’s JWKS using the `kid` in the header and checked for matching `iss`/`aud`.
- Pkgly reads tokens from the configured header or cookie and strips the configured header prefix.
- `role_claims` (global or per-provider) pull role values from string or string-array claims and apply them to Casbin under the local username.
- Enable `auto_create_users` to provision unmatched proxy users. When the token supplies an email, provisioning requires `email_verified: true`.

## Provider settings

- `name`: Friendly identifier for logs.
- `issuer`: Expected `iss` claim.
- `audience`: Expected `aud` claim (often the OAuth/OIDC client ID).
- `jwks_url`: JWKS endpoint. If omitted Pkgly will try `/.well-known/openid-configuration` discovery on the issuer.
- `token_source`: Where to read the token (`header` or `cookie`). For headers, set `prefix = "Bearer "` when the value includes the bearer scheme.
- `subject_claim` / `email_claim` / `display_name_claim`: Optional claim keys when a provider deviates from `preferred_username`, `email`, or `name`.

JWKS keys are cached for one hour and refreshed automatically when they expire or a new `kid` shows up. Pkgly supports **RSA**, **EC** (P-256/P-384/P-521), and **EdDSA** (Ed25519/Ed448) key types. If none of the configured providers yields a valid signed token, Pkgly denies the login.

### Runtime Configuration

Administrators can update these settings without restarting the server under **Admin → System → Single Sign-On**. Changes persist in the database and are visible immediately on the login screen.

## Login flow

When SSO is enabled, the login page shows a "Sign in with SSO" button above the traditional username/password form. Users bypass the password flow entirely once the SSO proxy authenticates them. The frontend app automatically handles redirect targets (e.g., deep links to browse or project views) when returning from `/api/user/sso/login`.

## Reverse proxy configuration

- Ensure the upstream SSO proxy terminates TLS and authenticates users **before** forwarding to Pkgly.
- Strip or overwrite the identity headers so untrusted clients cannot spoof them.
- Allow access to `/api/user/sso/login`, `/api/user/logout`, and the SPA assets.
