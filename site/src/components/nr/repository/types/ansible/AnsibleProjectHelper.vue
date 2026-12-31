<!-- ABOUTME: Shows ansible-galaxy client setup, installation, and publishing snippets. -->
<!-- ABOUTME: Adapts repository URL and hosted/proxy hints for repository details pages. -->
<template>
  <div class="ansible-helper">
    <h4>Ansible Galaxy Client Setup</h4>
    <p class="text-caption mb-2">
      Add a Galaxy server to your <code>ansible.cfg</code>:
    </p>
    <pre class="snippet"><code>{{ configSnippet }}</code></pre>

    <p class="text-caption mb-2">{{ collectionHeading }}</p>
    <pre class="snippet"><code>{{ collectionSnippet }}</code></pre>

    <p class="text-caption mb-2">{{ roleHeading }}</p>
    <pre class="snippet"><code>{{ roleSnippet }}</code></pre>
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
}>();

const isHosted = computed(
  () => props.repository.repository_kind?.toLowerCase() !== "proxy",
);

const repoUrl = computed(() => createRepositoryRoute(props.repository));

const configSnippet = computed(
  () => `[galaxy]
server_list = pkgly

[galaxy_server.pkgly]
url = ${repoUrl.value}
username = <username>
password = <password-or-token>`,
);

const collectionHeading = computed(() =>
  isHosted.value ? "Install and publish collections:" : "Install collections:",
);

const roleHeading = computed(() =>
  isHosted.value ? "Install and publish roles:" : "Install roles:",
);

const collectionSnippet = computed(() =>
  isHosted.value
    ? `ansible-galaxy collection install <namespace>.<name> --server pkgly
ansible-galaxy collection publish ./<namespace>-<name>-<version>.tar.gz --server pkgly`
    : `ansible-galaxy collection install <namespace>.<name> --server pkgly`,
);

const roleSnippet = computed(() =>
  isHosted.value
    ? `ansible-galaxy role install <namespace>.<name>,<version> --server pkgly
# publish role archives with PUT roles/<namespace>/<name>/<version>.tar.gz`
    : `ansible-galaxy role install <namespace>.<name>,<version> --server pkgly`,
);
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
