<script module lang="ts">
  export type Highlight = 'none' | 'selected' | 'related' | 'dim';
</script>

<script lang="ts">
  import type { Snippet } from 'svelte';
  import type { EventEnvelope } from '$lib/api';
  import { formatRelative } from '$lib/format';
  import { summarizeData } from '$lib/events/causality';

  let {
    event,
    depth = 0,
    highlight = 'none',
    onselect,
    children
  }: {
    event: EventEnvelope;
    depth?: number;
    highlight?: Highlight;
    onselect?: (id: string) => void;
    /** Extra content in the head line (e.g. a video link). */
    children?: Snippet;
  } = $props();

  const summary = $derived(summarizeData(event.data));
  const absolute = $derived(new Date(event.time).toLocaleString('de-DE'));
</script>

<li class="row" data-highlight={highlight} data-depth={depth} style:--depth={depth}>
  <span class="line" aria-hidden="true">{depth > 0 ? '↳' : '●'}</span>
  <div class="body">
    <div class="head">
      {#if onselect}
        <button
          class="type"
          aria-pressed={highlight === 'selected'}
          onclick={() => onselect(event.id)}
        >
          {event.type}
        </button>
      {:else}
        <strong>{event.type}</strong>
      {/if}
      <time datetime={event.time} title={absolute}>{formatRelative(event.time)}</time>
      <span class="source">{event.source}</span>
      {#if summary}<span class="summary">{summary}</span>{/if}
      {@render children?.()}
    </div>
    <details>
      <summary>Daten</summary>
      <pre>{JSON.stringify(event.data, null, 2)}</pre>
    </details>
  </div>
</li>

<style>
  .row {
    display: flex;
    gap: 0.5rem;
    padding: 0.3rem 0;
    padding-left: calc(var(--depth) * 1.5rem);
    list-style: none;
  }
  .row[data-highlight='dim'] {
    opacity: 0.45;
  }
  .row[data-highlight='selected'] {
    background: color-mix(in srgb, var(--accent) 18%, transparent);
  }
  .row[data-highlight='related'] {
    background: color-mix(in srgb, var(--accent) 8%, transparent);
  }
  .line {
    color: var(--muted);
  }
  .head {
    display: flex;
    flex-wrap: wrap;
    gap: 0.2rem 0.8rem;
    align-items: baseline;
  }
  .type {
    padding: 0;
    border: 0;
    background: none;
    color: var(--accent);
    font-weight: 600;
  }
  .source,
  time {
    color: var(--muted);
    font-size: 0.85rem;
  }
  details summary {
    color: var(--muted);
    font-size: 0.85rem;
    cursor: pointer;
  }
</style>
