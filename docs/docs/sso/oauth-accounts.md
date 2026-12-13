# OAuth accounts and roles

These rules apply to the built-in [Google](./google.md), [Microsoft Entra ID](./microsoft.md), and [custom OIDC](./generic-oidc.md) providers. Pkgly exchanges the authorization code using PKCE, validates the ID token, checks the local account and its roles, and issues a Pkgly session.

## Linking OAuth identities to local accounts

On the first sign-in, Pkgly matches the provider's verified email to the local account and records the exact issuer (`iss`) and subject (`sub`). If automatic provisioning is enabled, an unmatched verified email can create a new account. Pkgly uses the preferred username, email, or subject (in that order) to generate the local username and adds a suffix if it is taken. The display name comes from `name`, `given_name`, or email, with the generated username before any collision suffix as a fallback. Subsequent sign-ins use the stored identity link, including after the provider changes or omits the email.

**When upgrading an existing deployment**

- Users who previously matched by username need a verified email match on their next OAuth sign-in or an explicit link.
- Check Casbin `g` rules keyed by provider email. If that email differs from the local account's stored email, change the OAuth grant to use the local email (or local username for an account without email). A user relying solely on the old key will receive `no_roles`.

### Inspect, create, and remove links in PostgreSQL

Use the exact issuer accepted by the built-in verifier. Google uses `https://accounts.google.com` and Microsoft uses `https://login.microsoftonline.com/common/v2.0`. For a custom provider, use its configured issuer. Verify the local user ID and the provider-issued `sub` for this OAuth client before creating or correcting a link. The queries below take bound parameters in the order issuer (`$1`), subject (`$2`), and local user ID (`$3`).

To inspect both sides of a proposed link, including after an `identity_conflict` denial, run:

```sql
SELECT i.issuer, i.subject, i.user_id, u.username
FROM oauth_identities AS i
JOIN users AS u ON u.id = i.user_id
WHERE i.issuer = $1 AND (i.subject = $2 OR i.user_id = $3);
```

Each subject can link to one user per issuer, and each user can link to one subject per issuer. To pre-link a verified identity, including when the provider omits `email_verified: true`, run:

```sql
INSERT INTO oauth_identities (issuer, subject, user_id)
VALUES ($1, $2, $3);
```

To unlink, use the three values from the inspected row:

```sql
DELETE FROM oauth_identities
WHERE issuer = $1 AND subject = $2 AND user_id = $3
RETURNING issuer, subject, user_id;
```

To correct a stale link, remove the confirmed stale row and insert the verified replacement in one transaction. Check the returned row before committing. Unlinking affects future identity lookup. Existing sessions keep their normal lifetime, and a later verified-email sign-in can link the account again.

## Mapping provider roles to Casbin policies

Configure grants in **Admin → System → Single Sign On → OAuth2 Providers**. The **Casbin model** editor accepts INI and the **Casbin policy** editor accepts CSV. Saving updates the database and reloads the policy immediately.

- To grant a local account a role, add a grouping rule to the existing policy, such as `g, alice@example.com, readonly`. The OAuth subject is the local account's stored email, or its username if the account has no email.
- To grant a role through an identity provider, use **Group to role mappings**. Select the provider, enter the exact group ID or role from the ID token, and select the corresponding Pkgly roles. For example, an Entra app role named `Employee.ReadWrite.All` could map to `read/write`. The role suggestions come from the current Casbin policy.
- Pkgly reads the token's `roles` and `groups` claims. For a Google token with neither, a verified email supplies the mapping value `group:<email>`. Workspace directory group membership requires a separate integration.
- When a token maps to Pkgly roles, the callback synchronizes OAuth-owned permission flags. When it has no mapping, the callback checks the account's existing grants. With Casbin enabled, an account with neither receives `no_roles`.
- Header-based SSO uses the same Casbin engine and applies its role claims under the local username. Deployments using both flows should account for both subject keys in their policy.

### Group and role claim formats {#group-and-role-claim-formats}

Providers disagree on how they encode `groups` and `roles`, so Pkgly reads both claims tolerantly.
A claim in an unexpected shape never fails the login; at worst it contributes no roles.

| Claim value | Result |
| --- | --- |
| Missing or `null` | No values. |
| List of strings, `["a", "b"]` | The strings, trimmed. Empty and non-string elements (numbers, booleans, objects, `null`, nested lists) are dropped. Elements are never split on commas, so `"CN=ops,OU=teams"` stays one value. |
| Single string, `"engineering-all"` | One value. |
| String holding a JSON array, `"[\"a\",\"b\"]"` | Parsed as that array, then treated like a list. JumpCloud sends this for a constant attribute. |
| Comma-separated string, `"a, b,c"` | One trimmed name by default. With `split_scalar_claims_on_comma = true`, split on commas, trim each entry and discard empty entries. Whitespace is not a separator, so `"Engineering Team"` is one value. |
| Empty or blank string, `""` | No values. |
| Any other type (number, boolean, object) | Ignored with a warning in the server log. |

A string that starts with `[` but is not valid JSON, such as `"[a,b"`, stays one trimmed literal even when splitting is enabled. Enable splitting only when the provider guarantees commas are separators. Otherwise a fragment of a name could match a privileged role mapping.
Pkgly merges `roles` and `groups`, removes duplicates, and then applies your group-to-role mappings.
The log records the claim name and the kind of value that was ignored, never the value itself.

