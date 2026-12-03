<script lang="ts">
  import { page } from '$app/state';
  import SettingsEditor from '#lib/settings/SettingsEditor.svelte';
  import SortTester from '#lib/settings/tools/SortTester.svelte';
  import RecheckPanel from '#lib/settings/tools/RecheckPanel.svelte';
  import EncodeRulesPanel from '#lib/settings/tools/EncodeRulesPanel.svelte';

  const key = $derived(page.params.key ?? '');
</script>

{#key key}
  <SettingsEditor {key}>
    {#snippet tools(ctx)}
      {#if ctx.key === 'sorter'}
        <SortTester {...ctx} />
      {:else if ctx.key === 'hash-service' || ctx.key === 'analyzer'}
        <RecheckPanel {...ctx} />
      {/if}
      {#if ctx.key === 'analyzer'}
        <EncodeRulesPanel {...ctx} />
      {/if}
    {/snippet}
  </SettingsEditor>
{/key}
