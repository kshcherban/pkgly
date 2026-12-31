// ABOUTME: Tests Ansible repository config defaults, validation, and real Vuetify form behavior.
// ABOUTME: Covers omitted-route initialization, TTL preservation, empty-route rejection, and async arrival.
import { flushPromises, mount } from "@vue/test-utils";
import { beforeEach, describe, expect, it } from "vitest";
import { createVuetify } from "vuetify";
import * as components from "vuetify/components";
import * as directives from "vuetify/directives";
import { defineComponent, nextTick, ref } from "vue";
import {
  DEFAULT_GALAXY_URL,
  defaultProxy,
  getDefaultConfig,
  normalizeAnsibleConfig,
  validateAnsibleConfig,
  type AnsibleConfigInput,
  type AnsibleConfigType,
} from "../ansible";
import AnsibleConfig from "../AnsibleConfig.vue";

function ensureDomPolyfills() {
  if (!("ResizeObserver" in globalThis)) {
    class ResizeObserverPolyfill {
      observe() {}
      unobserve() {}
      disconnect() {}
    }
    Object.defineProperty(globalThis, "ResizeObserver", {
      value: ResizeObserverPolyfill,
      configurable: true,
    });
  }
  if (typeof window !== "undefined" && typeof window.matchMedia === "undefined") {
    Object.defineProperty(window, "matchMedia", {
      value: (query: string) => ({
        matches: false,
        media: query,
        onchange: null,
        addEventListener: () => undefined,
        removeEventListener: () => undefined,
        addListener: () => undefined,
        removeListener: () => undefined,
        dispatchEvent: () => false,
      }),
      configurable: true,
    });
  }
}

interface HostState {
  config: AnsibleConfigInput;
}

const Host = defineComponent({
  components: { AnsibleConfig },
  setup() {
    const config = ref<AnsibleConfigInput>({
      type: "Hosted",
      config: { overwrite: false },
    });
    return { config };
  },
  template:
    '<AnsibleConfig v-model="config" setting-name="ansible" repository-id="repo-1" />',
});

describe("Ansible config helpers", () => {
  beforeEach(ensureDomPolyfills);

  it("defaults proxy route to official Galaxy and validates configs", () => {
    expect(defaultProxy().routes[0].url).toBe(DEFAULT_GALAXY_URL);
    expect(validateAnsibleConfig(getDefaultConfig())).toEqual([]);
    expect(
      validateAnsibleConfig({ type: "Proxy", config: defaultProxy() }),
    ).toEqual([]);
    expect(
      validateAnsibleConfig({
        type: "Proxy",
        config: { routes: [], metadata_cache_ttl: 3600 },
      }).length,
    ).toBeGreaterThan(0);
    expect(
      validateAnsibleConfig({
        type: "Proxy",
        config: {
          routes: [{ url: "http://user:pass@example.invalid" }],
        },
      }).length,
    ).toBeGreaterThan(0);
  });

  it("initializes omitted proxy routes preserving TTL and rejects explicit empty routes", () => {
    const normalized = normalizeAnsibleConfig({
      type: "Proxy",
      config: { metadata_cache_ttl: 123 },
    });
    expect(normalized.type).toBe("Proxy");
    if (normalized.type !== "Proxy") {
      throw new Error("expected Proxy config");
    }
    expect(normalized.config.routes).toEqual([
      { url: DEFAULT_GALAXY_URL, name: "Ansible Galaxy" },
    ]);
    expect(normalized.config.metadata_cache_ttl).toBe(123);
    expect(validateAnsibleConfig(normalized)).toEqual([]);

    const explicitEmpty = normalizeAnsibleConfig({
      type: "Proxy",
      config: { routes: [], metadata_cache_ttl: 123 },
    });
    if (explicitEmpty.type !== "Proxy") {
      throw new Error("expected Proxy config");
    }
    expect(explicitEmpty.config.routes).toEqual([]);
    expect(explicitEmpty.config.metadata_cache_ttl).toBe(123);
    expect(validateAnsibleConfig(explicitEmpty).length).toBeGreaterThan(0);
  });

  it("initializes omitted routes when config arrives asynchronously and addRoute works", async () => {
    const vuetify = createVuetify({ components, directives });
    const wrapper = mount(Host, {
      global: { plugins: [vuetify] },
      attachTo: document.body,
    });
    await flushPromises();

    const vm = wrapper.vm as unknown as HostState;
    vm.config = { type: "Proxy", config: { metadata_cache_ttl: 321 } };
    await flushPromises();
    await nextTick();

    const latest = vm.config as AnsibleConfigType;
    expect(latest.type).toBe("Proxy");
    if (latest.type !== "Proxy") {
      throw new Error("expected Proxy config");
    }
    expect(latest.config.routes).toEqual([
      { url: DEFAULT_GALAXY_URL, name: "Ansible Galaxy" },
    ]);
    expect(latest.config.metadata_cache_ttl).toBe(321);
    expect(wrapper.findAll(".route-row").length).toBe(1);

    await wrapper.get(".route-add").trigger("click");
    await nextTick();
    await flushPromises();
    const updated = vm.config as AnsibleConfigType;
    if (updated.type !== "Proxy") {
      throw new Error("expected Proxy config");
    }
    expect(updated.config.routes.length).toBe(2);
    wrapper.unmount();
  });
});
