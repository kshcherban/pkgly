// ABOUTME: Verifies administrator single sign-on settings load and save correctly.
// ABOUTME: Covers edited OAuth2 payloads, including Casbin access rules.
import { flushPromises, mount } from "@vue/test-utils";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { defineComponent, h } from "vue";

vi.mock("@vue/devtools-kit", () => ({}));

const httpGet = vi.fn();
const httpPost = vi.fn();
const httpPut = vi.fn();
const httpDelete = vi.fn();

vi.mock("@/http", () => ({
  default: {
    get: httpGet,
    post: httpPost,
    put: httpPut,
    delete: httpDelete,
  },
}));

const mockSiteStore = {
  getInfo: vi.fn(),
};

vi.mock("@/stores/site", () => ({
  siteStore: () => mockSiteStore,
}));

const mockAlerts = {
  success: vi.fn(),
};

vi.mock("@/stores/alerts", () => ({
  useAlertsStore: () => mockAlerts,
}));

const inputStub = defineComponent({
  props: ["modelValue", "id", "disabled", "placeholder", "list"],
  emits: ["update:modelValue"],
  template: `
    <label>
      <slot />
      <input
        :id="id"
        :value="modelValue"
        :disabled="disabled"
        :placeholder="placeholder"
        :list="list"
        @input="$emit('update:modelValue', $event.target.value)" />
    </label>
  `,
});

const switchStub = defineComponent({
  props: ["modelValue", "id", "disabled"],
  emits: ["update:modelValue"],
  template: `
    <label>
      <input
        :id="id"
        type="checkbox"
        :checked="modelValue"
        :disabled="disabled"
        @change="$emit('update:modelValue', $event.target.checked)" />
      <slot />
    </label>
  `,
});

const submitButtonStub = defineComponent({
  props: ["disabled", "loading", "title", "block"],
  emits: ["click"],
  setup(props, { emit, slots }) {
    return () =>
      h(
        "button",
        {
          class: "submit-button",
          type: "submit",
          disabled: props.disabled,
          title: props.title,
          onClick: (event: MouseEvent) => emit("click", event),
        },
        slots.default ? slots.default() : undefined,
      );
  },
});

const stubs = {
  TextInput: inputStub,
  PasswordInput: inputStub,
  SwitchInput: switchStub,
  SubmitButton: submitButtonStub,
  "v-select": defineComponent({
    props: ["modelValue", "id", "label", "items", "variant", "density"],
    emits: ["update:modelValue"],
    template: `
      <label>
        {{ label }}
        <select :id="id" :value="modelValue"
          @change="$emit('update:modelValue', $event.target.value)">
          <option v-for="item in items" :key="item.value" :value="item.value">
            {{ item.title }}
          </option>
        </select>
      </label>
    `,
  }),
  SpinnerElement: defineComponent({ template: "<div data-testid='spinner'></div>" }),
  FloatingErrorBanner: defineComponent({
    props: ["visible", "title", "message"],
    template: "<div data-testid='error-banner' v-if='visible'>{{ title }} {{ message }}</div>",
  }),
  "v-btn": defineComponent({
    inheritAttrs: false,
    props: {
      disabled: Boolean,
      variant: String,
      color: String,
      prependIcon: String,
      block: Boolean,
    },
    emits: ["click"],
    setup(props, { attrs, emit, slots }) {
      return () =>
        h(
          "button",
          {
            ...attrs,
            class: ["v-btn", attrs.class],
            type: "button",
            disabled: props.disabled,
            onClick: (event: MouseEvent) => emit("click", event),
          },
          slots.default ? slots.default() : undefined,
        );
    },
  }),
};

function zitadelProvider(trusted_audiences: string[]) {
  return {
    id: "zitadel",
    display_name: "Zitadel",
    enabled: true,
    issuer: "https://zitadel.example",
    client_id: "pkgly",
    client_secret_configured: true,
    trusted_audiences,
    scopes: ["openid"],
    token_endpoint_auth_method: "client_secret_basic",
    id_token_signing_alg: "RS256",
    endpoints: {
      authorization_url: "https://zitadel.example/oauth/v2/authorize",
      token_url: "https://zitadel.example/oauth/v2/token",
      jwks_url: "https://zitadel.example/oauth/v2/keys",
    },
  };
}

describe("AdminSystem.vue", () => {
  beforeEach(() => {
    httpGet.mockReset();
    httpPost.mockReset();
    httpPut.mockReset();
    httpDelete.mockReset();
    mockAlerts.success.mockReset();
    mockSiteStore.getInfo.mockReset();

    httpGet.mockImplementation((url: string) => {
      if (url === "/api/security/sso") {
        return Promise.resolve({
          data: {
            enabled: false,
            login_path: "/api/user/sso/login",
            login_button_text: "Sign in with SSO",
            provider_login_url: null,
            provider_redirect_param: null,
            auto_create_users: false,
            providers: [],
            role_claims: [],
          },
        });
      }
      if (url === "/api/security/oauth2") {
        return Promise.resolve({
          data: {
            enabled: false,
            login_path: "/api/user/oauth2/login",
            callback_path: "/api/user/oauth2/callback",
            redirect_base_url: null,
            auto_create_users: false,
            google: null,
            microsoft: null,
            casbin: {
              model: "[request_definition]\nr = sub, obj, act",
              policy: "p = sub, obj, act",
            },
            group_role_mappings: [],
            available_roles: [],
          },
        });
      }
      throw new Error(`unexpected GET ${url}`);
    });
  });

  it("fills generic provider endpoints from discovery and saves them only on submit", async () => {
    const endpoints = {
      authorization_url: "https://id.example/authorize",
      token_url: "https://tokens.example/token",
      jwks_url: "https://keys.example/jwks",
    };
    httpPost.mockResolvedValue({ data: endpoints });
    httpPut.mockResolvedValue({});
    const module = await import("@/views/admin/AdminSystem.vue");
    const wrapper = mount(module.default, { global: { stubs } });
    await flushPromises();
    await wrapper.get('[data-testid="add-generic-provider"]').trigger("click");
    await wrapper.get('[data-testid="generic-id"] input').setValue("company-sso");
    await wrapper.get('[data-testid="generic-name"] input').setValue("Company sign-in");
    await wrapper.get('[data-testid="generic-issuer"] input').setValue("https://id.example");
    await wrapper.get('[data-testid="generic-client-id"] input').setValue("pkgly");
    await wrapper.get('[data-testid="generic-secret"] input').setValue("secret");
    await wrapper.get(".genericProviders select").setValue("client_secret_post");
    await wrapper.get('[data-testid="discover-generic-endpoints"]').trigger("click");
    await flushPromises();
    expect(httpPost).toHaveBeenCalledWith("/api/security/oauth2/discover", {
      issuer: "https://id.example",
      token_endpoint_auth_method: "client_secret_post",
    });
    expect(
      wrapper.get<HTMLInputElement>('[data-testid="generic-token-url"] input').element.value,
    ).toBe(endpoints.token_url);
    expect(httpPut).not.toHaveBeenCalled();
    await wrapper.get("form.oauthForm").trigger("submit");
    await flushPromises();
    expect(httpPut).toHaveBeenCalledWith(
      "/api/security/oauth2",
      expect.objectContaining({
        generic_providers: [
          expect.objectContaining({
            id: "company-sso",
            display_name: "Company sign-in",
            issuer: "https://id.example",
            client_id: "pkgly",
            client_secret: "secret",
            token_endpoint_auth_method: "client_secret_post",
            endpoints,
          }),
        ],
      }),
    );
  });

  it.each([
    ["generic-token-url", "https://id.example/token-v2"],
    ["generic-issuer", "https://issuer.example"],
    ["generic-client-id", "different-client"],
  ])("requires an explicit secret after changing %s", async (field, value) => {
    const originalGet = httpGet.getMockImplementation()!;
    httpGet.mockImplementation(async (url: string) => {
      const response = await originalGet(url);
      if (url === "/api/security/oauth2") {
        response.data.enabled = true;
        response.data.generic_providers = [
          {
            id: "company",
            display_name: "Company",
            enabled: true,
            issuer: "https://id.example",
            client_id: "pkgly",
            client_secret_configured: true,
            scopes: ["openid"],
            token_endpoint_auth_method: "client_secret_basic",
            id_token_signing_alg: "RS256",
            endpoints: {
              authorization_url: "https://id.example/auth",
              token_url: "https://id.example/token",
              jwks_url: "https://id.example/keys",
            },
          },
        ];
      }
      return response;
    });
    httpPut.mockResolvedValue({});
    const module = await import("@/views/admin/AdminSystem.vue");
    const wrapper = mount(module.default, { global: { stubs } });
    await flushPromises();

    await wrapper.get('[data-testid="' + field + '"] input').setValue(value);
    const secret = wrapper.get('[data-testid="generic-secret"] input');
    expect(secret.attributes("placeholder")).toBe("Re-enter the client secret");
    await wrapper.get("form.oauthForm").trigger("submit");
    expect(httpPut).not.toHaveBeenCalled();
    expect(wrapper.text()).toContain("Re-enter the client secret");

    await secret.setValue("explicit-secret");
    await wrapper.get("form.oauthForm").trigger("submit");
    await flushPromises();
    expect(httpPut).toHaveBeenCalledWith(
      "/api/security/oauth2",
      expect.objectContaining({
        generic_providers: [
          expect.objectContaining({ id: "company", client_secret: "explicit-secret" }),
        ],
      }),
    );
  });

  it("requires all URLs for an enabled generic provider", async () => {
    const module = await import("@/views/admin/AdminSystem.vue");
    const wrapper = mount(module.default, { global: { stubs } });
    await flushPromises();
    await wrapper.get('[data-testid="add-generic-provider"]').trigger("click");
    await wrapper
      .get('[data-testid="generic-auth-url"] input')
      .setValue("https://id.example/authorize");
    await wrapper.get("form.oauthForm").trigger("submit");
    expect(httpPut).not.toHaveBeenCalled();
    expect(wrapper.text()).toContain("Enter the authorization, token, and signing key URLs.");
  });

  it("keeps manually entered endpoints when discovery fails", async () => {
    httpPost.mockRejectedValueOnce(new Error("Discovery unavailable"));
    const module = await import("@/views/admin/AdminSystem.vue");
    const wrapper = mount(module.default, { global: { stubs } });
    await flushPromises();
    await wrapper.get('[data-testid="add-generic-provider"]').trigger("click");
    await wrapper.get('[data-testid="generic-issuer"] input').setValue("https://id.example");
    const input = wrapper.get<HTMLInputElement>('[data-testid="generic-auth-url"] input');
    await input.setValue("https://id.example/manual");
    await wrapper.get('[data-testid="discover-generic-endpoints"]').trigger("click");
    await flushPromises();
    expect(input.element.value).toBe("https://id.example/manual");
    expect(wrapper.text()).toContain("Unable to fetch OIDC endpoints");
    expect(httpPut).not.toHaveBeenCalled();
  });

  it("offers built-in JumpCloud next to Google and Microsoft and saves it", async () => {
    httpPut.mockResolvedValue({});
    const module = await import("@/views/admin/AdminSystem.vue");
    const wrapper = mount(module.default, { global: { stubs } });
    await flushPromises();
    expect(wrapper.find('[data-testid="add-jumpcloud-provider"]').exists()).toBe(false);
    const section = wrapper.get('[data-testid="jumpcloud-section"]');
    expect(section.text()).toContain("JumpCloud");
    await wrapper.get("#oauth-enabled").setValue(true);
    await wrapper.get("#jumpcloud-enabled").setValue(true);
    await wrapper.get("#jumpcloud-client-id").setValue(" jc-client ");
    await wrapper.get("#jumpcloud-client-secret").setValue("jc-secret");
    expect(
      wrapper.get<HTMLInputElement>("#jumpcloud-scopes").element.value,
    ).toBe("openid profile email");
    expect(wrapper.get<HTMLSelectElement>("#jumpcloud-client-authentication").element.value).toBe(
      "client_secret_basic",
    );
    const addMapping = wrapper.findAll("button").find((button) => button.text() === "Add mapping")!;
    await addMapping.trigger("click");
    expect(wrapper.getComponent('[data-testid="mapping-provider"]').props("items")).toEqual([
      { title: "Google", value: "google" },
      { title: "Microsoft", value: "microsoft" },
      { title: "JumpCloud", value: "jumpcloud" },
    ]);
    await wrapper.get("form.oauthForm").trigger("submit");
    await flushPromises();
    expect(httpPut).toHaveBeenLastCalledWith(
      "/api/security/oauth2",
      expect.objectContaining({
        jumpcloud: {
          client_id: "jc-client",
          client_secret: "jc-secret",
          scopes: ["openid", "profile", "email"],
          redirect_path: null,
          split_scalar_claims_on_comma: false,
          token_endpoint_auth_method: "client_secret_basic",
        },
        generic_providers: [],
      }),
    );
  });

  it("requires a JumpCloud client ID and secret when enabled", async () => {
    const module = await import("@/views/admin/AdminSystem.vue");
    const wrapper = mount(module.default, { global: { stubs } });
    await flushPromises();
    await wrapper.get("#oauth-enabled").setValue(true);
    await wrapper.get("#jumpcloud-enabled").setValue(true);
    await wrapper.get("form.oauthForm").trigger("submit");
    expect(wrapper.text()).toContain("JumpCloud client ID required");
    await wrapper.get("#jumpcloud-client-id").setValue("jc-client");
    await wrapper.get("form.oauthForm").trigger("submit");
    expect(wrapper.text()).toContain("JumpCloud client secret required");
    expect(httpPut).not.toHaveBeenCalled();
  });

  it("loads saved JumpCloud settings and keeps the stored secret on save", async () => {
    const originalGet = httpGet.getMockImplementation()!;
    httpGet.mockImplementation(async (url: string) => {
      const response = await originalGet(url);
      if (url === "/api/security/oauth2") {
        response.data.enabled = true;
        response.data.jumpcloud = {
          split_scalar_claims_on_comma: true,
          client_id: "jc-client",
          scopes: ["openid", "profile", "email"],
          redirect_path: null,
          token_endpoint_auth_method: "client_secret_post",
          client_secret_configured: true,
        };
        response.data.group_role_mappings = [
          { provider: "jumpcloud", group: "pkgly-users", roles: ["read"] },
        ];
      }
      return response;
    });
    httpPut.mockResolvedValue({});
    const module = await import("@/views/admin/AdminSystem.vue");
    const wrapper = mount(module.default, { global: { stubs } });
    await flushPromises();
    expect(wrapper.get<HTMLInputElement>("#jumpcloud-enabled").element.checked).toBe(true);
    expect(wrapper.get<HTMLInputElement>("#jumpcloud-client-id").element.value).toBe("jc-client");
    expect(wrapper.get<HTMLSelectElement>("#jumpcloud-client-authentication").element.value).toBe(
      "client_secret_post",
    );
    expect(wrapper.getComponent('[data-testid="mapping-provider"]').props("modelValue")).toBe(
      "jumpcloud",
    );
    await wrapper.get("form.oauthForm").trigger("submit");
    await flushPromises();
    expect(httpPut).toHaveBeenLastCalledWith(
      "/api/security/oauth2",
      expect.objectContaining({
        jumpcloud: expect.objectContaining({
          split_scalar_claims_on_comma: true,
          client_id: "jc-client",
          client_secret: null,
          token_endpoint_auth_method: "client_secret_post",
        }),
        group_role_mappings: [{ provider: "jumpcloud", group: "pkgly-users", roles: ["read"] }],
      }),
    );
  });

  it("keeps an existing custom jumpcloud provider and its mappings working", async () => {
    const originalGet = httpGet.getMockImplementation()!;
    httpGet.mockImplementation(async (url: string) => {
      const response = await originalGet(url);
      if (url === "/api/security/oauth2") {
        response.data.enabled = true;
        response.data.generic_providers = [
          {
            ...zitadelProvider([]),
            id: "jumpcloud",
            display_name: "Our JumpCloud",
            issuer: "https://oauth.id.jumpcloud.com/",
          },
        ];
        response.data.group_role_mappings = [
          { provider: "jumpcloud", group: "pkgly-users", roles: ["read"] },
        ];
      }
      return response;
    });
    httpPut.mockResolvedValue({});
    const module = await import("@/views/admin/AdminSystem.vue");
    const wrapper = mount(module.default, { global: { stubs } });
    await flushPromises();
    // The built-in card steps aside and the mapping list has no duplicate `jumpcloud` entry.
    expect(wrapper.get("#jumpcloud-enabled").attributes("disabled")).toBeDefined();
    const hint = wrapper.get('[data-testid="jumpcloud-custom-hint"]').text();
    expect(hint).toContain("Removing it deletes its group mappings.");
    expect(hint).toContain("re-create the mappings under JumpCloud");
    const provider = wrapper.getComponent('[data-testid="mapping-provider"]');
    expect(provider.props("items")).toEqual([
      { title: "Google", value: "google" },
      { title: "Microsoft", value: "microsoft" },
      { title: "Our JumpCloud", value: "jumpcloud" },
    ]);
    await wrapper.get("form.oauthForm").trigger("submit");
    await flushPromises();
    expect(httpPut).toHaveBeenLastCalledWith(
      "/api/security/oauth2",
      expect.objectContaining({
        jumpcloud: null,
        generic_providers: [expect.objectContaining({ id: "jumpcloud" })],
        group_role_mappings: [{ provider: "jumpcloud", group: "pkgly-users", roles: ["read"] }],
      }),
    );
  });

  it("places the full-width primary add action above custom provider cards", async () => {
    const module = await import("@/views/admin/AdminSystem.vue");
    const wrapper = mount(module.default, { global: { stubs } });
    await flushPromises();
    const section = wrapper.get(".genericProviders");
    const add = section.getComponent('[data-testid="add-generic-provider"]');
    expect(add.props()).toMatchObject({
      color: "primary",
      variant: "outlined",
      prependIcon: "mdi-plus",
      block: true,
    });
    expect(section.classes()).toContain("providerSection");
    expect(add.element.parentElement?.classList.contains("providerSection__header")).toBe(true);
    await add.trigger("click");
    expect(
      add.element.compareDocumentPosition(section.get(".oidcProvider").element) &
        Node.DOCUMENT_POSITION_FOLLOWING,
    ).toBeTruthy();
  });

  it("places each provider's delete action in the bottom-right action row", async () => {
    const module = await import("@/views/admin/AdminSystem.vue");
    const wrapper = mount(module.default, { global: { stubs } });
    await flushPromises();
    await wrapper.get('[data-testid="add-generic-provider"]').trigger("click");
    await wrapper.get('[data-testid="add-generic-provider"]').trigger("click");
    const cards = wrapper.findAll(".genericProviders .oidcProvider");
    for (const card of cards) {
      const actions = card.get(".providerActions");
      expect(card.element.lastElementChild).toBe(actions.element);
      expect(actions.getComponent(stubs["v-btn"]).props()).toMatchObject({
        color: "error",
        variant: "text",
        prependIcon: "mdi-delete",
      });
    }
    await cards[1].get(".providerActions button").trigger("click");
    expect(wrapper.findAll(".genericProviders .oidcProvider")).toHaveLength(1);
    expect(wrapper.get(".genericProviders .oidcProvider").element).toBe(cards[0].element);
  });

  it("aligns client authentication with the outlined text fields", async () => {
    const module = await import("@/views/admin/AdminSystem.vue");
    const wrapper = mount(module.default, { global: { stubs } });
    await flushPromises();
    await wrapper.get('[data-testid="add-generic-provider"]').trigger("click");
    const authentication = wrapper.getComponent('[data-testid="generic-client-authentication"]');
    expect(authentication.props()).toMatchObject({
      label: "Client authentication",
      variant: "outlined",
      density: "comfortable",
      modelValue: "client_secret_basic",
      items: [
        { title: "HTTP Basic", value: "client_secret_basic" },
        { title: "Request body", value: "client_secret_post" },
      ],
    });
  });

  it("retains a loaded secret while editing, disabling, and removing a custom provider", async () => {
    const originalGet = httpGet.getMockImplementation()!;
    httpGet.mockImplementation(async (url: string) => {
      const response = await originalGet(url);
      if (url === "/api/security/oauth2") {
        response.data.generic_providers = [
          {
            id: "partner-login",
            display_name: "Partner account",
            enabled: true,
            issuer: "https://partner.example/team",
            client_id: "pkgly",
            client_secret_configured: true,
            scopes: ["openid", "profile", "email"],
            token_endpoint_auth_method: "client_secret_post",
            id_token_signing_alg: "RS256",
          },
        ];
        response.data.group_role_mappings = [
          { provider: "partner-login", group: "staff", roles: ["read"] },
        ];
      }
      return response;
    });
    httpPut.mockResolvedValue({});
    const module = await import("@/views/admin/AdminSystem.vue");
    const wrapper = mount(module.default, { global: { stubs } });
    await flushPromises();
    await wrapper.get("#oauth-enabled").setValue(true);
    expect(wrapper.get('[data-testid="generic-secret"] input').attributes("placeholder")).toContain(
      "keep the current secret",
    );
    await wrapper.get('[data-testid="generic-name"] input').setValue("Updated label");
    await wrapper.get('input[id^="generic-enabled-"]').setValue(false);
    const provider = wrapper.getComponent('[data-testid="mapping-provider"]');
    expect(provider.props("modelValue")).toBe("partner-login");
    expect(provider.props("items")).toEqual([
      { title: "Google", value: "google" },
      { title: "Microsoft", value: "microsoft" },
      { title: "JumpCloud", value: "jumpcloud" },
      { title: "Updated label", value: "partner-login" },
    ]);
    await wrapper.get('[data-testid="generic-split-claims"]').setValue(true);
    await provider.get("select").setValue("google");
    await wrapper.get("form.oauthForm").trigger("submit");
    await flushPromises();
    expect(httpPut).toHaveBeenLastCalledWith(
      "/api/security/oauth2",
      expect.objectContaining({
        generic_providers: [
          expect.objectContaining({
            id: "partner-login",
            display_name: "Updated label",
            split_scalar_claims_on_comma: true,
            enabled: false,
            client_secret: null,
          }),
        ],
        group_role_mappings: [{ provider: "google", group: "staff", roles: ["read"] }],
      }),
    );
    await provider.get("select").setValue("partner-login");
    const remove = wrapper.findAll("button").find((button) => button.text() === "Remove provider")!;
    await remove.trigger("click");
    await wrapper.get("form.oauthForm").trigger("submit");
    await flushPromises();
    expect(httpPut).toHaveBeenLastCalledWith(
      "/api/security/oauth2",
      expect.objectContaining({ generic_providers: [], group_role_mappings: [] }),
    );
  });

  it("preserves exact trusted audience strings when saving unrelated settings", async () => {
    const originalGet = httpGet.getMockImplementation()!;
    httpGet.mockImplementation(async (url: string) => {
      const response = await originalGet(url);
      if (url === "/api/security/oauth2") {
        response.data.generic_providers = [zitadelProvider(["https://sso.example.com/a,b", "project-id"])];
      }
      return response;
    });
    httpPut.mockResolvedValue({});
    const module = await import("@/views/admin/AdminSystem.vue");
    const wrapper = mount(module.default, { global: { stubs } });
    await flushPromises();
    await wrapper.get("#oauth-enabled").setValue(true);
    const inputs = wrapper.findAll<HTMLInputElement>(
      '[data-testid="generic-trusted-audience"] input',
    );
    expect(inputs.map((input) => input.element.value)).toEqual([
      "https://sso.example.com/a,b",
      "project-id",
    ]);

    await wrapper.get('[data-testid="generic-name"] input').setValue("Renamed");
    await wrapper.get("form.oauthForm").trigger("submit");
    await flushPromises();
    expect(httpPut).toHaveBeenLastCalledWith(
      "/api/security/oauth2",
      expect.objectContaining({
        generic_providers: [
          expect.objectContaining({
            display_name: "Renamed",
            trusted_audiences: ["https://sso.example.com/a,b", "project-id"],
          }),
        ],
      }),
    );
  });

  it("edits trusted audiences as exact entries and clears them", async () => {
    let savedTrusted: string[] = [];
    const originalGet = httpGet.getMockImplementation()!;
    httpGet.mockImplementation(async (url: string) => {
      const response = await originalGet(url);
      if (url === "/api/security/oauth2") {
        response.data.generic_providers = [zitadelProvider([...savedTrusted])];
      }
      return response;
    });
    httpPut.mockImplementation(
      async (
        _url: string,
        payload: { generic_providers: { trusted_audiences: string[] }[] },
      ) => {
        savedTrusted = payload.generic_providers[0].trusted_audiences;
        return {};
      },
    );
    const module = await import("@/views/admin/AdminSystem.vue");
    const wrapper = mount(module.default, { global: { stubs } });
    await flushPromises();
    await wrapper.get("#oauth-enabled").setValue(true);
    expect(
      wrapper.findAll('[data-testid="generic-trusted-audience"] input'),
    ).toHaveLength(0);

    // A blank editor row is not an audience and is not submitted.
    await wrapper.get('[data-testid="add-generic-trusted-audience"]').trigger("click");
    await wrapper.get('[data-testid="add-generic-trusted-audience"]').trigger("click");
    let inputs = wrapper.findAll<HTMLInputElement>(
      '[data-testid="generic-trusted-audience"] input',
    );
    expect(inputs).toHaveLength(2);
    await inputs[0].setValue("https://sso.example.com/a,b");
    await wrapper.get("form.oauthForm").trigger("submit");
    await flushPromises();
    expect(httpPut).toHaveBeenLastCalledWith(
      "/api/security/oauth2",
      expect.objectContaining({
        generic_providers: [
          expect.objectContaining({
            trusted_audiences: ["https://sso.example.com/a,b"],
          }),
        ],
      }),
    );

    // Spaces inside an ID belong to the ID; commas never split an entry.
    await wrapper.get('[data-testid="add-generic-trusted-audience"]').trigger("click");
    inputs = wrapper.findAll<HTMLInputElement>('[data-testid="generic-trusted-audience"] input');
    await inputs[1].setValue(" spaced id ");
    await wrapper.get("form.oauthForm").trigger("submit");
    await flushPromises();
    expect(httpPut).toHaveBeenLastCalledWith(
      "/api/security/oauth2",
      expect.objectContaining({
        generic_providers: [
          expect.objectContaining({
            trusted_audiences: ["https://sso.example.com/a,b", " spaced id "],
          }),
        ],
      }),
    );

    await wrapper.get('[data-testid="remove-generic-trusted-audience-0"]').trigger("click");
    await wrapper.get("form.oauthForm").trigger("submit");
    await flushPromises();
    expect(httpPut).toHaveBeenLastCalledWith(
      "/api/security/oauth2",
      expect.objectContaining({
        generic_providers: [expect.objectContaining({ trusted_audiences: [" spaced id "] })],
      }),
    );

    await wrapper.get('[data-testid="remove-generic-trusted-audience-0"]').trigger("click");
    await wrapper.get("form.oauthForm").trigger("submit");
    await flushPromises();
    expect(httpPut).toHaveBeenLastCalledWith(
      "/api/security/oauth2",
      expect.objectContaining({
        generic_providers: [expect.objectContaining({ trusted_audiences: [] })],
      }),
    );
  });

  it("loads single sign on settings without fetching webhooks", async () => {
    const module = await import("@/views/admin/AdminSystem.vue");
    const wrapper = mount(module.default, {
      global: {
        stubs,
      },
    });

    await flushPromises();

    expect(wrapper.text()).toContain("Single Sign On");
    expect(wrapper.text()).toContain("OAuth2 Providers");
    expect(wrapper.text()).not.toContain("Package Webhooks");
    expect(httpGet).toHaveBeenCalledWith("/api/security/sso");
    expect(httpGet).toHaveBeenCalledWith("/api/security/oauth2");
    expect(httpGet).not.toHaveBeenCalledWith("/api/system/webhooks");
  });

  it("saves edited Casbin model and policy values", async () => {
    httpPut.mockResolvedValue({});
    const module = await import("@/views/admin/AdminSystem.vue");
    const wrapper = mount(module.default, {
      global: {
        stubs,
      },
    });

    await flushPromises();
    await wrapper.get("#oauth-enabled").setValue(true);
    await wrapper.get("#casbin-model").setValue("model-v2");
    await wrapper.get("#casbin-policy").setValue("policy-v2");
    await wrapper.get("form.oauthForm").trigger("submit");
    await flushPromises();

    expect(httpPut).toHaveBeenCalledWith(
      "/api/security/oauth2",
      expect.objectContaining({
        casbin: { model: "model-v2", policy: "policy-v2" },
      }),
    );
  });
});
