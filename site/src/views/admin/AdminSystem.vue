<script setup lang="ts">
import SwitchInput from "@/components/form/SwitchInput.vue";
import TextInput from "@/components/form/text/TextInput.vue";
import PasswordInput from "@/components/form/text/PasswordInput.vue";
import SubmitButton from "@/components/form/SubmitButton.vue";
import SpinnerElement from "@/components/spinner/SpinnerElement.vue";
import FloatingErrorBanner from "@/components/ui/FloatingErrorBanner.vue";
import http from "@/http";
import { siteStore } from "@/stores/site";
import type {
  OAuth2CasbinConfig,
  OAuth2Configuration,
  OAuth2GenericEndpoints,
  OAuth2GenericProvider,
  OAuth2GroupRoleMapping,
  OAuth2ProviderKind,
  OidcProviderConfig,
  SsoConfiguration,
  TokenSource,
} from "@/types/base";
import { useAlertsStore } from "@/stores/alerts";
import { computed, onMounted, ref, watch } from "vue";
import { resolveRequestError } from "./resolveRequestError";

interface EditableSsoConfiguration {
  enabled: boolean;
  login_path: string;
  login_button_text: string;
  provider_login_url: string;
  provider_redirect_param: string;
  auto_create_users: boolean;
  role_claims: string;
  providers: EditableOidcProvider[];
}

interface EditableTokenSource {
  kind: "header" | "cookie";
  name: string;
  prefix?: string;
}

interface EditableOidcProvider {
  id: string;
  name: string;
  issuer: string;
  audience: string;
  jwks_url: string;
  token_source: EditableTokenSource;
  subject_claim: string;
  email_claim: string;
  display_name_claim: string;
  role_claims: string;
}

interface EditableOAuthProvider {
  enabled: boolean;
  client_id: string;
  client_secret: string;
  secretConfigured: boolean;
  scopes: string;
  split_scalar_claims_on_comma: boolean;
  redirect_path: string;
  tenant_id?: string;
  token_endpoint_auth_method?: "client_secret_basic" | "client_secret_post";
}

interface EditableGenericProvider extends EditableOAuthProvider {
  rowId: string;
  id: string;
  display_name: string;
  issuer: string;
  trusted_audiences: string[];
  authorization_url: string;
  token_url: string;
  jwks_url: string;
  token_endpoint_auth_method: "client_secret_basic" | "client_secret_post";
  id_token_signing_alg: "RS256";
}

interface EditableGroupRoleMapping {
  id: string;
  provider: OAuth2ProviderKind;
  group: string;
  rolesText: string;
}

interface EditableOAuthConfiguration {
  enabled: boolean;
  login_path: string;
  callback_path: string;
  redirect_base_url: string;
  auto_create_users: boolean;
  google: EditableOAuthProvider;
  microsoft: EditableOAuthProvider;
  jumpcloud: EditableOAuthProvider;
  generic_providers: EditableGenericProvider[];
  casbin_model: string;
  casbin_policy: string;
  group_role_mappings: EditableGroupRoleMapping[];
}

interface OAuth2ProviderUpdatePayload {
  client_id: string;
  client_secret: string | null;
  scopes: string[];
  split_scalar_claims_on_comma: boolean;
  redirect_path: string | null;
  tenant_id?: string | null;
}

interface OAuth2UpdatePayload {
  enabled: boolean;
  login_path: string;
  callback_path: string;
  redirect_base_url: string | null;
  auto_create_users: boolean;
  google: OAuth2ProviderUpdatePayload | null;
  microsoft: OAuth2ProviderUpdatePayload | null;
  jumpcloud: (OAuth2ProviderUpdatePayload & { token_endpoint_auth_method: string }) | null;
  generic_providers: (OAuth2ProviderUpdatePayload & {
    id: string;
    display_name: string;
    enabled: boolean;
    issuer: string;
    trusted_audiences: string[];
    token_endpoint_auth_method: string;
    id_token_signing_alg: string;
    endpoints: OAuth2GenericEndpoints | null;
  })[];
  casbin: OAuth2CasbinConfig | null;
  group_role_mappings: OAuth2GroupRoleMapping[];
}

const site = siteStore();

const ssoLoading = ref(true);
const ssoSaving = ref(false);
const ssoForm = ref<EditableSsoConfiguration>(defaultSsoForm());
const ssoInitialSignature = ref(JSON.stringify(toSsoPayload(ssoForm.value)));

const oauthLoading = ref(true);
const oauthSaving = ref(false);
const discoveringProviders = ref(new Set<string>());
const oauthForm = ref<EditableOAuthConfiguration>(defaultOAuthForm());
const savedGenericProviders = ref<OAuth2GenericProvider[]>([]);
const oauthInitialSignature = ref(JSON.stringify(oauthForm.value));
const availableRoles = ref<string[]>([]);
const roleOptionsId = "pkgly-role-options";
const JUMPCLOUD_PROVIDER_ID = "jumpcloud";
// A custom provider with the ID `jumpcloud` (created before JumpCloud became built in)
// keeps serving that ID, so the built-in JumpCloud card steps aside while it exists.
const customJumpCloudExists = computed(() =>
  oauthForm.value.generic_providers.some(
    (provider) => provider.id.trim() === JUMPCLOUD_PROVIDER_ID,
  ),
);
const mappingProviderOptions = computed(() => [
  { title: "Google", value: "google" },
  { title: "Microsoft", value: "microsoft" },
  ...(customJumpCloudExists.value ? [] : [{ title: "JumpCloud", value: JUMPCLOUD_PROVIDER_ID }]),
  ...oauthForm.value.generic_providers.map((provider) => ({
    title: provider.display_name || provider.id,
    value: provider.id,
  })),
]);

const alerts = useAlertsStore();

const providerConfigured = computed(() => ssoForm.value.provider_login_url.trim().length > 0);
const hasSsoChanges = computed(
  () => ssoInitialSignature.value !== JSON.stringify(toSsoPayload(ssoForm.value)),
);
const hasOAuthChanges = computed(
  () => oauthInitialSignature.value !== JSON.stringify(oauthForm.value),
);
const errorBanner = ref({
  visible: false,
  title: "",
  message: "",
});

const showError = (title: string, message: string) => {
  errorBanner.value.visible = true;
  errorBanner.value.title = title;
  errorBanner.value.message = message;
};

const resetError = () => {
  errorBanner.value.visible = false;
  errorBanner.value.title = "";
  errorBanner.value.message = "";
};

onMounted(async () => {
  await Promise.all([fetchSsoSettings(), fetchOAuthSettings()]);
});

watch(
  ssoForm,
  () => {
    if (errorBanner.value.visible) {
      resetError();
    }
  },
  { deep: true },
);

watch(
  oauthForm,
  () => {
    if (errorBanner.value.visible) {
      resetError();
    }
  },
  { deep: true },
);

function generateId(): string {
  if (typeof crypto !== "undefined" && crypto.randomUUID) {
    return crypto.randomUUID();
  }
  return Math.random().toString(36).slice(2);
}

async function fetchSsoSettings() {
  ssoLoading.value = true;
  resetError();
  try {
    const response = await http.get<SsoConfiguration>("/api/security/sso");
    ssoForm.value = toSsoEditable(response.data);
    ssoInitialSignature.value = JSON.stringify(toSsoPayload(ssoForm.value));
  } catch (error) {
    const resolved = resolveRequestError(
      error,
      "Unable to load SSO settings",
      "Check the server logs for more information.",
    );
    console.error(resolved.debugMessage);
    showError(resolved.title, resolved.message);
  } finally {
    ssoLoading.value = false;
  }
}

async function fetchOAuthSettings() {
  oauthLoading.value = true;
  resetError();
  try {
    const response = await http.get<OAuth2Configuration>("/api/security/oauth2");
    oauthForm.value = toOAuthEditable(response.data);
    savedGenericProviders.value = response.data.generic_providers ?? [];
    oauthInitialSignature.value = JSON.stringify(oauthForm.value);
    availableRoles.value = response.data.available_roles ?? [];
  } catch (error) {
    const resolved = resolveRequestError(
      error,
      "Unable to load OAuth2 settings",
      "Check the server logs for more information.",
    );
    console.error(resolved.debugMessage);
    showError(resolved.title, resolved.message);
  } finally {
    oauthLoading.value = false;
  }
}

async function saveSsoSettings() {
  if (ssoSaving.value) {
    return;
  }
  resetError();

  for (const provider of ssoForm.value.providers) {
    if (!provider.name.trim()) {
      showError("Provider name required", "Every OIDC provider must have a name.");
      return;
    }
    if (!provider.issuer.trim()) {
      showError(
        "Issuer required",
        `Provider '${provider.name || "(unnamed)"}' is missing an issuer URL.`,
      );
      return;
    }
    if (!provider.audience.trim()) {
      showError(
        "Audience required",
        `Provider '${provider.name || "(unnamed)"}' is missing an audience/client ID.`,
      );
      return;
    }
    if (!provider.token_source.name.trim()) {
      showError(
        "Token source required",
        `Provider '${provider.name || "(unnamed)"}' must declare a header or cookie name.`,
      );
      return;
    }
  }

  ssoSaving.value = true;
  const payload = toSsoPayload(ssoForm.value);

  try {
    await http.put("/api/security/sso", payload);
    alerts.success("SSO settings updated");
    ssoForm.value = toSsoEditable(payload);
    ssoInitialSignature.value = JSON.stringify(toSsoPayload(ssoForm.value));
    await site.getInfo();
  } catch (error: any) {
    const resolved = resolveRequestError(
      error,
      "Unable to save SSO settings",
      "Check the server logs for more details.",
    );
    console.error(resolved.debugMessage);
    showError(resolved.title, resolved.message);
  } finally {
    ssoSaving.value = false;
  }
}

async function discoverGenericEndpoints(provider: EditableGenericProvider) {
  const issuer = provider.issuer.trim();
  const authMethod = provider.token_endpoint_auth_method;
  const pending = discoveringProviders.value;
  if (!issuer || pending.has(provider.rowId) || oauthSaving.value) {
    return;
  }

  resetError();
  pending.add(provider.rowId);
  try {
    const { data } = await http.post<OAuth2GenericEndpoints>("/api/security/oauth2/discover", {
      issuer,
      token_endpoint_auth_method: authMethod,
    });
    if (
      oauthForm.value.generic_providers.includes(provider) &&
      provider.issuer.trim() === issuer &&
      provider.token_endpoint_auth_method === authMethod
    ) {
      provider.authorization_url = data.authorization_url;
      provider.token_url = data.token_url;
      provider.jwks_url = data.jwks_url;
    }
  } catch (error) {
    const resolved = resolveRequestError(
      error,
      "Unable to fetch OIDC endpoints",
      "Check the issuer URL or enter the endpoints manually.",
    );
    showError(resolved.title, resolved.message);
  } finally {
    pending.delete(provider.rowId);
  }
}

function mustReenterGenericSecret(provider: EditableGenericProvider): boolean {
  const saved = savedGenericProviders.value.find((item) => item.id === provider.id.trim());
  return (
    saved?.client_secret_configured === true &&
    (saved.issuer !== provider.issuer.trim() ||
      saved.client_id !== provider.client_id.trim() ||
      (saved.endpoints?.token_url ?? "") !== provider.token_url.trim())
  );
}

async function saveOAuthSettings() {
  if (oauthSaving.value || discoveringProviders.value.size) {
    return;
  }
  resetError();

  if (oauthForm.value.enabled) {
    if (oauthForm.value.google.enabled && !oauthForm.value.google.client_id.trim()) {
      showError("Google client ID required", "Enter a Google client ID or disable the provider.");
      return;
    }
    if (
      oauthForm.value.google.enabled &&
      !oauthForm.value.google.secretConfigured &&
      !oauthForm.value.google.client_secret.trim()
    ) {
      showError("Google client secret required", "Provide the Google client secret.");
      return;
    }
    if (oauthForm.value.microsoft.enabled && !oauthForm.value.microsoft.client_id.trim()) {
      showError(
        "Microsoft client ID required",
        "Enter a Microsoft client ID or disable the provider.",
      );
      return;
    }
    if (
      oauthForm.value.microsoft.enabled &&
      !oauthForm.value.microsoft.secretConfigured &&
      !oauthForm.value.microsoft.client_secret.trim()
    ) {
      showError("Microsoft client secret required", "Provide the Microsoft client secret.");
      return;
    }
    if (oauthForm.value.jumpcloud.enabled && !oauthForm.value.jumpcloud.client_id.trim()) {
      showError(
        "JumpCloud client ID required",
        "Enter a JumpCloud client ID or disable the provider.",
      );
      return;
    }
    if (
      oauthForm.value.jumpcloud.enabled &&
      !oauthForm.value.jumpcloud.secretConfigured &&
      !oauthForm.value.jumpcloud.client_secret.trim()
    ) {
      showError("JumpCloud client secret required", "Provide the JumpCloud client secret.");
      return;
    }
  }

  if (
    oauthForm.value.generic_providers.some(
      (provider) =>
        provider.enabled &&
        [provider.authorization_url, provider.token_url, provider.jwks_url].some(
          (url) => !url.trim(),
        ),
    )
  ) {
    showError("OIDC endpoints required", "Enter the authorization, token, and signing key URLs.");
    return;
  }

  if (
    oauthForm.value.generic_providers.some(
      (provider) => mustReenterGenericSecret(provider) && !provider.client_secret.trim(),
    )
  ) {
    showError(
      "OIDC client secret required",
      "Re-enter the client secret when the token URL, issuer, or client ID changes.",
    );
    return;
  }

  oauthSaving.value = true;
  const payload = toOAuthPayload(oauthForm.value);

  try {
    await http.put("/api/security/oauth2", payload);
    alerts.success("OAuth2 settings updated");
    await fetchOAuthSettings();
    await site.getInfo();
  } catch (error: any) {
    const resolved = resolveRequestError(
      error,
      "Unable to save OAuth2 settings",
      "Check the server logs for more details.",
    );
    showError(resolved.title, resolved.message);
  } finally {
    oauthSaving.value = false;
  }
}

function resetSsoSettings() {
  if (ssoSaving.value) {
    return;
  }
  resetError();
  const latest = JSON.parse(ssoInitialSignature.value) as SsoConfiguration;
  ssoForm.value = toSsoEditable(latest);
}

function resetOAuthSettings() {
  if (oauthSaving.value) {
    return;
  }
  resetError();
  const latest = JSON.parse(oauthInitialSignature.value) as EditableOAuthConfiguration;
  oauthForm.value = latest;
}

function defaultSsoForm(): EditableSsoConfiguration {
  return {
    enabled: false,
    login_path: "/api/user/sso/login",
    login_button_text: "Sign in with SSO",
    provider_login_url: "",
    provider_redirect_param: "redirect",
    auto_create_users: false,
    role_claims: "",
    providers: [],
  };
}

function defaultOidcProvider(): EditableOidcProvider {
  return {
    id: generateId(),
    name: "",
    issuer: "",
    audience: "",
    jwks_url: "",
    token_source: {
      kind: "header",
      name: "Authorization",
      prefix: "Bearer ",
    },
    subject_claim: "",
    email_claim: "",
    display_name_claim: "",
    role_claims: "roles",
  };
}

function defaultProvider(): EditableOAuthProvider {
  return {
    enabled: false,
    client_id: "",
    client_secret: "",
    secretConfigured: false,
    scopes: "openid profile email",
    split_scalar_claims_on_comma: false,
    redirect_path: "",
    tenant_id: "",
  };
}

function defaultOAuthForm(): EditableOAuthConfiguration {
  return {
    enabled: false,
    login_path: "/api/user/oauth2/login",
    callback_path: "/api/user/oauth2/callback",
    redirect_base_url: "",
    auto_create_users: false,
    google: defaultProvider(),
    microsoft: defaultProvider(),
    jumpcloud: { ...defaultProvider(), token_endpoint_auth_method: "client_secret_basic" },
    generic_providers: [],
    casbin_model: "",
    casbin_policy: "",
    group_role_mappings: [],
  };
}

function toSsoEditable(settings: SsoConfiguration): EditableSsoConfiguration {
  return {
    enabled: settings.enabled,
    login_path: settings.login_path,
    login_button_text: settings.login_button_text,
    provider_login_url: settings.provider_login_url ?? "",
    provider_redirect_param: settings.provider_redirect_param ?? "redirect",
    auto_create_users: settings.auto_create_users,
    role_claims: (settings.role_claims ?? []).join(", "),
    providers: (settings.providers ?? []).map((provider) => toEditableProvider(provider)),
  };
}

function toSsoPayload(settings: EditableSsoConfiguration): SsoConfiguration {
  const sanitizeOptional = (value: string) => {
    const trimmed = value.trim();
    return trimmed.length > 0 ? trimmed : null;
  };

  return {
    enabled: settings.enabled,
    login_path: settings.login_path.trim() || "/api/user/sso/login",
    login_button_text: settings.login_button_text.trim() || "Sign in with SSO",
    provider_login_url: sanitizeOptional(settings.provider_login_url),
    provider_redirect_param: sanitizeOptional(settings.provider_redirect_param ?? "redirect"),
    auto_create_users: settings.auto_create_users,
    role_claims: settings.role_claims
      .split(/[\s,]+/)
      .map((r) => r.trim())
      .filter((r) => r.length > 0),
    providers: settings.providers.map((provider) => toProviderPayload(provider)),
  };
}

function toEditableProvider(provider: OidcProviderConfig): EditableOidcProvider {
  return {
    id: generateId(),
    name: provider.name,
    issuer: provider.issuer,
    audience: provider.audience,
    jwks_url: provider.jwks_url ?? "",
    token_source: toEditableTokenSource(provider.token_source),
    subject_claim: provider.subject_claim ?? "",
    email_claim: provider.email_claim ?? "",
    display_name_claim: provider.display_name_claim ?? "",
    role_claims: (provider.role_claims ?? []).join(", "),
  };
}

function toEditableTokenSource(source: TokenSource): EditableTokenSource {
  if (source.kind === "cookie") {
    return { kind: "cookie", name: source.name };
  }
  return {
    kind: "header",
    name: source.name,
    prefix: source.prefix ?? "",
  };
}

function toProviderPayload(provider: EditableOidcProvider): OidcProviderConfig {
  const sanitizeOptional = (value: string) => {
    const trimmed = value.trim();
    return trimmed.length > 0 ? trimmed : null;
  };

  const token_source: TokenSource =
    provider.token_source.kind === "cookie"
      ? { kind: "cookie", name: provider.token_source.name.trim() }
      : {
          kind: "header",
          name: provider.token_source.name.trim(),
          prefix: sanitizeOptional(provider.token_source.prefix ?? ""),
        };

  return {
    name: provider.name.trim(),
    issuer: provider.issuer.trim(),
    audience: provider.audience.trim(),
    jwks_url: sanitizeOptional(provider.jwks_url),
    token_source,
    subject_claim: sanitizeOptional(provider.subject_claim),
    email_claim: sanitizeOptional(provider.email_claim),
    display_name_claim: sanitizeOptional(provider.display_name_claim),
    role_claims: provider.role_claims
      .split(/[\s,]+/)
      .map((role) => role.trim())
      .filter((role) => role.length > 0),
  };
}

function toOAuthEditable(settings: OAuth2Configuration): EditableOAuthConfiguration {
  const form = defaultOAuthForm();
  form.enabled = settings.enabled;
  form.login_path = settings.login_path;
  form.callback_path = settings.callback_path;
  form.redirect_base_url = settings.redirect_base_url ?? "";
  form.auto_create_users = settings.auto_create_users;

  if (settings.google) {
    form.google.enabled = true;
    form.google.client_id = settings.google.client_id;
    form.google.secretConfigured = settings.google.client_secret_configured;
    form.google.scopes = settings.google.scopes.join(" ");
    form.google.split_scalar_claims_on_comma = settings.google.split_scalar_claims_on_comma ?? false;
    form.google.redirect_path = settings.google.redirect_path ?? "";
  }

  if (settings.microsoft) {
    form.microsoft.enabled = true;
    form.microsoft.client_id = settings.microsoft.client_id;
    form.microsoft.secretConfigured = settings.microsoft.client_secret_configured;
    form.microsoft.scopes = settings.microsoft.scopes.join(" ");
    form.microsoft.split_scalar_claims_on_comma = settings.microsoft.split_scalar_claims_on_comma ?? false;
    form.microsoft.redirect_path = settings.microsoft.redirect_path ?? "";
    form.microsoft.tenant_id = settings.microsoft.tenant_id ?? "";
  }

  if (settings.jumpcloud) {
    form.jumpcloud.enabled = true;
    form.jumpcloud.client_id = settings.jumpcloud.client_id;
    form.jumpcloud.secretConfigured = settings.jumpcloud.client_secret_configured;
    form.jumpcloud.scopes = settings.jumpcloud.scopes.join(" ");
    form.jumpcloud.split_scalar_claims_on_comma = settings.jumpcloud.split_scalar_claims_on_comma ?? false;
    form.jumpcloud.redirect_path = settings.jumpcloud.redirect_path ?? "";
    form.jumpcloud.token_endpoint_auth_method =
      settings.jumpcloud.token_endpoint_auth_method ?? "client_secret_basic";
  }

  form.generic_providers = (settings.generic_providers ?? []).map((provider) => ({
    ...defaultGenericProvider(),
    ...provider,
    rowId: generateId(),
    client_secret: "",
    tenant_id: provider.tenant_id ?? undefined,
    secretConfigured: provider.client_secret_configured,
    scopes: provider.scopes.join(" "),
    trusted_audiences: [...(provider.trusted_audiences ?? [])],
    split_scalar_claims_on_comma: provider.split_scalar_claims_on_comma ?? false,
    redirect_path: provider.redirect_path ?? "",
    authorization_url: provider.endpoints?.authorization_url ?? "",
    token_url: provider.endpoints?.token_url ?? "",
    jwks_url: provider.endpoints?.jwks_url ?? "",
  }));
  form.casbin_model = settings.casbin?.model ?? "";
  form.casbin_policy = settings.casbin?.policy ?? "";

  availableRoles.value = settings.available_roles ?? [];

  form.group_role_mappings = settings.group_role_mappings.map((mapping) => ({
    id: generateId(),
    provider: mapping.provider,
    group: mapping.group,
    rolesText: mapping.roles.join(", "),
  }));

  return form;
}

function toOAuthPayload(settings: EditableOAuthConfiguration): OAuth2UpdatePayload {
  const sanitizeOptional = (value: string) => {
    const trimmed = value.trim();
    return trimmed.length > 0 ? trimmed : null;
  };

  const sanitizeScopes = (value: string) => {
    const tokens = value
      .split(/[\s,]+/)
      .map((scope) => scope.trim())
      .filter((scope) => scope);
    return tokens.length > 0 ? tokens : ["openid", "profile", "email"];
  };

  const google = settings.google.enabled
    ? {
        client_id: settings.google.client_id.trim(),
        client_secret: settings.google.client_secret.trim()
          ? settings.google.client_secret.trim()
          : settings.google.secretConfigured
            ? null
            : null,
        scopes: sanitizeScopes(settings.google.scopes),
        split_scalar_claims_on_comma: settings.google.split_scalar_claims_on_comma,
        redirect_path: sanitizeOptional(settings.google.redirect_path),
      }
    : null;

  const microsoft = settings.microsoft.enabled
    ? {
        client_id: settings.microsoft.client_id.trim(),
        client_secret: settings.microsoft.client_secret.trim()
          ? settings.microsoft.client_secret.trim()
          : settings.microsoft.secretConfigured
            ? null
            : null,
        scopes: sanitizeScopes(settings.microsoft.scopes),
        split_scalar_claims_on_comma: settings.microsoft.split_scalar_claims_on_comma,
        redirect_path: sanitizeOptional(settings.microsoft.redirect_path),
        tenant_id: sanitizeOptional(settings.microsoft.tenant_id ?? ""),
      }
    : null;

  const jumpcloud =
    settings.jumpcloud.enabled && !customJumpCloudExists.value
      ? {
          client_id: settings.jumpcloud.client_id.trim(),
          client_secret: settings.jumpcloud.client_secret.trim() || null,
          scopes: sanitizeScopes(settings.jumpcloud.scopes),
          split_scalar_claims_on_comma: settings.jumpcloud.split_scalar_claims_on_comma,
          redirect_path: sanitizeOptional(settings.jumpcloud.redirect_path),
          token_endpoint_auth_method:
            settings.jumpcloud.token_endpoint_auth_method ?? "client_secret_basic",
        }
      : null;

  const filteredMappings: OAuth2GroupRoleMapping[] = settings.group_role_mappings
    .map((mapping) => {
      const roles = mapping.rolesText
        .split(/[\s,]+/)
        .map((role) => role.trim())
        .filter((role) => role);
      return {
        provider: mapping.provider,
        group: mapping.group.trim(),
        roles,
      };
    })
    .filter((mapping) => mapping.group.length > 0 && mapping.roles.length > 0)
    .map((mapping) => ({
      ...mapping,
      roles: Array.from(new Set(mapping.roles)),
    }));

  return {
    enabled: settings.enabled,
    login_path: settings.login_path.trim() || "/api/user/oauth2/login",
    callback_path: settings.callback_path.trim() || "/api/user/oauth2/callback",
    redirect_base_url: sanitizeOptional(settings.redirect_base_url),
    auto_create_users: settings.auto_create_users,
    google,
    microsoft,
    jumpcloud,
    generic_providers: settings.generic_providers.map((provider) => ({
      id: provider.id.trim(),
      display_name: provider.display_name.trim(),
      enabled: provider.enabled,
      issuer: provider.issuer.trim(),
      client_id: provider.client_id.trim(),
      // Audience IDs are exact strings; blank rows are empty editor slots, not IDs.
      trusted_audiences: provider.trusted_audiences.filter(
        (audience) => audience.length > 0,
      ),
      client_secret: provider.client_secret || null,
      scopes: sanitizeScopes(provider.scopes),
      split_scalar_claims_on_comma: provider.split_scalar_claims_on_comma,
      redirect_path: sanitizeOptional(provider.redirect_path),
      token_endpoint_auth_method: provider.token_endpoint_auth_method,
      id_token_signing_alg: "RS256",
      endpoints:
        provider.authorization_url || provider.token_url || provider.jwks_url
          ? {
              authorization_url: provider.authorization_url.trim(),
              token_url: provider.token_url.trim(),
              jwks_url: provider.jwks_url.trim(),
            }
          : null,
    })),
    casbin:
      settings.casbin_model.trim() || settings.casbin_policy.trim()
        ? {
            model: settings.casbin_model.trim(),
            policy: settings.casbin_policy.trim(),
          }
        : null,
    group_role_mappings: filteredMappings,
  };
}

function addTrustedAudience(provider: EditableGenericProvider) {
  provider.trusted_audiences.push("");
}

function removeTrustedAudience(provider: EditableGenericProvider, index: number) {
  provider.trusted_audiences.splice(index, 1);
}

function defaultGenericProvider(): EditableGenericProvider {
  return {
    ...defaultProvider(),
    enabled: true,
    rowId: generateId(),
    id: "",
    display_name: "",
    issuer: "",
    trusted_audiences: [],
    authorization_url: "",
    token_url: "",
    jwks_url: "",
    token_endpoint_auth_method: "client_secret_basic",
    id_token_signing_alg: "RS256",
  };
}

function addGenericProvider() {
  oauthForm.value.generic_providers.push(defaultGenericProvider());
}

function removeGenericProvider(rowId: string) {
  const removed = oauthForm.value.generic_providers.find((provider) => provider.rowId === rowId);
  if (removed) {
    oauthForm.value.group_role_mappings = oauthForm.value.group_role_mappings.filter(
      (mapping) => mapping.provider !== removed.id,
    );
  }
  oauthForm.value.generic_providers = oauthForm.value.generic_providers.filter(
    (provider) => provider.rowId !== rowId,
  );
}

function addGroupMapping() {
  oauthForm.value.group_role_mappings.push({
    id: generateId(),
    provider: "microsoft",
    group: "",
    rolesText: "",
  });
}

function removeGroupMapping(id: string) {
  oauthForm.value.group_role_mappings = oauthForm.value.group_role_mappings.filter(
    (mapping) => mapping.id !== id,
  );
}

function addOidcProvider() {
  ssoForm.value.providers.push(defaultOidcProvider());
}

function removeOidcProvider(id: string) {
  ssoForm.value.providers = ssoForm.value.providers.filter((provider) => provider.id !== id);
}
</script>

<template>
  <main class="systemSettings">
    <FloatingErrorBanner
      :visible="errorBanner.visible"
      :title="errorBanner.title"
      :message="errorBanner.message"
      @close="resetError" />
    <h1>Single Sign On</h1>

    <section class="card">
      <header>
        <h2>Single Sign On</h2>
        <p>
          Configure how Pkgly integrates with an upstream SSO proxy. Changes apply immediately and
          will affect the login screen.
        </p>
      </header>
      <SpinnerElement v-if="ssoLoading" />
      <form
        v-else
        class="ssoForm"
        @submit.prevent="saveSsoSettings">
        <SwitchInput
          id="sso-enabled"
          v-model="ssoForm.enabled">
          Enable SSO
          <template #comment>
            When disabled, Pkgly hides the SSO button but keeps your saved configuration.
          </template>
        </SwitchInput>

        <div class="grid">
          <TextInput
            id="sso-login-path"
            v-model="ssoForm.login_path"
            autocomplete="off"
            required>
            Pkgly SSO endpoint
          </TextInput>

          <TextInput
            id="sso-button-text"
            v-model="ssoForm.login_button_text"
            autocomplete="off"
            required>
            Login button text
          </TextInput>

          <TextInput
            id="sso-provider-url"
            v-model="ssoForm.provider_login_url"
            autocomplete="off"
            placeholder="https://example.com/login">
            Identity provider login URL
          </TextInput>

          <TextInput
            id="sso-provider-param"
            v-model="ssoForm.provider_redirect_param"
            :disabled="!providerConfigured"
            autocomplete="off"
            placeholder="redirect_url">
            Provider redirect parameter
          </TextInput>
        </div>

        <SwitchInput
          id="sso-auto-create"
          v-model="ssoForm.auto_create_users">
          Auto-create users
          <template #comment>
            Create new Pkgly accounts automatically when someone signs in for the first time.
          </template>
        </SwitchInput>

        <TextInput
          id="sso-role-claims"
          v-model="ssoForm.role_claims"
          autocomplete="off"
          placeholder="roles groups">
          Role claim keys (comma/space separated)
        </TextInput>

        <div class="providerSection">
          <header class="providerSection__header">
            <div class="providerSection__title">
              <h3>OIDC / JWT Providers (JWKS)</h3>
              <p class="hint">Tokens are validated against each provider until one succeeds.</p>
            </div>
            <v-btn
              variant="outlined"
              color="primary"
              :disabled="!ssoForm.enabled"
              prepend-icon="mdi-plus"
              @click.prevent="addOidcProvider">
              Add provider
            </v-btn>
          </header>

          <div
            v-if="ssoForm.providers.length === 0"
            class="emptyState">
            No OIDC providers configured yet.
          </div>

          <div
            v-for="provider in ssoForm.providers"
            :key="provider.id"
            class="oidcProvider">
            <div class="grid">
              <TextInput
                :id="`oidc-name-${provider.id}`"
                v-model="provider.name"
                :disabled="!ssoForm.enabled"
                autocomplete="off"
                required>
                Provider name
              </TextInput>

              <TextInput
                :id="`oidc-issuer-${provider.id}`"
                v-model="provider.issuer"
                :disabled="!ssoForm.enabled"
                autocomplete="off"
                placeholder="https://issuer.example.com"
                required>
                Issuer (iss)
              </TextInput>

              <TextInput
                :id="`oidc-aud-${provider.id}`"
                v-model="provider.audience"
                :disabled="!ssoForm.enabled"
                autocomplete="off"
                placeholder="client-id or aud"
                required>
                Audience (aud)
              </TextInput>

              <TextInput
                :id="`oidc-jwks-${provider.id}`"
                v-model="provider.jwks_url"
                :disabled="!ssoForm.enabled"
                autocomplete="off"
                placeholder="https://issuer/.well-known/jwks.json">
                JWKS URL (optional)
              </TextInput>

              <label class="tokenSource">
                Token source
                <select
                  v-model="provider.token_source.kind"
                  :disabled="!ssoForm.enabled">
                  <option value="header">Header</option>
                  <option value="cookie">Cookie</option>
                </select>
              </label>

              <TextInput
                :id="`oidc-token-name-${provider.id}`"
                v-model="provider.token_source.name"
                :disabled="!ssoForm.enabled"
                autocomplete="off"
                placeholder="Authorization or Cf-Access-Jwt-Assertion"
                required>
                Token {{ provider.token_source.kind === "cookie" ? "cookie" : "header" }} name
              </TextInput>

              <TextInput
                v-if="provider.token_source.kind === 'header'"
                :id="`oidc-token-prefix-${provider.id}`"
                v-model="provider.token_source.prefix"
                :disabled="!ssoForm.enabled"
                autocomplete="off"
                placeholder="Bearer ">
                Header prefix (optional)
              </TextInput>

              <TextInput
                :id="`oidc-subject-${provider.id}`"
                v-model="provider.subject_claim"
                :disabled="!ssoForm.enabled"
                autocomplete="off"
                placeholder="preferred_username">
                Subject claim override (optional)
              </TextInput>

              <TextInput
                :id="`oidc-email-${provider.id}`"
                v-model="provider.email_claim"
                :disabled="!ssoForm.enabled"
                autocomplete="off"
                placeholder="email">
                Email claim override (optional)
              </TextInput>

              <TextInput
                :id="`oidc-display-${provider.id}`"
                v-model="provider.display_name_claim"
                :disabled="!ssoForm.enabled"
                autocomplete="off"
                placeholder="name">
                Display name claim override (optional)
              </TextInput>

              <TextInput
                :id="`oidc-roles-${provider.id}`"
                v-model="provider.role_claims"
                :disabled="!ssoForm.enabled"
                autocomplete="off"
                placeholder="roles, groups">
                Role claim keys (comma/space separated)
              </TextInput>
            </div>

            <div class="providerActions">
              <v-btn
                variant="text"
                color="error"
                :disabled="!ssoForm.enabled"
                prepend-icon="mdi-delete"
                @click.prevent="removeOidcProvider(provider.id)">
                Remove provider
              </v-btn>
            </div>
          </div>
        </div>

        <footer class="actions">
          <SubmitButton
            :block="false"
            :disabled="!hasSsoChanges || ssoSaving"
            :loading="ssoSaving"
            prepend-icon="mdi-content-save"
            title="Save SSO configuration">
            Save
          </SubmitButton>
          <span class="actions__spacer" />
          <v-btn
            variant="outlined"
            color="primary"
            :disabled="ssoSaving"
            @click="resetSsoSettings">
            Reset to Defaults
          </v-btn>
        </footer>
      </form>
    </section>

    <section class="card">
      <header>
        <h2>OAuth2 Providers</h2>
        <p>
          Configure direct OIDC, Google, or Microsoft sign-in and map external groups to Pkgly
          roles.
        </p>
      </header>
      <SpinnerElement v-if="oauthLoading" />
      <form
        v-else
        class="oauthForm"
        @submit.prevent="saveOAuthSettings">
        <SwitchInput
          id="oauth-enabled"
          v-model="oauthForm.enabled">
          Enable OAuth2
          <template #comment>
            When disabled, provider-specific buttons are hidden from the login screen.
          </template>
        </SwitchInput>

        <div class="grid">
          <TextInput
            id="oauth-login-path"
            v-model="oauthForm.login_path"
            autocomplete="off"
            required>
            OAuth2 login endpoint
          </TextInput>

          <TextInput
            id="oauth-callback-path"
            v-model="oauthForm.callback_path"
            autocomplete="off"
            required>
            OAuth2 callback endpoint
          </TextInput>

          <TextInput
            id="oauth-base-url"
            v-model="oauthForm.redirect_base_url"
            autocomplete="off"
            placeholder="https://repo.example.com">
            Redirect base URL (optional)
          </TextInput>
        </div>

        <SwitchInput
          id="oauth-auto-create"
          v-model="oauthForm.auto_create_users">
          Auto-create users
          <template #comment>
            Provision Pkgly accounts the first time someone signs in via OAuth2.
          </template>
        </SwitchInput>

        <div class="casbinEditors">
          <section class="casbin-block">
            <label
              class="casbin-block__title"
              for="casbin-model"
              >Casbin model</label
            >
            <textarea
              id="casbin-model"
              v-model="oauthForm.casbin_model"
              class="casbin-block__editor"
              :disabled="!oauthForm.enabled"
              rows="8" />
          </section>
          <section class="casbin-block">
            <label
              class="casbin-block__title"
              for="casbin-policy"
              >Casbin policy</label
            >
            <textarea
              id="casbin-policy"
              v-model="oauthForm.casbin_policy"
              class="casbin-block__editor"
              :disabled="!oauthForm.enabled"
              rows="8" />
          </section>
        </div>

        <div class="providerSection">
          <header class="providerSection__header">
            <div class="providerSection__title">
              <h3>Google</h3>
              <SwitchInput
                id="google-enabled"
                class="providerSection__toggle"
                v-model="oauthForm.google.enabled"
                :disabled="!oauthForm.enabled"
                aria-label="Enable Google login" />
            </div>
          </header>
          <div class="grid">
            <TextInput
              id="google-client-id"
              v-model="oauthForm.google.client_id"
              :disabled="!oauthForm.enabled || !oauthForm.google.enabled"
              autocomplete="off">
              Client ID
            </TextInput>
            <PasswordInput
              id="google-client-secret"
              v-model="oauthForm.google.client_secret"
              :disabled="!oauthForm.enabled || !oauthForm.google.enabled"
              autocomplete="off"
              placeholder="Leave blank to keep existing"
              aria-label="Google client secret">
              Client secret
            </PasswordInput>
            <TextInput
              id="google-scopes"
              v-model="oauthForm.google.scopes"
              :disabled="!oauthForm.enabled || !oauthForm.google.enabled"
              autocomplete="off">
              Scopes (space or comma separated)
            </TextInput>
            <label>
              <input
                v-model="oauthForm.google.split_scalar_claims_on_comma"
                data-testid="google-split-claims"
                :disabled="!oauthForm.enabled || !oauthForm.google.enabled"
                type="checkbox" />
              Split scalar groups and roles on commas only if names cannot contain commas
            </label>
            <TextInput
              id="google-redirect"
              v-model="oauthForm.google.redirect_path"
              :disabled="!oauthForm.enabled || !oauthForm.google.enabled"
              autocomplete="off"
              placeholder="/api/user/oauth2/callback">
              Redirect path override (optional)
            </TextInput>
          </div>
          <p
            v-if="oauthForm.google.secretConfigured && oauthForm.enabled"
            class="hint">
            Secret stored on server. Provide a new value to rotate it.
          </p>
        </div>

        <div class="providerSection">
          <header class="providerSection__header">
            <div class="providerSection__title">
              <h3>Microsoft Entra ID</h3>
              <SwitchInput
                id="microsoft-enabled"
                class="providerSection__toggle"
                v-model="oauthForm.microsoft.enabled"
                :disabled="!oauthForm.enabled"
                aria-label="Enable Microsoft login" />
            </div>
          </header>
          <div class="grid">
            <TextInput
              id="microsoft-client-id"
              v-model="oauthForm.microsoft.client_id"
              :disabled="!oauthForm.enabled || !oauthForm.microsoft.enabled"
              autocomplete="off">
              Client ID
            </TextInput>
            <PasswordInput
              id="microsoft-client-secret"
              v-model="oauthForm.microsoft.client_secret"
              :disabled="!oauthForm.enabled || !oauthForm.microsoft.enabled"
              autocomplete="off"
              placeholder="Leave blank to keep existing"
              aria-label="Microsoft client secret">
              Client secret
            </PasswordInput>
            <TextInput
              id="microsoft-tenant-id"
              v-model="oauthForm.microsoft.tenant_id"
              :disabled="!oauthForm.enabled || !oauthForm.microsoft.enabled"
              autocomplete="off"
              placeholder="common">
              Tenant ID (optional)
            </TextInput>
            <TextInput
              id="microsoft-scopes"
              v-model="oauthForm.microsoft.scopes"
              :disabled="!oauthForm.enabled || !oauthForm.microsoft.enabled"
              autocomplete="off">
              Scopes (space or comma separated)
            </TextInput>
            <label>
              <input
                v-model="oauthForm.microsoft.split_scalar_claims_on_comma"
                data-testid="microsoft-split-claims"
                :disabled="!oauthForm.enabled || !oauthForm.microsoft.enabled"
                type="checkbox" />
              Split scalar groups and roles on commas only if names cannot contain commas
            </label>
            <TextInput
              id="microsoft-redirect"
              v-model="oauthForm.microsoft.redirect_path"
              :disabled="!oauthForm.enabled || !oauthForm.microsoft.enabled"
              autocomplete="off"
              placeholder="/api/user/oauth2/callback">
              Redirect path override (optional)
            </TextInput>
          </div>
          <p
            v-if="oauthForm.microsoft.secretConfigured && oauthForm.enabled"
            class="hint">
            Secret stored on server. Provide a new value to rotate it.
          </p>
        </div>

        <div class="providerSection" data-testid="jumpcloud-section">
          <header class="providerSection__header">
            <div class="providerSection__title">
              <h3>JumpCloud</h3>
              <SwitchInput
                id="jumpcloud-enabled"
                class="providerSection__toggle"
                v-model="oauthForm.jumpcloud.enabled"
                :disabled="!oauthForm.enabled || customJumpCloudExists"
                aria-label="Enable JumpCloud login" />
            </div>
          </header>
          <p
            v-if="customJumpCloudExists"
            class="hint"
            data-testid="jumpcloud-custom-hint">
            A custom provider below uses the ID jumpcloud. Removing it deletes its group mappings.
            To switch, record the mappings first, remove the custom provider, then enable this card
            and re-create the mappings under JumpCloud.
          </p>
          <div class="grid">
            <TextInput
              id="jumpcloud-client-id"
              v-model="oauthForm.jumpcloud.client_id"
              :disabled="!oauthForm.enabled || !oauthForm.jumpcloud.enabled"
              autocomplete="off">
              Client ID
            </TextInput>
            <PasswordInput
              id="jumpcloud-client-secret"
              v-model="oauthForm.jumpcloud.client_secret"
              :disabled="!oauthForm.enabled || !oauthForm.jumpcloud.enabled"
              autocomplete="off"
              placeholder="Leave blank to keep existing"
              aria-label="JumpCloud client secret">
              Client secret
            </PasswordInput>
            <TextInput
              id="jumpcloud-scopes"
              v-model="oauthForm.jumpcloud.scopes"
              :disabled="!oauthForm.enabled || !oauthForm.jumpcloud.enabled"
              autocomplete="off">
              Scopes (space or comma separated)
            </TextInput>
            <label>
              <input
                v-model="oauthForm.jumpcloud.split_scalar_claims_on_comma"
                data-testid="jumpcloud-split-claims"
                :disabled="!oauthForm.enabled || !oauthForm.jumpcloud.enabled"
                type="checkbox" />
              Split scalar groups and roles on commas only if names cannot contain commas
            </label>
            <TextInput
              id="jumpcloud-redirect"
              v-model="oauthForm.jumpcloud.redirect_path"
              :disabled="!oauthForm.enabled || !oauthForm.jumpcloud.enabled"
              autocomplete="off"
              placeholder="/api/user/oauth2/callback">
              Redirect path override (optional)
            </TextInput>
            <v-select
              id="jumpcloud-client-authentication"
              data-testid="jumpcloud-client-authentication"
              v-model="oauthForm.jumpcloud.token_endpoint_auth_method"
              :disabled="!oauthForm.enabled || !oauthForm.jumpcloud.enabled"
              label="Client authentication"
              :items="[
                { title: 'HTTP Basic', value: 'client_secret_basic' },
                { title: 'Request body', value: 'client_secret_post' },
              ]"
              variant="outlined"
              density="comfortable" />
          </div>
          <p
            v-if="oauthForm.jumpcloud.secretConfigured && oauthForm.enabled"
            class="hint">
            Secret stored on server. Provide a new value to rotate it.
          </p>
        </div>

        <section class="providerSection genericProviders">
          <header class="providerSection__header">
            <h3>Custom OIDC providers</h3>
            <p class="hint">Enter the issuer URL, client credentials, and endpoints.</p>
            <v-btn
              data-testid="add-generic-provider"
              variant="outlined"
              color="primary"
              block
              prepend-icon="mdi-plus"
              @click="addGenericProvider">
              Add provider
            </v-btn>
          </header>
          <div
            v-for="provider in oauthForm.generic_providers"
            :key="provider.rowId"
            class="oidcProvider">
            <SwitchInput
              :id="`generic-enabled-${provider.rowId}`"
              v-model="provider.enabled"
              >Enable provider</SwitchInput
            >
            <div class="grid">
              <TextInput
                :id="`generic-id-${provider.rowId}`"
                data-testid="generic-id"
                v-model="provider.id"
                >Provider ID</TextInput
              >
              <TextInput
                :id="`generic-name-${provider.rowId}`"
                data-testid="generic-name"
                v-model="provider.display_name"
                >Login button label</TextInput
              >
              <TextInput
                :id="`generic-issuer-${provider.rowId}`"
                data-testid="generic-issuer"
                v-model="provider.issuer"
                >Issuer URL</TextInput
              >
              <TextInput
                :id="`generic-client-${provider.rowId}`"
                data-testid="generic-client-id"
                v-model="provider.client_id"
                >Client ID</TextInput
              >
              <PasswordInput
                :id="`generic-secret-${provider.rowId}`"
                data-testid="generic-secret"
                v-model="provider.client_secret"
                autocomplete="new-password"
                :placeholder="
                  mustReenterGenericSecret(provider)
                    ? 'Re-enter the client secret'
                    : provider.secretConfigured
                      ? 'Leave blank to keep the current secret'
                      : 'Client secret'
                "
                >Client secret</PasswordInput
              >
              <TextInput
                :id="`generic-scopes-${provider.rowId}`"
                v-model="provider.scopes"
                >Scopes</TextInput
              >
              <div class="trustedAudiences">
                <span class="trustedAudiences__label">Trusted audiences</span>
                <div
                  v-for="(_, index) in provider.trusted_audiences"
                  :key="index"
                  class="trustedAudienceRow">
                  <TextInput
                    :id="`generic-trusted-audience-${provider.rowId}-${index}`"
                    data-testid="generic-trusted-audience"
                    v-model="provider.trusted_audiences[index]"
                    autocomplete="off"
                    placeholder="Audience ID"
                    >Audience {{ index + 1 }}</TextInput
                  >
                  <v-btn
                    variant="text"
                    color="error"
                    prepend-icon="mdi-delete"
                    :data-testid="`remove-generic-trusted-audience-${index}`"
                    @click="removeTrustedAudience(provider, index)">
                    Remove
                  </v-btn>
                </div>
                <v-btn
                  data-testid="add-generic-trusted-audience"
                  type="button"
                  variant="outlined"
                  color="primary"
                  prepend-icon="mdi-plus"
                  @click="addTrustedAudience(provider)">
                  Add audience
                </v-btn>
              </div>
              <label>
                <input
                  v-model="provider.split_scalar_claims_on_comma"
                  data-testid="generic-split-claims"
                  type="checkbox" />
                Split scalar groups and roles on commas only if names cannot contain commas
              </label>
              <TextInput
                :id="`generic-callback-${provider.rowId}`"
                v-model="provider.redirect_path"
                placeholder="/api/user/oauth2/callback"
                >Callback override (optional)</TextInput
              >
              <v-select
                :id="`generic-client-authentication-${provider.rowId}`"
                data-testid="generic-client-authentication"
                v-model="provider.token_endpoint_auth_method"
                label="Client authentication"
                :items="[
                  { title: 'HTTP Basic', value: 'client_secret_basic' },
                  { title: 'Request body', value: 'client_secret_post' },
                ]"
                variant="outlined"
                density="comfortable" />
            </div>
            <p class="hint">
              Multi-audience tokens require the client ID plus every trusted extra audience.
              Zitadel deployments must list the project ID and any other audience IDs Zitadel
              emits for this client. Entries are saved exactly as entered.
            </p>
            <div>
              <v-btn
                data-testid="discover-generic-endpoints"
                type="button"
                variant="outlined"
                color="primary"
                :disabled="
                  !provider.issuer.trim() || oauthSaving || discoveringProviders.has(provider.rowId)
                "
                :loading="discoveringProviders.has(provider.rowId)"
                @click="discoverGenericEndpoints(provider)">
                Fetch endpoints from issuer
              </v-btn>
              <p class="hint">Review the URLs before you save.</p>
            </div>
            <div class="grid">
              <TextInput
                :id="'generic-auth-' + provider.rowId"
                data-testid="generic-auth-url"
                v-model="provider.authorization_url"
                :disabled="discoveringProviders.has(provider.rowId)"
                :required="provider.enabled"
                >Authorization URL</TextInput
              >
              <TextInput
                :id="'generic-token-' + provider.rowId"
                data-testid="generic-token-url"
                v-model="provider.token_url"
                :disabled="discoveringProviders.has(provider.rowId)"
                :required="provider.enabled"
                >Token URL</TextInput
              >
              <TextInput
                :id="'generic-jwks-' + provider.rowId"
                data-testid="generic-jwks-url"
                v-model="provider.jwks_url"
                :disabled="discoveringProviders.has(provider.rowId)"
                :required="provider.enabled"
                >Signing key URL</TextInput
              >
            </div>
            <div class="providerActions">
              <v-btn
                variant="text"
                color="error"
                prepend-icon="mdi-delete"
                @click="removeGenericProvider(provider.rowId)">
                Remove provider
              </v-btn>
            </div>
          </div>
        </section>

        <section class="providerSection roleMappings">
          <header class="providerSection__header">
            <h3>Group to role mappings</h3>
            <p>
              Map provider group or role claims to Pkgly Casbin roles. Roles are comma separated.
            </p>
            <v-btn
              variant="outlined"
              color="primary"
              block
              :disabled="!oauthForm.enabled"
              prepend-icon="mdi-plus"
              @click="addGroupMapping">
              Add mapping
            </v-btn>
          </header>
          <div
            v-if="oauthForm.group_role_mappings.length === 0"
            class="emptyState">
            No mappings configured yet.
          </div>
          <div
            v-for="mapping in oauthForm.group_role_mappings"
            :key="mapping.id"
            class="roleMapping">
            <div class="mappingRow">
              <v-select
                :id="`mapping-provider-${mapping.id}`"
                data-testid="mapping-provider"
                v-model="mapping.provider"
                label="Provider"
                :items="mappingProviderOptions"
                variant="outlined"
                density="comfortable" />
              <TextInput
                :id="`mapping-group-${mapping.id}`"
                v-model="mapping.group"
                autocomplete="off"
                required>
                Group or role ID
              </TextInput>
              <TextInput
                :id="`mapping-roles-${mapping.id}`"
                v-model="mapping.rolesText"
                :list="roleOptionsId"
                autocomplete="off"
                placeholder="read/write, admin">
                Pkgly roles (comma separated)
              </TextInput>
            </div>
            <div class="providerActions">
              <v-btn
                variant="text"
                color="error"
                :disabled="!oauthForm.enabled"
                prepend-icon="mdi-delete"
                @click="removeGroupMapping(mapping.id)">
                Remove
              </v-btn>
            </div>
          </div>
        </section>

        <footer class="actions">
          <SubmitButton
            :block="false"
            :disabled="!hasOAuthChanges || oauthSaving || discoveringProviders.size > 0"
            :loading="oauthSaving"
            prepend-icon="mdi-content-save"
            title="Save OAuth2 configuration">
            Save
          </SubmitButton>
          <span class="actions__spacer" />
          <v-btn
            variant="outlined"
            color="primary"
            :disabled="oauthSaving"
            @click="resetOAuthSettings">
            Reset to Saved Values
          </v-btn>
        </footer>
        <datalist :id="roleOptionsId">
          <option
            v-for="role in availableRoles"
            :key="role"
            :value="role" />
        </datalist>
      </form>
    </section>
  </main>
</template>

<style scoped lang="scss">
@use "./systemSettings.scss";

.ssoForm,
.oauthForm {
  display: flex;
  flex-direction: column;
  gap: 1.5rem;
}

.oidcProvider,
.roleMapping {
  border: 1px dashed var(--nr-border-color);
  border-radius: var(--nr-radius-md);
  padding: 0.75rem;
  background: var(--nr-surface);
}

.tokenSource {
  display: flex;
  flex-direction: column;
  gap: 0.25rem;
  font-weight: 600;
}

.tokenSource select {
  padding: 0.5rem;
  border-radius: var(--nr-radius-sm);
  border: 1px solid var(--nr-input-border);
  background: var(--nr-input-background);
}

.providerActions {
  display: flex;
  justify-content: flex-end;
  margin-top: 0.5rem;
}

.trustedAudiences {
  display: flex;
  flex-direction: column;
  gap: 0.5rem;
  margin-top: 0.5rem;
}

.trustedAudiences__label {
  font-weight: 600;
}

.trustedAudienceRow {
  display: grid;
  grid-template-columns: minmax(0, 1fr) auto;
  gap: 0.5rem;
  align-items: center;
}

.providerSection__toggle {
  margin: 0;
}

.providerSection__toggle :deep(.v-switch) {
  margin: 0;
}

.casbinEditors {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(280px, 1fr));
  gap: 1.25rem;
}

.casbin-block {
  display: flex;
  flex-direction: column;
  gap: 0.5rem;
}

.casbin-block__title {
  margin: 0;
  font-size: 1rem;
  font-weight: 600;
}

.casbin-block__editor {
  width: 100%;
  min-height: 200px;
  resize: vertical;
  padding: 0.75rem;
  border-radius: var(--nr-radius-md);
  border: 1px solid var(--nr-border-color);
  background: var(--nr-surface-variant);
  color: var(--nr-text-primary);
  font-family: var(--nr-font-family-mono);
  font-size: 0.8125rem;

  &:focus-visible {
    outline: none;
    border-color: var(--nr-input-border-hover);
    box-shadow: var(--nr-focus-ring);
  }
}

.roleMapping .mappingRow {
  grid-template-columns: repeat(auto-fit, minmax(min(100%, 220px), 1fr));
  align-items: start;
}

.roles-field {
  display: flex;
  gap: 0.75rem;
  align-items: center;
}

.group-mappings > .v-btn {
  align-self: flex-start;
}

@media (max-width: 720px) {
  .roles-field {
    flex-direction: column;
    align-items: stretch;
  }
}
</style>
