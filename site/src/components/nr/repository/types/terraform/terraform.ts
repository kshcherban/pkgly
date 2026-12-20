export interface TerraformHostedConfigType {
  hostname?: string | null;
}

export interface TerraformProxyRoute {
  hostname: string;
  url: string;
}

export interface TerraformProxyConfigType {
  routes: TerraformProxyRoute[];
  metadata_cache_ttl?: number;
}

export type TerraformConfigType =
  | { type: "Hosted"; config: TerraformHostedConfigType }
  | { type: "Proxy"; config: TerraformProxyConfigType };

export function defaultHosted(): TerraformHostedConfigType {
  return {
    hostname: "",
  };
}

export function defaultProxy(): TerraformProxyConfigType {
  return {
    routes: [
      {
        hostname: "registry.terraform.io",
        url: "https://registry.terraform.io",
      },
    ],
    metadata_cache_ttl: 3600,
  };
}

export function getDefaultConfig(): TerraformConfigType {
  return {
    type: "Hosted",
    config: defaultHosted(),
  };
}

export function isValidDnsHostname(raw: string): boolean {
  const trimmed = raw.trim().replace(/\.$/, "").toLowerCase();
  if (!trimmed || trimmed.length > 253) {
    return false;
  }
  if (/[\/\\:@%? #]|\.\./.test(trimmed)) {
    return false;
  }
  return trimmed.split(".").every((label) => {
    if (!label || label.length > 63) {
      return false;
    }
    if (label.startsWith("-") || label.endsWith("-")) {
      return false;
    }
    return /^[a-z0-9-]+$/.test(label);
  });
}

export function validateTerraformProxyRoute(route: TerraformProxyRoute): string[] {
  const errors: string[] = [];

  if (!route.hostname || !isValidDnsHostname(route.hostname)) {
    errors.push("Hostname must be a valid DNS hostname without scheme or path");
  }

  if (!route.url || route.url.trim() === "") {
    errors.push("URL is required");
    return errors;
  }

  try {
    const parsed = new URL(route.url);
    if (parsed.protocol !== "https:") {
      errors.push("Proxy route URL must use HTTPS");
    }
    if (parsed.username || parsed.password) {
      errors.push("Proxy route URL must not contain embedded credentials");
    }
    if (parsed.search || parsed.hash) {
      errors.push("Proxy route URL must not contain query strings or fragments");
    }
  } catch {
    errors.push("Invalid URL format");
  }

  return errors;
}

export function validateTerraformConfig(config: TerraformConfigType): string[] {
  const errors: string[] = [];

  if (config.type === "Hosted") {
    const hostname = config.config?.hostname?.trim();
    if (hostname && !isValidDnsHostname(hostname)) {
      errors.push("Hosted hostname must be a valid DNS hostname without scheme or path");
    }
    return errors;
  }

  const routes = config.config?.routes ?? [];
  if (routes.length === 0) {
    errors.push("At least one proxy route is required");
    return errors;
  }

  const seen = new Set<string>();
  routes.forEach((route, index) => {
    const routeErrors = validateTerraformProxyRoute(route);
    routeErrors.forEach((err) => errors.push(`Route ${index + 1}: ${err}`));
    const normalized = route.hostname.trim().replace(/\.$/, "").toLowerCase();
    if (normalized) {
      if (seen.has(normalized)) {
        errors.push(`Route ${index + 1}: Hostname '${normalized}' must be unique`);
      }
      seen.add(normalized);
    }
  });

  if (
    config.config?.metadata_cache_ttl !== undefined &&
    config.config.metadata_cache_ttl < 0
  ) {
    errors.push("Metadata cache TTL must be zero or greater");
  }

  return errors;
}

import TerraformProjectHelper from "./TerraformProjectHelper.vue";
import { TerraformIcon } from "vue3-simple-icons";
import type { FrontendRepositoryType } from "@/types/repository";

export const TerraformFrontendDefinition: FrontendRepositoryType = {
  name: "terraform",
  properName: "Terraform",
  projectComponent: {
    component: TerraformProjectHelper,
    props: {},
  },
  icons: [
    {
      name: "Terraform",
      component: TerraformIcon,
      url: "https://www.terraform.io/",
      props: {},
    },
  ],
};
