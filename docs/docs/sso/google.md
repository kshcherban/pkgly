# Google sign-in

Use Pkgly's built-in Google provider for direct sign-in with Google Workspace or personal Google accounts. To test the setup, choose a regular, active Pkgly user whose stored email matches the Google account. Keep your administrator session open while you test.

## 1. Choose the callback URL

Append `/api/user/oauth2/callback` to the public address users visit in their browsers. For a Pkgly instance at `https://packages.example.com`, the callback is:

```text
https://packages.example.com/api/user/oauth2/callback
```

Substitute your actual hostname. Google requires an exact match, including the scheme, port, path, and trailing slash. Production callback URLs require HTTPS. Local development can use HTTP on `localhost`. [Google redirect URI rules](https://developers.google.com/identity/protocols/oauth2/web-server#uri-validation)

## 2. Configure the Google sign-in screen

1. Select or create a project in [Google Cloud Console](https://console.cloud.google.com/auth/overview).
2. Open **Google Auth Platform → Branding**. If prompted, select **Get started**. Enter an app name such as `Pkgly`, a user support email, and a developer contact email.
3. Under **Audience**, choose **Internal** for users in your Google Workspace organization or **External** for personal Gmail accounts and users in other organizations.
4. For an external app in testing, add the Google account you will use under **Audience → Test users → Add users**. [Google consent screen setup](https://developers.google.com/workspace/guides/configure-oauth-consent)

## 3. Create a Google OAuth client

1. Open **Google Auth Platform → Clients → Create client**.
2. Select **Web application** and name the client `Pkgly`.
3. Under **Authorized redirect URIs**, select **Add URI** and paste the full callback URL from step 1. Leave **Authorized JavaScript origins** empty for this server-side flow.
4. Select **Create** and copy the **Client ID** and **Client secret** for Pkgly. [Google web client setup](https://developers.google.com/workspace/guides/create-credentials#web_application)

## 4. Enable Google in Pkgly

Sign in as a Pkgly administrator. Open **Admin → System → Single Sign On** (`/admin/system/sso`), scroll to **OAuth2 Providers**, and enter these settings:

| Field | Value |
| --- | --- |
| Enable OAuth2 | On |
| OAuth2 login endpoint | `/api/user/oauth2/login` |
| OAuth2 callback endpoint | `/api/user/oauth2/callback` |
| Redirect base URL | Your public Pkgly address, for example `https://packages.example.com` |
| Auto-create users | Off for this test with an existing user |
| Google | On |
| Client ID and Client secret | The credentials from step 3 |
| Scopes | `openid profile email` |
| Redirect path override | Leave blank |

Pkgly appends the callback path to the redirect base URL.

## 5. Grant the test user access

1. In a separate tab, open **Admin → Users** and confirm the test account is active and its stored email matches the verified Google email. Create the local account if needed.
2. Return to the OAuth2 form. In **Casbin policy**, append a grant to the existing policy. Replace the example address with the test user's stored email:

   ```text
   g, alice@example.com, readonly
   ```

3. Save the **OAuth2 Providers** configuration. Changes take effect immediately.

The `readonly` grant is for a regular test user. Pkgly synchronizes privilege flags at login. For administrator grants, automatic provisioning, or existing identity links, see [OAuth accounts and roles](./oauth-accounts.md).

## 6. Test sign-in

Open `/login` in a private browser window, select **Sign in with Google**, and choose the test account. Google redirects you to Pkgly, where you should be signed in as the expected local user. Pkgly creates the identity link automatically on this first successful verified-email match.

| Symptom | What to check |
| --- | --- |
| Google shows `redirect_uri_mismatch` | Compare the registered URI with the public redirect base URL plus `/api/user/oauth2/callback`. |
| Google says the app is unavailable to this user | Check **Audience** and the external app's **Test users** list. |
| Pkgly returns `no_roles` | Check the stored local email in the Casbin grant and save the OAuth2 configuration. |
| Pkgly returns `no_account` | With auto-creation off, confirm the local test account exists and its email matches Google's verified email. |
