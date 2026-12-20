<template>
  <form class="terraform-config" @submit.prevent="save">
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
      <TextInput
        v-model="hostedHostname"
        placeholder="packages.example.com"
      >
        Provider Hostname (optional, defaults to app URL hostname)
      </TextInput>
      <div class="info-box">
        <h6>Hosted Terraform Repository</h6>
        <p>
          Hosts signed Terraform provider releases published via multipart upload or
          <code>pkglyctl package upload terraform</code>. Deleting a hosted provider
          removes the entire signed release unit.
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
            <h5>Upstream Registry Routes</h5>
            <p class="routes-description">
              Map exact provider hostnames to HTTPS Terraform registries
            </p>
          </div>
        </div>

        <div
          v-for="(route, index) in proxyRoutes"
          :key="index"
          class="route-row"
        >
          <TextInput
            v-model="route.hostname"
            :required="true"
            placeholder="registry.terraform.io"
          >
            Provider Hostname
          </TextInput>

          <TextInput
            v-model="route.url"
            :required="true"
            placeholder="https://registry.terraform.io"
          >
            Upstream HTTPS URL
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
import SubmitButton from "@/components/form/SubmitButton.vue";
import ProxyCacheNotice from "@/components/nr/repository/ProxyCacheNotice.vue";
import http from "@/http";
import {
  defaultHosted,
  defaultProxy,
  validateTerraformConfig,
  type TerraformConfigType,
  type TerraformProxyRoute,
} from "./terraform";

const props = defineProps<{
  settingName: string;
  repositoryId?: string;
}>();

const value = defineModel<TerraformConfigType>({
  default: () => ({
    type: "Hosted",
    config: defaultHosted(),
  }),
});

const saving = ref(false);
const validationErrors = ref<string[]>([]);
const isCreate = computed(() => !props.repositoryId);

const typeOptions = [
  { label: "Hosted", value: "Hosted" },
  { label: "Proxy", value: "Proxy" },
];

const hostedHostname = computed({
  get: () =>
    value.value.type === "Hosted" ? (value.value.config.hostname ?? "") : "",
  set: (val: string) => {
    if (value.value.type === "Hosted") {
      value.value.config.hostname = val;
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

const proxyRoutes = computed<TerraformProxyRoute[]>(() =>
  value.value.type === "Proxy" ? value.value.config.routes : [],
);

watch(
  () => value.value.type,
  (newType) => {
    if (newType === "Hosted" && !("hostname" in (value.value.config ?? {}))) {
      value.value = { type: "Hosted", config: defaultHosted() };
    } else if (newType === "Proxy" && !("routes" in (value.value.config ?? {}))) {
      value.value = { type: "Proxy", config: defaultProxy() };
    }
    validationErrors.value = [];
  },
);

function addRoute() {
  if (value.value.type === "Proxy") {
    value.value.config.routes.push({ hostname: "", url: "" });
  }
}

function removeRoute(index: number) {
  if (value.value.type === "Proxy" && value.value.config.routes.length > 1) {
    value.value.config.routes.splice(index, 1);
  }
}

async function save() {
  const payload: TerraformConfigType =
    value.value.type === "Hosted"
      ? {
          type: "Hosted",
          config: {
            hostname: value.value.config.hostname?.trim() || undefined,
          },
        }
      : value.value;

  const errors = validateTerraformConfig(payload);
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
.terraform-config {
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
  grid-template-columns: 1fr 1.5fr auto;
  gap: 0.75rem;
  align-items: end;
}

.validation-errors {
  color: rgb(var(--v-theme-error));
  font-size: 0.9rem;
}
</style>
