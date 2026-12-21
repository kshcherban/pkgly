<template>
  <div class="terraform-helper">
    <h4>Terraform Provider Installation</h4>
    <p class="text-caption mb-2">
      Add this network mirror block to your <code>.terraformrc</code> (or
      <code>terraform.rc</code> on Windows):
    </p>
    <pre class="snippet"><code>{{ mirrorSnippet }}</code></pre>

    <template v-if="isHosted">
      <h5 class="mt-4">Publish Signed Release (pkglyctl)</h5>
      <pre class="snippet"><code>{{ uploadSnippet }}</code></pre>
    </template>
  </div>
</template>

<script setup lang="ts">
import { computed } from "vue";
import { createRepositoryRoute } from "@/types/repositoryRoute";

const props = defineProps<{
  repository: {
    storage_name: string;
    name: string;
    repository_kind?: string | null;
  };
  provider?: string;
  version?: string;
}>();

const isHosted = computed(
  () => props.repository.repository_kind?.toLowerCase() !== "proxy",
);

const mirrorUrl = computed(
  () => `${createRepositoryRoute(props.repository)}/`,
);

const mirrorSnippet = computed(() => {
  const host = props.provider?.split("/")[0] || "registry.terraform.io";
  return `provider_installation {
  network_mirror {
    url     = "${mirrorUrl.value}"
    include = ["${host}/*/*"]
  }
}`;
});

const uploadSnippet = computed(() => {
  const version = props.version || "1.0.0";
  return `pkglyctl package upload terraform \\
  ${props.repository.storage_name}/${props.repository.name} \\
  acme example ${version} \\
  --protocols 5.0 \\
  --archive terraform-provider-example_${version}_linux_amd64.zip \\
  --shasums terraform-provider-example_${version}_SHA256SUMS \\
  --signature terraform-provider-example_${version}_SHA256SUMS.sig \\
  --public-key publisher.asc`;
});
</script>

<style scoped>
.snippet {
  background: rgba(var(--v-theme-surface-variant), 0.35);
  border-radius: 6px;
  padding: 0.75rem 1rem;
  overflow-x: auto;
  font-size: 0.85rem;
}
</style>
