# Cloudflare Access with One-Time PIN

When Pkgly runs behind a Cloudflare Access application, Cloudflare authenticates users and adds identity headers to the proxied request. For the One-Time PIN IdP:

- `CF-Access-Authenticated-User-Email` contains the user’s verified email address.
- `CF-Access-Authenticated-User-Name` (if present) contains a friendly display name.
- Every authenticated request also carries a signed `Cf-Access-Jwt-Assertion` header that Cloudflare validates before forwarding to your origin. Pkgly now re-validates that signature against Cloudflare’s JWKS so the token cannot be spoofed.

Configure Pkgly to validate the Cloudflare Access token via JWKS:

```toml
[security]

  [security.sso]
  enabled = true
  login_path = "/api/user/sso/login"
  login_button_text = "Sign in with Cloudflare"
  provider_login_url = "https://app.pkgly.dev/cdn-cgi/access/login"
  provider_redirect_param = "redirect_url"
  auto_create_users = true

  [[security.sso.providers]]
  name = "cloudflare"
  issuer = "https://<team>.cloudflareaccess.com"
  audience = "<your-aud-tag>"
  jwks_url = "https://<team>.cloudflareaccess.com/cdn-cgi/access/certs"
  token_source = { kind = "header", name = "Cf-Access-Jwt-Assertion" }
  email_claim = "email"
  display_name_claim = "name"
  role_claims = ["roles"]
```

Protect the Pkgly origin with your Access policy. At `/api/user/sso/login`, Pkgly validates the signed assertion using the configured issuer, audience, and public keys. For cookie-based tokens, claim overrides, and reverse proxy requirements, see [Proxy SSO settings](./proxy-sso.md).
