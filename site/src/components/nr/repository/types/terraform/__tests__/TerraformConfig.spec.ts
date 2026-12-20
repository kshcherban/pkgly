import { describe, expect, it } from "vitest";
import {
  defaultProxy,
  getDefaultConfig,
  isValidDnsHostname,
  validateTerraformConfig,
} from "../terraform";

describe("Terraform config helpers", () => {
  it("validates DNS hostnames strictly", () => {
    expect(isValidDnsHostname("registry.terraform.io")).toBe(true);
    expect(isValidDnsHostname("packages.example.com.")).toBe(true);
    expect(isValidDnsHostname("https://packages.example.com")).toBe(false);
    expect(isValidDnsHostname("packages.example.com/path")).toBe(false);
    expect(isValidDnsHostname("packages..example.com")).toBe(false);
    expect(isValidDnsHostname("-invalid.example.com")).toBe(false);
  });

  it("validates hosted and proxy configs matching backend rules", () => {
    expect(validateTerraformConfig(getDefaultConfig())).toEqual([]);
    expect(
      validateTerraformConfig({
        type: "Hosted",
        config: { hostname: "packages.example.com" },
      }),
    ).toEqual([]);
    expect(
      validateTerraformConfig({
        type: "Hosted",
        config: { hostname: "https://bad.example.com" },
      }).length,
    ).toBeGreaterThan(0);

    expect(
      validateTerraformConfig({ type: "Proxy", config: defaultProxy() }),
    ).toEqual([]);

    expect(
      validateTerraformConfig({
        type: "Proxy",
        config: {
          routes: [
            {
              hostname: "registry.terraform.io",
              url: "http://registry.terraform.io",
            },
          ],
          metadata_cache_ttl: 3600,
        },
      }).length,
    ).toBeGreaterThan(0);

    expect(
      validateTerraformConfig({
        type: "Proxy",
        config: {
          routes: [
            {
              hostname: "registry.terraform.io",
              url: "https://user:pass@registry.terraform.io",
            },
          ],
        },
      }).length,
    ).toBeGreaterThan(0);

    expect(
      validateTerraformConfig({
        type: "Proxy",
        config: {
          routes: [
            {
              hostname: "registry.terraform.io",
              url: "https://registry.terraform.io",
            },
            {
              hostname: "REGISTRY.TERRAFORM.IO",
              url: "https://registry.opentofu.org",
            },
          ],
        },
      }).length,
    ).toBeGreaterThan(0);
  });
});

it("loads the Terraform repository configuration component", async () => {
  expect((await import("../TerraformConfig.vue")).default).toBeDefined();
});
