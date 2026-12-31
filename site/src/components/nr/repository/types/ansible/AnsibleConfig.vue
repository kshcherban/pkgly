<!-- ABOUTME: Renders hosted and proxy Ansible repository configuration forms. -->
<!-- ABOUTME: Saves validated overwrite and upstream route settings through the repository API. -->
<template>
  <form class="ansible-config" @submit.prevent="save">
    <DropDown
      v-model="value.type"
      :options="typeOptions"
      :required="true"
      :disabled="!isCreate"
      class="full-width"
    >
      Repository Type
    </DropDown>

    <div v-if="value.type === 'Hosted'" class="hosted-configuration">
      <h4>Hosted Configuration</h4>
      <SwitchInput
        id="ansible-overwrite"
        v-model="overwrite"
      >
        Overwrite existing versions
        <template #comment>
          Replaces an existing role or collection version archive instead of returning 409.
        </template>
      </SwitchInput>
      <div class="info-box">
        <h6>Hosted Ansible Galaxy Repository</h6>
        <p>
          Hosts roles and collections. Publish collections with
          <code>ansible-galaxy collection publish</code> and upload roles with an
          authenticated <code>PUT roles/{namespace}/{name}/{version}.tar.gz</code>.
        </p>
      </div>
    </div>

    <div v-else-if="value.type === 'Proxy'" class="proxy-configuration">
      <h4>Proxy Configuration</h4>
      <NumberInput
        v-model="metadataCacheTtl"
        :min="0"
        :max="604800"
        placeholder="3600"
      >
        Metadata Cache TTL (seconds)
      </NumberInput>

      <div class="proxy-routes">
        <div class="routes-header">
          <div>
            <h5>Upstream Galaxy Routes</h5>
            <p class="routes-description">
              Galaxy API base URLs tried in order (for example https://galaxy.ansible.com/api)
            </p>
          </div>
        </div>

        <div
          v-for="(route, index) in proxyRoutes"
          :key="index"
          class="route-row"
        >
          <TextInput
            v-model="route.url"
            :required="true"
            placeholder="https://galaxy.ansible.com/api"
          >
            Upstream URL
          </TextInput>

          <TextInput
            v-model="route.name"
            placeholder="Optional display name"
          >
            Display Name
          </TextInput>

          <v-btn
            color="error"
            variant="flat"
            class="route-action text-none danger-hover"
            type="button"
            prepend-icon="mdi-delete"
            @click="removeRoute(index)"
            :disabled="proxyRoutes.length <= 1"
          >
            Remove
          </v-btn>
        </div>

        <v-btn
          color="primary"
          variant="tonal"
          class="text-none route-add align-self-start"
          type="button"
          prepend-icon="mdi-plus"
          @click="addRoute"
        >
          Add Route
        </v-btn>
      </div>

      <ProxyCacheNotice class="mt-4" />
    </div>

    <div v-if="validationErrors.length > 0" class="validation-errors" role="alert">
      <ul>
        <li v-for="err in validationErrors" :key="err">{{ err }}</li>
      </ul>
    </div>

    <SubmitButton v-if="!isCreate" :disabled="saving" class="mt-4">
      Save Configuration
    </SubmitButton>
  </form>
</template>

<script setup lang="ts">
import { computed, ref, watch } from "vue";
import DropDown from "@/components/form/dropdown/DropDown.vue";
import NumberInput from "@/components/form/NumberInput.vue";
import TextInput from "@/components/form/text/TextInput.vue";
import SwitchInput from "@/components/form/SwitchInput.vue";
import SubmitButton from "@/components/form/SubmitButton.vue";
import ProxyCacheNotice from "@/components/nr/repository/ProxyCacheNotice.vue";
import http from "@/http";
import {
  defaultHosted,
  defaultProxy,
  normalizeAnsibleConfig,
  validateAnsibleConfig,
  type AnsibleConfigType,
  type AnsibleProxyConfigType,
  type AnsibleProxyRoute,
} from "./ansible";

const props = defineProps<{
  settingName: string;
  repositoryId?: string;
}>();

const value = defineModel<AnsibleConfigType>({
  default: () => ({ type: "Hosted", config: defaultHosted() }),
});

const saving = ref(false);
const validationErrors = ref<string[]>([]);
const isCreate = computed(() => !props.repositoryId);

const typeOptions = [
  { label: "Hosted", value: "Hosted" },
  { label: "Proxy", value: "Proxy" },
];

const overwrite = computed({
  get: () =>
    value.value.type === "Hosted" ? (value.value.config.overwrite ?? false) : false,
  set: (val: boolean) => {
    if (value.value.type === "Hosted") {
      value.value.config.overwrite = val;
    }
  },
});

const metadataCacheTtl = computed({
  get: () =>
    value.value.type === "Proxy"
      ? (value.value.config.metadata_cache_ttl ?? 3600)
      : 3600,
  set: (val: number) => {
    if (value.value.type === "Proxy") {
      value.value.config.metadata_cache_ttl = val;
    }
  },
});

const proxyRoutes = computed<AnsibleProxyRoute[]>(() =>
  value.value.type === "Proxy" ? (value.value.config.routes ?? []) : [],
);

function needsNormalization(config: AnsibleConfigType | undefined): boolean {
  if (!config) {
    return true;
  }
  if (config.type === "Hosted") {
    return !config.config || !("overwrite" in config.config);
  }
  if (config.type === "Proxy") {
    const proxy = (config.config ?? {}) as Partial<AnsibleProxyConfigType>;
    return proxy.routes === undefined || proxy.metadata_cache_ttl === undefined;
  }
  return true;
}

watch(
  () => value.value,
  (config) => {
    if (needsNormalization(config)) {
      value.value = normalizeAnsibleConfig(config);
    }
    validationErrors.value = [];
  },
  { immediate: true, deep: true },
);

function addRoute() {
  if (value.value.type === "Proxy") {
    if (!Array.isArray(value.value.config.routes)) {
      value.value.config.routes = defaultProxy().routes;
    }
    value.value.config.routes.push({ url: "", name: "" });
  }
}

function removeRoute(index: number) {
  if (value.value.type === "Proxy" && value.value.config.routes.length > 1) {
    value.value.config.routes.splice(index, 1);
  }
}

async function save() {
  const payload = normalizeAnsibleConfig(value.value);
  const errors = validateAnsibleConfig(payload);
  validationErrors.value = errors;
  if (errors.length > 0 || !props.repositoryId) {
    return;
  }
  saving.value = true;
  try {
    await http.put(
      `/api/repository/${props.repositoryId}/config/${props.settingName}`,
      payload,
    );
  } finally {
    saving.value = false;
  }
}
</script>

<style scoped lang="scss">
.ansible-config {
  display: flex;
  flex-direction: column;
  gap: 1rem;
}

.proxy-routes {
  display: flex;
  flex-direction: column;
  gap: 0.75rem;
}

.route-row {
  display: grid;
  grid-template-columns: 1.5fr 1fr auto;
  gap: 0.75rem;
  align-items: end;
}

.validation-errors {
  color: rgb(var(--v-theme-error));
  font-size: 0.9rem;
}
</style>
