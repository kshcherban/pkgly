# Microsoft Entra ID sign-in

**Check issuer compatibility first.** Pkgly's built-in Microsoft verifier accepts the exact issuer `https://login.microsoftonline.com/common/v2.0`. Microsoft can issue a tenant-specific `iss` even when authentication starts at the `common` endpoint. Pkgly rejects those tokens before looking up an account. The tenant ID setting selects the authorization and token endpoints. Pre-linking a user in PostgreSQL cannot resolve an issuer mismatch. [Microsoft ID token claims](https://learn.microsoft.com/en-us/entra/identity-platform/id-token-claims-reference)

## Register the web application

1. In the Microsoft Entra admin center, open **Entra ID → App registrations → New registration**. Enter a name such as `Pkgly` and select the intended account audience.
2. Add a **Web** redirect URI with the public Pkgly hostname, for example `https://packages.example.com/api/user/oauth2/callback`.
3. Copy the **Application (client) ID**. Under **Certificates & secrets**, create a client secret and copy its **Value**.
4. For group-based grants, configure **Token configuration → Add groups claim** for the ID token. You can also use application roles emitted in the `roles` claim. [Microsoft group claim configuration](https://learn.microsoft.com/en-us/entra/identity-platform/optional-claims)

## Configure Pkgly

1. Open **Admin → System → Single Sign On → OAuth2 Providers**. Turn on **Enable OAuth2** and **Microsoft**.
2. Enter the client ID and secret. Set **Redirect base URL** to the public Pkgly address and keep the callback endpoint at `/api/user/oauth2/callback`. The default sign-in scopes are `openid profile email`.
3. For an existing user, make sure the provider can supply a verified matching email or pre-link the issuer and subject. Grant access through a Casbin policy entry for the local user or a **Group to role mapping** for Microsoft. [OAuth accounts and roles](./oauth-accounts.md)
4. Save and open `/login` in a private browser window. Select **Sign in with Microsoft**. For a compatible token and authorized account, Pkgly creates a session and redirects you back to the site.
