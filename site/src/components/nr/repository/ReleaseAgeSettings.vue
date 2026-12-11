<template>
  <div class="release-age-settings" data-testid="release-age-settings">
    <TextInput
      id="minimum-release-age-hours"
      v-model="hoursString"
      type="text"
      inputmode="numeric"
      pattern="\d*"
      placeholder="0"
    >Minimum release age (hours)</TextInput>
    <TextInput
      id="release-age-exclusions"
      v-model="exclusionsString"
      placeholder="@my-org/*, Contoso.Internal"
    >Exempt packages (comma separated, trailing * matches a prefix)</TextInput>
    <p class="release-age-help">
      Upstream versions published more recently than this are hidden from metadata and refused for
      download. Versions without a known publish time are also hidden. <code>0</code> disables the
      policy.
    </p>
  </div>
</template>
<script setup lang="ts">
import { ref, watch } from "vue";
import TextInput from "@/components/form/text/TextInput.vue";
import type { ProxyReleaseAgeConfig } from "@/types/repository";

const model = defineModel<ProxyReleaseAgeConfig>({ required: true });

// The parent's config is often a plain object loaded from the API, so writes to
// it are not reactive. Keep the typed text in local refs and write through.
const hoursString = ref("");
const exclusionsString = ref("");

watch(
  model,
  (config) => {
    hoursString.value = (config?.minimum_release_age_hours ?? 0).toString();
    exclusionsString.value = (config?.release_age_exclusions ?? []).join(", ");
  },
  { immediate: true },
);

watch(hoursString, (val) => {
  const parsed = Number(val.trim() === "" ? 0 : val);
  if (Number.isInteger(parsed) && parsed >= 0) {
    model.value.minimum_release_age_hours = parsed;
  }
});

watch(exclusionsString, (val) => {
  model.value.release_age_exclusions = val
    .split(",")
    .map((entry) => entry.trim())
    .filter((entry) => entry.length > 0);
});
</script>

<style scoped lang="scss">
.release-age-settings {
  display: flex;
  flex-direction: column;
  gap: 0.5rem;
}

.release-age-help {
  font-size: 0.85rem;
  opacity: 0.8;
  margin: 0;
}
</style>
