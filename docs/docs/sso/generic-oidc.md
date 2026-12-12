# Generic OIDC login

Pkgly supports configurable OpenID Connect (OIDC) providers beside Google and Microsoft.
OIDC uses OAuth2 for authorization and adds a signed ID token for authentication.
The admin page groups these providers under **OAuth2 Providers → Custom OIDC providers**.
The separate **Single Sign-On → OIDC / JWT Providers (JWKS)** section validates tokens supplied through headers or cookies.
Pkgly handles the authorization-code flow, PKCE, nonce validation, and local session creation.
Provider configuration supplies the issuer, credentials, endpoints, scopes, and login label. Custom providers share the same implementation.
JumpCloud is built in and listed beside Google and Microsoft Entra ID; see [JumpCloud](#jumpcloud).

## Configure a provider

Use **Administration → System → OAuth2 Providers → Custom OIDC providers**.
Select the orange **Add provider** button above the provider cards.
Each card has a red **Remove provider** button with a delete icon at the bottom right.
Use the **Client authentication** dropdown to choose HTTP Basic or request-body credentials.
The dropdown has a floating label and matches the adjacent text fields.
Supply a stable provider ID, login label, issuer URL, client ID, and client secret.
Enter **Trusted audiences** when the provider adds audiences beside the client ID, such as project or application IDs.
Enter all three endpoint URLs, or select **Fetch endpoints from issuer** to fill them in.
Review the URLs before you save.
Register the Pkgly callback URI with your identity provider: `https://packages.example.com/api/user/oauth2/callback`.
Enable OAuth2 and the provider, then save the settings. Changes apply without a restart.

The same configuration can come from the configuration file:

```toml
[security.oauth2]
enabled = true
redirect_base_url = "https://packages.example.com"
auto_create_users = false

[[security.oauth2.generic_providers]]
id = "company-sso"
display_name = "Company sign-in"
enabled = true
issuer = "https://identity.example.com/team"
client_id = "pkgly"
client_secret = "<supply securely>"
# Extra audiences emitted beside the client ID in ID tokens, such as a Zitadel project ID.
trusted_audiences = ["<extra-audience>"]
scopes = ["openid", "profile", "email"]
token_endpoint_auth_method = "client_secret_basic"
id_token_signing_alg = "RS256"

[security.oauth2.generic_providers.endpoints]
authorization_url = "https://identity.example.com/authorize"
token_url = "https://identity.example.com/token"
jwks_url = "https://identity.example.com/keys"
```

The OAuth2 settings API at `/api/security/oauth2` uses `generic_providers` in its request and response.
Google and Microsoft use the separate `google` and `microsoft` fields.
The configuration file uses the `security.oauth2.generic_providers` table shown above.

Database settings saved through the admin API take priority over file settings at startup.
Keep secrets outside source control. Admin responses return `client_secret_configured`, without the secret.
A blank secret field retains the existing secret when the token URL, issuer, and client ID stay the same.
If any of these values change, re-enter the secret before you save. You can use the same secret if it still applies.
An omitted or null secret in an API request follows the same rule.
An explicit empty secret is invalid. Changing the provider ID creates a new provider and requires new credentials.

IDs accept lowercase letters, digits, hyphens, and underscores, with a maximum of 64 characters.
IDs must be unique, including disabled providers. Google, Microsoft, and existing Microsoft aliases are reserved.
The login label can change without changing the ID. Login buttons use configuration order after the built-in providers.
Use the provider ID in group-to-role mappings.
By default, a scalar `groups` or `roles` claim such as `Finance, Europe` names one membership, just like `["Finance, Europe"]`.
Splitting that name could grant administrator access through a mapping for `Finance`.
Only enable **Split scalar groups and roles on commas** (`split_scalar_claims_on_comma = true`) if the provider guarantees comma-delimited values and neither group nor role names can contain commas.
This setting defaults to `false` for each provider, including existing configurations. Arrays and JSON-array strings keep each element intact.
See [Group and role claim formats](./oauth-accounts.md#group-and-role-claim-formats).
Select **Add mapping** above the mapping cards. Each card has its own **Remove** button.
Disabled providers retain their configuration. You can disable all custom providers and keep password login available.
Removing a custom provider also removes its role mappings in the editor. The API rejects mappings for unknown custom provider IDs.

## JumpCloud {#jumpcloud}

JumpCloud has its own card beside Google and Microsoft Entra ID under **OAuth2 Providers**, a **JumpCloud** login button, and a **JumpCloud** entry in the group-mapping provider list.
Create a Custom OIDC application in JumpCloud with the Pkgly callback URI and the Authorization Code grant, then enter its client ID and secret.
Pkgly fixes the issuer (`https://oauth.id.jumpcloud.com/`, including the trailing slash) and endpoints, so no discovery request is needed.
The JumpCloud preset also leaves comma splitting off. If your JumpCloud groups attribute sends comma-separated names, verify the naming restriction above and enable the setting on the JumpCloud card.
Scopes default to `openid profile email`. JumpCloud lists no `groups` scope, so enable the groups attribute in the application's attribute mapping instead.
Set **Client authentication** to match the JumpCloud application. Pkgly defaults to HTTP Basic (`client_secret_basic`).
Menu names follow the JumpCloud console at the time of writing and may differ in your tenant.

```toml
[security.oauth2.jumpcloud]
split_scalar_claims_on_comma = false
client_id = "<client id>"
client_secret = "<supply securely>"
scopes = ["openid", "profile", "email"]
token_endpoint_auth_method = "client_secret_basic"   # or "client_secret_post"
# redirect_path = "/api/user/oauth2/callback"

[[security.oauth2.group_role_mappings]]
provider = "jumpcloud"
group = "engineering-all"
roles = ["viewer"]
```

The `/api/security/oauth2` API uses a `jumpcloud` object with the same fields, like `google` and `microsoft`. Responses report `client_secret_configured` instead of the secret.
JumpCloud sign-in runs on the generic OIDC implementation described below under the provider ID `jumpcloud`, so it gets nonce validation and the same account rules.

**Existing custom providers with the ID `jumpcloud` keep working unchanged.**
Pkgly does not allow the built-in JumpCloud provider and a custom provider with the ID `jumpcloud` together, because they would share one ID.
While the custom provider exists, the admin page disables the built-in card, and the API rejects a request that enables both.

**Before switching, record each group and its assigned roles.** Removing the custom provider in the admin UI deletes its group mappings.
Remove the custom provider, enable the **JumpCloud** card, and enter the same client ID and secret.
Under **Group to role mappings**, select **JumpCloud** and re-create each mapping before saving.

## Supported provider options

This release supports confidential clients with `client_secret_basic` or `client_secret_post` and RS256 ID tokens.
Scopes must include `openid`. Public clients, encrypted ID tokens, UserInfo, and custom identity claim names are unsupported.
Configure providers to return the required standard identity claims in the ID token.

An enabled provider requires an authorization URL, a token URL, and a signing key URL.
These correspond to the provider metadata fields `authorization_endpoint`, `token_endpoint`, and `jwks_uri`.
The URLs can use different paths or hosts. Check the provider's documentation before you save URLs on a different host.

**Fetch endpoints from issuer** requires an administrator session. Pkgly sends a metadata request to
the configured issuer and checks that the response declares the exact same issuer URL.
The request sends no client credentials. Pkgly fills the form, and **Save** applies the settings.
If the fetch fails, you can enter the three URLs manually. The current saved settings stay in effect.

Sign-in uses the saved endpoints. If the provider changes its URLs, fetch them again or enter the new values and save.
Pkgly fetches the current signing keys from the saved URL at each callback. Later requests use the Pkgly session.

Issuer and endpoint URLs require HTTPS without embedded credentials or fragments.
The issuer cannot contain a query string. Private destinations require explicit exceptions in `security.egress`.
Metadata and token requests have a ten-second timeout. Signing-key requests have a five-second timeout.
These requests reject redirects.

## Login checks and account matching

Generic callbacks validate the signature, exact issuer, client audience, expiry, subject, issue time, and saved nonce.
Only the registered RS256 algorithm is accepted. The audience can be a string or an array containing the client ID.
A present `azp` must equal the client ID. Clock tolerance is 30 seconds.

Some providers, including Zitadel, add audiences such as a project ID or another application's client ID to the ID token.
Pkgly accepts those tokens only when the provider's **Trusted audiences** list contains every extra audience.
The list is optional and empty by default, so providers that emit only the client ID need no change.
For a multi-audience token, Pkgly requires the client ID, at least one explicitly trusted extra audience,
an exact match for every extra audience, and an `azp` claim equal to the client ID.
The list is saved with the provider configuration and returned by `GET /api/security/oauth2`
as `trusted_audiences`; send an explicit empty array to clear it.
Each entry is stored exactly as entered, including spaces and commas, so an audience such as
`https://sso.example.com/a,b` stays a single value.
The admin form edits one entry per input; an empty input is not saved, and blank entries are rejected.
When the list is empty it is omitted from the stored configuration, so existing login state stays valid.

Zitadel deployments must list the project ID of the Pkgly application and any other audience IDs
Zitadel emits for that client. Inspect an ID token for the deployment or use Zitadel's
token introspection to find them. Start a new login after changing the list, because provider changes
reject pending logins.
Enable **User Info inside ID Token** on the Zitadel application so the ID token carries `email`,
`email_verified`, and the profile claims Pkgly needs; without it Zitadel omits them and Pkgly
denies the login as an unverified email.
Login state is valid for five minutes. Pkgly deletes the row atomically before exchanging the authorization code.
When Pkgly saves a new OAuth login attempt, it also deletes unused rows older than 15 minutes.
Relevant provider or callback changes reject pending logins. Start a new login after changing configuration.

Custom providers use the same [OAuth account linking and role rules](./oauth-accounts.md) as the built-in providers. First sign-in requires a verified email match, authorized provisioning, or an explicit link. Returning users are identified by issuer and subject.

When OAuth role enforcement is enabled, Pkgly uses the current provider's mapped roles.
If no roles match, Pkgly checks the explicit Casbin grants.
At the next OAuth callback, Pkgly removes elevated flags it previously granted through OAuth if no role still grants them.
Pkgly preserves flags set by a local permission update. Flags from before this migration have no recorded source. If no explicit or mapped OAuth roles remain, the callback denies sign-in.

## Environment example: Authelia

Authelia is one possible configured provider. Pkgly contains no Authelia-specific product behavior.
Register a confidential client in Authelia with the Pkgly callback URI, chosen authentication method, RS256, and PKCE S256.
Configure Pkgly with that issuer and matching client credentials.

Authelia can return profile and email claims through UserInfo. This release requires them in the ID token.
Assign an ID-token claim policy to the Pkgly client:

```yaml
identity_providers:
  oidc:
    claims_policies:
      pkgly:
        id_token: ['preferred_username', 'email', 'email_verified', 'name']
    clients:
      - client_id: 'pkgly'
        claims_policy: 'pkgly'
        scopes: ['openid', 'profile', 'email']
        # Complete the client credentials, callback, and authentication settings.
```

For group mapping, request `groups` and add it to the ID-token policy.
Check compatibility against your deployed version and inspect claim names and types during login QA without saving raw tokens.
See [Authelia claim policies](https://www.authelia.com/integration/openid-connect/openid-connect-1.0-claims/).
