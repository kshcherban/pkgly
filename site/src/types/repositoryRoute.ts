import { apiURL } from "@/config";
import { fixCurrentPath } from "./browse";

export interface RepositoryRouteTarget {
  storage_name: string;
  name: string;
}

export interface BrowseFileRouteTarget extends RepositoryRouteTarget {
  repository_type?: string;
  repository_kind?: string | null;
}

export function createRepositoryRoute(
  repository: RepositoryRouteTarget,
  route?: string,
): string {
  let backend = apiURL;
  if (backend.endsWith("/")) {
    backend = backend.substring(0, backend.length - 1);
  }
  if (route === undefined) {
    return `${backend}/repositories/${repository.storage_name}/${repository.name}`;
  }
  return `${backend}/repositories/${repository.storage_name}/${repository.name}/${route}`;
}

function normalizeRoute(path: string): string {
  return fixCurrentPath(path);
}

function buildRelativeFilePath(currentPath: string, fileName: string): string {
  const normalizedPath = normalizeRoute(currentPath);
  if (normalizedPath.length === 0) {
    return fileName;
  }
  return `${normalizedPath}/${fileName}`;
}

function createDockerBrowseFileRoute(
  repository: BrowseFileRouteTarget,
  currentPath: string,
  fileName: string,
): string | null {
  if (fileName.endsWith(".nr-docker-tagmeta")) {
    return null;
  }

  const normalizedPath = normalizeRoute(currentPath);
  if (normalizedPath.startsWith("v2/")) {
    return createRepositoryRoute(repository, buildRelativeFilePath(normalizedPath, fileName));
  }

  const logicalRoot = `${repository.storage_name}/${repository.name}`;
  const imagePath = normalizedPath === logicalRoot
    ? ""
    : normalizedPath.startsWith(`${logicalRoot}/`)
      ? normalizedPath.slice(logicalRoot.length + 1)
      : normalizedPath;

  if (imagePath.length === 0) {
    return null;
  }

  return createRepositoryRoute(repository, `v2/${imagePath}/manifests/${fileName}`);
}

export function createBrowseFileRoute(
  repository: BrowseFileRouteTarget,
  currentPath: string,
  fileName: string,
): string | null {
  const format = repository.repository_type?.toLowerCase();
  const kind = repository.repository_kind?.toLowerCase();
  if (format === "docker") {
    return createDockerBrowseFileRoute(repository, currentPath, fileName);
  }
  const directory = normalizeRoute(currentPath);
  const path = buildRelativeFilePath(currentPath, fileName);
  if (format === "npm" && kind === "proxy") {
    // Packument cache documents are internal, not registry download paths.
    return /^(metadata|metadata-v2)\//.test(path) ? null : createRepositoryRoute(repository, path);
  }
  if (format === "npm" && (kind === "hosted" || !kind)) {
    // Missing npm config defaults to hosted. Preserve older proxy links without a kind.
    const parts = directory.split("/");
    const version = parts.pop();
    const name = parts[parts.length - 1];
    const scoped = parts[0]?.startsWith("@");
    if (parts.length === (scoped ? 2 : 1) && fileName === `${name}-${version}.tgz`) {
      return createRepositoryRoute(repository, `${parts.join("/")}/-/${fileName}`);
    }
    return kind ? null : createRepositoryRoute(repository, path);
  }
  if (format === "cargo" && directory.startsWith("crates/")) {
    const [, name, version, extra] = directory.split("/");
    return name && version && extra === undefined && fileName === `${name}-${version}.crate`
      ? createRepositoryRoute(repository, `api/v1/crates/${name}/${version}/download`)
      : null;
  }
  if (format === "go" && kind === "proxy" && path.startsWith("go-proxy-cache/")) {
    const route = path.slice("go-proxy-cache/".length);
    // Legacy colon-separated keys are not module request paths.
    return route.includes(":") ? null : createRepositoryRoute(repository, route);
  }
  if (format === "terraform" && kind === "proxy" && path.startsWith("terraform-proxy-cache/")) {
    return null;
  }
  if (format === "ansible") {
    const logicalRoot = `${repository.storage_name}/${repository.name}`;
    const relativePath =
      directory === logicalRoot
        ? fileName
        : directory.startsWith(`${logicalRoot}/`)
          ? `${directory.slice(logicalRoot.length + 1)}/${fileName}`
          : buildRelativeFilePath(currentPath, fileName);
    if (relativePath.startsWith("ansible-proxy-cache/metadata/")) {
      return null;
    }
    let artifactPath = relativePath;
    if (artifactPath.startsWith("ansible-proxy-cache/")) {
      if (kind !== "proxy") {
        return null;
      }
      artifactPath = artifactPath.slice("ansible-proxy-cache/".length);
    }
    const rawParts = artifactPath.split("/");
    const parts =
      rawParts.length === 6 && rawParts[3] === "revisions"
        ? [rawParts[0], rawParts[1], rawParts[2], rawParts[5]]
        : rawParts;
    if (parts.length === 4 && parts[0] === "collections") {
      const [, namespace, name, file] = parts;
      if (!namespace || !name || !file) {
        return null;
      }
      const suffix = ".tar.gz";
      const prefix = `${namespace}-${name}-`;
      if (!file.endsWith(suffix) || !file.startsWith(prefix)) {
        return null;
      }
      const version = file.slice(prefix.length, -suffix.length);
      if (!version) {
        return null;
      }
      return createRepositoryRoute(
        repository,
        `api/v3/collections/artifacts/${encodeURIComponent(namespace)}/${encodeURIComponent(name)}/${encodeURIComponent(version)}.tar.gz`,
      );
    }
    if (parts.length === 4 && parts[0] === "roles") {
      const [, namespace, name, file] = parts;
      if (!namespace || !name || !file || !file.endsWith(".tar.gz")) {
        return null;
      }
      return createRepositoryRoute(
        repository,
        `api/v1/roles/artifacts/${encodeURIComponent(namespace)}/${encodeURIComponent(name)}/${encodeURIComponent(file)}`,
      );
    }
    if (relativePath.startsWith("ansible-proxy-cache/")) {
      return null;
    }
    return createRepositoryRoute(repository, path);
  }
  return createRepositoryRoute(repository, path);
}
