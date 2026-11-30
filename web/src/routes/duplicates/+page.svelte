<script lang="ts">
  import { onMount } from 'svelte';
  import { api, unwrap } from '#lib/api';
  import type { Schemas } from '#lib/api';
  import { formatPercent100, formatRelative } from '#lib/format';
  import { matchTypeLabel, statusLabel } from '#lib/duplicates/labels';

  type Summary = Schemas['DuplicateSummary'];

  let items: Summary[] = $state([]);
  let cursor: string | null = $state(null);
  let loaded = $state(false);
  let loading = $state(false);
  let error: string | null = $state(null);
  let status: Schemas['DuplicateStatus'] = $state('OPEN');
  let matchType: Schemas['MatchType'] | '' = $state('');

  async function load(more = false): Promise<void> {
    loading = true;
    try {
      const res = unwrap(
        await api.GET('/duplicates', {
          params: {
            query: {
              status: [status],
              ...(matchType ? { match_type: matchType } : {}),
              ...(more && cursor ? { cursor } : {})
            }
          }
        })
      );
      items = more ? [...items, ...(res.items ?? [])] : (res.items ?? []);
      cursor = res.next_cursor ?? null;
      error = null;
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    } finally {
      loaded = true;
      loading = false;
    }
  }

  onMount(() => void load());
</script>

<h1>Duplikate</h1>

<div class="filters">
  <label>
    Status
    <select bind:value={status} onchange={() => void load()}>
      {#each Object.entries(statusLabel) as [value, label] (value)}
        <option {value}>{label}</option>
      {/each}
    </select>
  </label>
  <label>
    Art
    <select bind:value={matchType} onchange={() => void load()}>
      <option value="">alle</option>
      {#each Object.entries(matchTypeLabel) as [value, label] (value)}
        <option {value}>{label}</option>
      {/each}
    </select>
  </label>
</div>

{#if error}
  <p class="error" role="alert">{error}</p>
{/if}

{#if loaded}
  {#if items.length === 0 && !error}
    <p>Keine Duplikat-Fälle.</p>
  {:else if items.length > 0}
    <table>
      <thead>
        <tr>
          <th>Neu</th><th>Bestand</th><th>Art</th><th>Übereinstimmung (neu / Bestand)</th>
          <th>Bewertung</th><th>Erkannt</th><th></th>
        </tr>
      </thead>
      <tbody>
        {#each items as d (d.id)}
          <tr data-testid="duplicate-row" aria-label={`Fall ${d.id}`}>
            <td>{d.new_video.original_name}</td>
            <td>{d.existing_video.original_name}</td>
            <td><span class="badge">{matchTypeLabel[d.match_type]}</span></td>
            <td>{formatPercent100(d.query_match_pct)} / {formatPercent100(d.target_match_pct)}</td>
            <td>
              {#if d.new_is_better === true}Neu ist besser{:else if d.new_is_better === false}Bestand
                ist besser{:else}–{/if}
            </td>
            <td>{formatRelative(d.detected_at)}</td>
            <td><a href={`/duplicates/${d.id}`}>Vergleichen</a></td>
          </tr>
        {/each}
      </tbody>
    </table>
    {#if cursor}
      <button onclick={() => void load(true)} disabled={loading}>Mehr laden</button>
    {/if}
  {/if}
{:else if !error}
  <p>Lade …</p>
{/if}

<style>
  .filters {
    display: flex;
    gap: 1rem;
    margin-bottom: 1rem;
  }
  .badge {
    padding: 0.1rem 0.5rem;
    border: 1px solid currentColor;
    border-radius: 999px;
    font-size: 0.85rem;
  }
</style>
