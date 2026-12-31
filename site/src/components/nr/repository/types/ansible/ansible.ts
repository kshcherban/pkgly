// ABOUTME: Defines Ansible Galaxy repository UI config types and validation helpers.
// ABOUTME: Mirrors backend hosted overwrite and proxy route validation rules.
export interface AnsibleHostedConfigType {
  overwrite?: boolean;
}

export interface AnsibleProxyRoute {
  url: string;
  name?: string;
}

export interface AnsibleProxyConfigType {
  routes: AnsibleProxyRoute[];
  metadata_cache_ttl?: number;
}

export type AnsibleConfigType =
  | { type: "Hosted"; config: AnsibleHostedConfigType }
  | { type: "Proxy"; config: AnsibleProxyConfigType };

export type AnsibleConfigInput =
  | { type: "Hosted"; config?: Partial<AnsibleHostedConfigType> }
  | { type: "Proxy"; config?: Partial<AnsibleProxyConfigType> };

export const DEFAULT_GALAXY_URL = "https://galaxy.ansible.com/api";

export function defaultHosted(): AnsibleHostedConfigType {
  return { overwrite: false };
}

export function defaultProxy(): AnsibleProxyConfigType {
  return {
    routes: [{ url: DEFAULT_GALAXY_URL, name: "Ansible Galaxy" }],
    metadata_cache_ttl: 3600,
  };
}

export function getDefaultConfig(): AnsibleConfigType {
  return { type: "Hosted", config: defaultHosted() };
}

export function normalizeAnsibleConfig(
  input: AnsibleConfigInput | AnsibleConfigType | null | undefined,
): AnsibleConfigType {
  if (!input || (input.type !== "Hosted" && input.type !== "Proxy")) {
    return getDefaultConfig();
  }
  if (input.type === "Hosted") {
    return {
      type: "Hosted",
      config: { overwrite: input.config?.overwrite ?? false },
    };
  }
  const proxy = input.config ?? {};
  return {
    type: "Proxy",
    config: {
      ...proxy,
      routes: proxy.routes === undefined ? defaultProxy().routes : proxy.routes,
      metadata_cache_ttl: proxy.metadata_cache_ttl ?? 3600,
    },
  };
}

export function validateAnsibleProxyRoute(route: AnsibleProxyRoute): string[] {
  const errors: string[] = [];
  if (!route.url || route.url.trim() === "") {
    errors.push("URL is required");
    return errors;
  }
  try {
    const parsed = new URL(route.url);
    if (parsed.protocol !== "https:" && parsed.protocol !== "http:") {
      errors.push("Proxy route URL must use http or https");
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

export function validateAnsibleConfig(
  config: AnsibleConfigInput | AnsibleConfigType,
): string[] {
  const errors: string[] = [];
  const normalized = normalizeAnsibleConfig(config);
  if (normalized.type === "Hosted") {
    return errors;
  }
  const routes = normalized.config.routes;
  if (routes.length === 0) {
    errors.push("At least one proxy route is required");
    return errors;
  }
  routes.forEach((route, index) => {
    validateAnsibleProxyRoute(route).forEach((error) => {
      errors.push(`Route ${index + 1}: ${error}`);
    });
  });
  if (
    normalized.config.metadata_cache_ttl !== undefined &&
    normalized.config.metadata_cache_ttl < 0
  ) {
    errors.push("Metadata cache TTL must be zero or greater");
  }
  return errors;
}

import AnsibleProjectHelper from "./AnsibleProjectHelper.vue";
import { AnsibleIcon } from "vue3-simple-icons";
import type { FrontendRepositoryType } from "@/types/repository";

export const AnsibleFrontendDefinition: FrontendRepositoryType = {
  name: "ansible",
  properName: "Ansible Galaxy",
  projectComponent: {
    component: AnsibleProjectHelper,
    props: {},
  },
  icons: [
    {
      name: "Ansible",
      component: AnsibleIcon,
      url: "https://www.ansible.com/",
      props: {},
    },
  ],
};
