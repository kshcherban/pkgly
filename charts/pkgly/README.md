# Pkgly Helm Chart

This Helm chart deploys Pkgly, a universal artifact repository supporting Docker, Go, Maven, NPM, PHP, Python, and Helm packages.

## Features

- **Multi-protocol support**: HTTP, OCI, and native package manager protocols
- **Repository types**: Docker, Go proxy, Maven, NPM, PHP Composer, Python PyPI, Helm charts
- **Database**: Bundled PostgreSQL 18 or an external PostgreSQL server
- **Tracing**: OpenTelemetry export to an operator-managed collector
- **Storage**: Local filesystem (with PVC support)
- **Security**: Security contexts, resource limits, health checks
- **Ingress**: Nginx ingress support with large file upload handling

## Prerequisites

- Kubernetes 1.19+
- Helm 3.0+
- PV provisioner support in the infrastructure (for persistence)

## Installing the Chart

Install Pkgly and its bundled database in one release. The chart has no Helm dependencies or operator prerequisite.

```bash
helm install my-pkgly ./charts/pkgly --wait
```

## Uninstalling the Chart

```bash
helm uninstall my-pkgly
```

## Configuration

See `values.yaml` for configuration options. The following table shows the configurable parameters:

| Parameter | Description | Default |
|-----------|-------------|---------|
| `replicaCount` | Number of Pkgly replicas | `1` |
| `image.repository` | Container image repository | `ghcr.io/kshcherban/pkgly` |
| `image.tag` | Container image tag | `latest` |
| `service.type` | Kubernetes service type | `ClusterIP` |
| `service.port` | Service port | `6742` |
| `ingress.enabled` | Enable ingress | `false` |
| `postgresql.enabled` | Deploy bundled PostgreSQL | `true` |
| `postgresql.image.tag` | Docker Official PostgreSQL 18 image tag | `18-alpine` |
| `postgresql.auth.existingSecret` | Use a Secret with a `password` key for the bundled database | `""` |
| `postgresql.primary.persistence.size` | Bundled database storage size | `8Gi` |
| `opentelemetry.endpoint` | Operator-managed OTLP collector endpoint | `http://otel-collector.observability.svc:4317` |
| `persistence.enabled` | Enable persistent storage | `true` |
| `persistence.size` | Storage size | `10Gi` |
| `env` | Custom environment variables with secret support | `[]` |
| `externalDatabase.secretRef.enabled` | Use a Secret for the external database password | `false` |

### OpenTelemetry

Jaeger is not installed by this chart. Deploy an OpenTelemetry collector or Jaeger separately, then configure its OTLP endpoint:

```yaml
opentelemetry:
  enabled: true
  endpoint: "http://otel-collector.observability.svc:4317"
```

### Production Mode

For production deployment:

```yaml
replicaCount: 3
ingress:
  enabled: true
  hosts:
    - host: pkgly.example.com
      paths:
        - path: /
          pathType: Prefix
  tls:
    - secretName: pkgly-tls
      hosts:
        - pkgly.example.com
postgresql:
  auth:
    existingSecret: pkgly-db-secret
```

## Persistence

The chart uses a PersistentVolumeClaim for repository data, sessions, staging files, and extracted frontend assets. The PVC is created by default and uses the default storage class. Helm upgrades and pod restarts reuse the same claim.

The bundled PostgreSQL StatefulSet uses its own PersistentVolumeClaim and the default storage class. Set `postgresql.primary.persistence.storageClass` to choose a different class. Set `postgresql.primary.persistence.enabled=false` for disposable installs where PostgreSQL data can be lost when its pod is replaced.

The liveness probe calls `GET /health`. Pkgly exposes this endpoint after application startup and database initialization complete.

## Database

The chart deploys one PostgreSQL 18 instance by default. Set `postgresql.auth.existingSecret` to a Secret in the release namespace with a `password` key to supply a password for a fresh database. On an initialized volume, changing the Secret or value also requires changing the role password in PostgreSQL.

### External Database with Secret

Disable bundled PostgreSQL and provide connection fields. Use a Kubernetes Secret for the password:

```yaml
postgresql:
  enabled: false
externalDatabase:
  host: postgres.database.svc
  port: 5432
  user: pkgly
  database: pkgly
  secretRef:
    enabled: true
    name: database-secret
    passwordKey: password
```

Create the secret:

```bash
kubectl create secret generic database-secret \
  --from-literal=password="replace-me"
```

### External Database with Direct Password

For development environments:

```yaml
postgresql:
  enabled: false
externalDatabase:
  host: postgres.database.svc
  port: 5432
  user: pkgly
  password: pkgly
  database: pkgly
  secretRef:
    enabled: false
```

### Upgrading from the Bitnami subchart

Chart version 0.6.0 changes the bundled PostgreSQL image and volume layout. Before upgrading an installation that uses Bitnami, stop writes and take a logical PostgreSQL backup. Restore it into an external PostgreSQL instance, then upgrade Pkgly with `postgresql.enabled=false` and the external connection settings above. To keep a bundled database, install the chart as a separate release, restore the database into its PostgreSQL instance, and migrate Pkgly's application data before switching traffic. Keep the original database and volumes until you verify the restore. Avoid forcing a Helm upgrade over the Bitnami StatefulSet.

## Security Configuration

### Environment Variables with Secret References

The chart supports custom environment variables with Kubernetes secret references:

```yaml
env:
  - name: DATABASE_URL
    valueFrom:
      secretKeyRef:
        name: database-secret
        key: url
        optional: false
  - name: API_KEY
    valueFrom:
      secretKeyRef:
        name: api-secret
        key: api-key
  - name: LOG_LEVEL
    value: "info"
```

### Best Practices

1. **Never store passwords in values.yaml** - Use Kubernetes secrets instead
2. **Use secret references** for sensitive data like database URLs, API keys, and tokens
3. **Enable RBAC** - Restrict access to secrets containing sensitive data
4. **Use external managed databases** in production when possible
5. **Rotate secrets regularly** and update your deployments

## Accessing Pkgly

- **Web UI**: `http://<service-name>.<namespace>.svc.cluster.local:6742`
- **API**: Same URL, with appropriate endpoints

## Repository URLs

Once deployed, repositories are accessible at:

- Docker Registry: `http://<host>/v2/`
- Go Proxy: `http://<host>/go/`
- Maven: `http://<host>/maven/`
- NPM: `http://<host>/npm/`
- Helm: `http://<host>/helm/`

## Upgrading

```bash
helm upgrade my-pkgly ./pkgly-chart
```

## Testing

The chart test suite expects a local kind cluster named `kind`, the default namespace, and a local `pkgly:test` image:

```bash
./charts/pkgly/tests/run.sh
```

Override the image or cluster with `PKGLY_TEST_IMAGE_REPOSITORY`, `PKGLY_TEST_IMAGE_TAG`, or `PKGLY_KIND_CLUSTER`.

## Contributing

This chart is part of the Pkgly project. Please submit issues and PRs to the main repository.
