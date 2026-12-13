# Single sign-on

Choose the guide for the service that handles sign-in. Pkgly creates a local session after authentication.

## OAuth2 providers {#oauth2-oidc-login-google-microsoft}

Use **Admin → System → Single Sign On → OAuth2 Providers** when Pkgly sends users to the identity provider and handles the callback.

| Guide | What it covers |
| --- | --- |
| <span id="google-cloud-console-setup"></span>[Google](./google.md) | Create a Google web client, grant a test user access, and verify sign-in. |
| <span id="microsoft-entra-id-setup"></span>[Microsoft Entra ID](./microsoft.md) | Register the application, check issuer compatibility, and map groups or app roles. |
| [JumpCloud](./generic-oidc.md#jumpcloud) | Enter the client credentials of a JumpCloud OIDC application and map its groups. |
| [Custom OpenID Connect](./generic-oidc.md) | Configure an OIDC issuer, client credentials, endpoints, and role mappings. |
| <span id="linking-oauth-identities-to-local-accounts"></span>[OAuth accounts and roles](./oauth-accounts.md) | Match accounts, manage identity links in PostgreSQL, and configure Casbin grants. |

## Upstream authentication proxies

Use the **Single Sign On** card when a proxy authenticates the user and forwards a signed token to Pkgly.

| Guide | What it covers |
| --- | --- |
| <span id="example-cloudflare-one-one-time-pin"></span>[Cloudflare Access](./cloudflare.md) | Validate the assertion for a Cloudflare One-Time PIN application. |
| <span id="example-google-workspace-via-oauth2-proxy"></span>[Google Workspace via OAuth2 Proxy](./google-workspace-proxy.md) | Forward the Google ID token through oauth2-proxy and Nginx. |
| <span id="configuration"></span>[Proxy SSO settings](./proxy-sso.md) | Configure token sources, signing keys, claim mapping, and reverse proxy headers. |
