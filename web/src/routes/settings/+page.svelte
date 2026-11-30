<script lang="ts">
  import { onMount } from 'svelte';
  import { formatRelative } from '$lib/format';
  import { listSettings, type ConfigEntry } from '$lib/settings/api';
  import { CONFIG_DEFS } from '$lib/settings/schemas';

  let entries: ConfigEntry[] = $state([]);
  let loaded = $state(false);
  let error: string | null = $state(null);

  onMount(async () => {
    try {
      entries = await listSettings();
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    } finally {
      loaded = true;
    }
  });
</script>

{#if error}<p class="error" role="alert">{error}</p>{/if}
{#if !loaded}
  <p>Lade …</p>
{:else}
  <table data-testid="settings-overview">
    <thead>
      <tr><th>Bereich</th><th>Stand</th><th>Zuletzt geändert</th></tr>
    </thead>
    <tbody>
      {#each CONFIG_DEFS as d (d.key)}
        {@const e = entries.find((x) => x.key === d.key)}
        <tr>
          <td><a href={`/settings/${d.key}`}>{d.title}</a></td>
          <td>{e ? `Revision ${e.revision}` : 'Standardwerte'}</td>
          <td>
            {e
              ? `${formatRelative(e.updated_at)}${e.updated_by ? ` von ${e.updated_by}` : ''}`
              : '–'}
          </td>
        </tr>
      {/each}
    </tbody>
  </table>
{/if}

<style>
  table {
    border-collapse: collapse;
  }
  th,
  td {
    text-align: left;
    padding: 0.3rem 0.8rem;
    border-bottom: 1px solid var(--line);
  }
  .error {
    color: var(--bad);
  }
</style>
