<script lang="ts">
  import { page } from '$app/state';
  import SettingsEditor from '$lib/settings/SettingsEditor.svelte';

  const key = $derived(page.params.key ?? '');
</script>

{#key key}
  <SettingsEditor {key} />
{/key}
