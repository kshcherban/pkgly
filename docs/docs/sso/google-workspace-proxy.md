# Google Workspace via OAuth2 Proxy

Use this setup when oauth2-proxy authenticates users before forwarding requests to Pkgly. For the built-in **Sign in with Google** button, follow [Google sign-in](./google.md).

Configure the proxy to forward the Google ID token to Pkgly. Enable **Single Sign On** in Pkgly and add this provider to its [proxy SSO settings](./proxy-sso.md), using the Google client ID registered for the proxy:

```toml
[[security.sso.providers]]
name = "google-workspace"
issuer = "https://accounts.google.com"
audience = "<proxy-google-client-id>"
token_source = { kind = "header", name = "Authorization", prefix = "Bearer " }
```

When fronting Pkgly with an OAuth2 reverse proxy (such as [oauth2-proxy](https://oauth2-proxy.github.io/oauth2-proxy/)) that uses Google Workspace as the identity provider, configure the proxy to include headers containing the user’s email and name:

```yaml
# oauth2-proxy excerpt
upstreams:
  - https://pkgly:6742

providers:
  - id: google-workspace
    provider: google
    clientID: ${GOOGLE_CLIENT_ID}
    clientSecret: ${GOOGLE_CLIENT_SECRET}
    scope: "openid email profile"
    google:
      adminEmail: admin@example.com
      group: pkgly-users@example.com

setAuthorizationHeader: true
passAccessToken: true
passAuthorization: true
passUserHeaders: true
setXAuthRequest: true
```

## Docker Compose example

Below is a minimal docker-compose setup that runs Pkgly behind oauth2-proxy and routes traffic through a single Nginx reverse proxy. OAuth2 proxy handles Google Workspace authentication and forwards identity headers to Pkgly.

```yaml
services:
  pkgly:
    image: pkgly-pkgly:latest
    env_file: .env
    volumes:
      - pkgly_data:/data
    networks: [pkgly_net]

  oauth2_proxy:
    image: quay.io/oauth2-proxy/oauth2-proxy:v7.7.1
    command:
      - --http-address=0.0.0.0:4180
      - --upstream=http://pkgly:6742
      - --cookie-secret=${OAUTH2_PROXY_COOKIE_SECRET}
      - --cookie-secure=true
      - --cookie-domain=example.com
      - --cookie-refresh=24h
      - --cookie-expire=168h
      - --reverse-proxy=true
      - --pass-access-token=true
      - --pass-authorization-header=true
      - --set-authorization-header=true
      - --set-xauthrequest=true
      - --skip-provider-button=true
      - --provider=google
      - --client-id=${GOOGLE_CLIENT_ID}
      - --client-secret=${GOOGLE_CLIENT_SECRET}
      - --redirect-url=https://login.example.com/oauth2/callback
      - --email-domain=example.com
      - --scope=openid email profile
      - --oidc-extra-audience=https://www.googleapis.com/auth/userinfo.email
    environment:
      OAUTH2_PROXY_COOKIE_SECRET: ${OAUTH2_PROXY_COOKIE_SECRET}
    networks: [pkgly_net]

  nginx:
    image: nginx:stable
    depends_on:
      - oauth2_proxy
    volumes:
      - ./nginx.conf:/etc/nginx/conf.d/default.conf:ro
    ports:
      - 80:80
      - 443:443
    networks: [pkgly_net]

networks:
  pkgly_net:
    driver: bridge

volumes:
  pkgly_data:
```

Example `nginx.conf` forwarding public traffic through oauth2-proxy:

```nginx
server {
  listen 80;
  server_name login.example.com;

  location / {
    proxy_pass http://oauth2_proxy:4180;
    proxy_set_header Host $host;
    proxy_set_header X-Real-IP $remote_addr;
    proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
    proxy_set_header X-Forwarded-Proto $scheme;
  }
}

server {
  listen 80;
  server_name pkgly.example.com;

  location / {
    proxy_pass http://oauth2_proxy:4180;
    proxy_set_header Host $host;
    proxy_set_header X-Real-IP $remote_addr;
    proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
    proxy_set_header X-Forwarded-Proto $scheme;
  }
}
```
