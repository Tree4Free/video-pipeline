<script lang="ts">
  import type { EventEnvelope } from '$lib/api';
  import { ancestors, buildTree, descendants, flatten } from '$lib/events/causality';
  import EventRow, { type Highlight } from './EventRow.svelte';

  let { events, truncated = false }: { events: EventEnvelope[]; truncated?: boolean } = $props();

  let selected: string | null = $state(null);
  const rows = $derived(flatten(buildTree(events)));
  const related = $derived.by(() => {
    if (!selected) return null;
    return new Set([...ancestors(events, selected), ...descendants(events, selected)]);
  });

  function highlightOf(id: string): Highlight {
    if (!selected || !related) return 'none';
    if (id === selected) return 'selected';
    return related.has(id) ? 'related' : 'dim';
  }
  const toggle = (id: string) => (selected = selected === id ? null : id);
</script>

{#if truncated}
  <p class="notice">Nur die ersten 2000 Events werden angezeigt.</p>
{/if}
{#if rows.length === 0}
  <p>Keine Events vorhanden.</p>
{:else}
  <ol aria-label="Event-Zeitleiste">
    {#each rows as n (n.event.id)}
      <EventRow
        event={n.event}
        depth={n.depth}
        highlight={highlightOf(n.event.id)}
        onselect={toggle}
      />
    {/each}
  </ol>
{/if}

<style>
  ol {
    margin: 0;
    padding: 0;
  }
</style>
