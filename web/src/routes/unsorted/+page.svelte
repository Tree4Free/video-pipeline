<script lang="ts">
  import { onDestroy, onMount } from 'svelte';
  import { SvelteMap } from 'svelte/reactivity';
  import { api, unwrap } from '#lib/api';
  import { live } from '#lib/live';
  import {
    assignUnsorted,
    confirmSuggestions,
    type SuggestionGroup,
    type UnsortedItem
  } from '#lib/artists/api';
  import type { PickerResult } from '#lib/components/ArtistPicker.svelte';
  import { errorMessage, sortFailedMessage } from '#lib/videos/rename';
  import UnsortedRow from './UnsortedRow.svelte';

  /** Without a `sort.completed` event the lists are reloaded after this delay. */
  const RELOAD_AFTER_MS = 5000;

  let groups: SuggestionGroup[] = $state([]);
  let items: UnsortedItem[] = $state([]);
  let cursor: string | null = $state(null);
  let loaded = $state(false);
  let loading = $state(false);
  let error: string | null = $state(null);
  let q = $state('');
  let onlySuggested = $state(false);
  /** Video IDs with a pending (202) command. */
  let requested: number[] = $state([]);
  /** Failure messages of rejected assignments (`sort.failed`), per video ID. */
  let failures: Record<number, string> = $state({});
  /** Command ID (= `causation_id` of the result events) to video ID. */
  const commands = new SvelteMap<string, number>();
  /** Suggestion videos the user unticked, per artist card. */
  let unchecked: number[] = $state([]);
  let expanded: number[] = $state([]);
  let confirmError: Record<number, string> = $state({});
  let confirming: number | null = $state(null);
  let reloadTimer: ReturnType<typeof setTimeout> | undefined;

  const nameOf = (id: number): string =>
    items.find((i) => i.video.id === id)?.video.original_name ?? `Video ${id}`;

  async function loadSuggestions(): Promise<void> {
    groups = unwrap(await api.GET('/unsorted/suggestions')).items;
  }

  async function loadList(more = false): Promise<void> {
    const res = unwrap(
      await api.GET('/unsorted', {
        params: {
          query: {
            ...(q.trim() ? { q: q.trim() } : {}),
            ...(onlySuggested ? { has_suggestion: true } : {}),
            ...(more && cursor ? { cursor } : {})
          }
        }
      })
    );
    items = more ? [...items, ...(res.items ?? [])] : (res.items ?? []);
    cursor = res.next_cursor ?? null;
  }

  async function load(more = false): Promise<void> {
    loading = true;
    try {
      await Promise.all(more ? [loadList(true)] : [loadSuggestions(), loadList()]);
      error = null;
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    } finally {
      loaded = true;
      loading = false;
    }
  }

  function removeVideos(ids: number[]): void {
    items = items.filter((i) => !ids.includes(i.video.id));
    groups = groups
      .map((g) => ({ ...g, video_ids: g.video_ids.filter((v) => !ids.includes(v)) }))
      .filter((g) => g.video_ids.length > 0);
    requested = requested.filter((v) => !ids.includes(v));
  }

  function markRequested(ids: number[]): void {
    requested = [...requested, ...ids];
    clearTimeout(reloadTimer);
    reloadTimer = setTimeout(() => void load(), RELOAD_AFTER_MS);
  }

  async function confirmGroup(g: SuggestionGroup): Promise<void> {
    const ids = g.video_ids.filter((v) => !unchecked.includes(v) && !requested.includes(v));
    if (ids.length === 0) return;
    confirming = g.artist.id;
    confirmError = { ...confirmError, [g.artist.id]: '' };
    try {
      await confirmSuggestions(ids);
      markRequested(ids);
    } catch (e) {
      confirmError = {
        ...confirmError,
        [g.artist.id]: errorMessage(e)
      };
    } finally {
      confirming = null;
    }
  }

  async function assign(item: UnsortedItem, picked: PickerResult, title: string): Promise<void> {
    failures = Object.fromEntries(
      Object.entries(failures).filter(([k]) => Number(k) !== item.video.id)
    );
    const accepted = await assignUnsorted(
      item.video.id,
      picked.kind === 'existing' ? { artistId: picked.artist.id } : { artistName: picked.name },
      title,
      { strictName: true }
    );
    commands.set(accepted.command_id, item.video.id);
    markRequested([item.video.id]);
  }

  const toggle = (list: number[], id: number): number[] =>
    list.includes(id) ? list.filter((x) => x !== id) : [...list, id];

  onMount(() => void load());
  onDestroy(() => clearTimeout(reloadTimer));

  $effect(() =>
    live.subscribe(
      {
        id: 'unsorted',
        channels: ['events'],
        filter: { event_types: ['sort.completed', 'sort.failed'] }
      },
      (m) => {
        if (m.type !== 'event') return;
        const { type, causation_id: cause, data } = m.event;
        if (type !== 'sort.completed' && type !== 'sort.failed') return;
        // `data.video_id` is the video ULID; the numeric ID comes from the projection.
        const id = m.video?.id ?? (cause ? commands.get(cause) : undefined);
        if (id === undefined) return;
        if (type === 'sort.completed') {
          removeVideos([id]);
        } else if (requested.includes(id)) {
          requested = requested.filter((v) => v !== id);
          failures = { ...failures, [id]: sortFailedMessage(data) };
        }
      }
    )
  );
</script>

<h1>Unsortiert</h1>

{#if error}
  <p class="error" role="alert">{error}</p>
{/if}

{#if groups.length > 0}
  <section aria-label="Vorschläge">
    <h2>Vorschläge</h2>
    {#each groups as g (g.artist.id)}
      {@const ids = g.video_ids.filter((v) => !unchecked.includes(v))}
      {@const pending = g.video_ids.every((v) => requested.includes(v))}
      <article class="card" data-testid="suggestion-group" aria-label={g.artist.name}>
        <div class="row">
          <strong>
            {g.video_ids.length}
            {g.video_ids.length === 1 ? 'Video passt' : 'Videos passen'} zu {g.artist.name}
          </strong>
          <button onclick={() => (expanded = toggle(expanded, g.artist.id))}>
            {expanded.includes(g.artist.id) ? 'Zuklappen' : 'Videos anzeigen'}
          </button>
          <button
            class="primary"
            disabled={confirming !== null || pending || ids.length === 0}
            onclick={() => void confirmGroup(g)}
          >
            {ids.length === g.video_ids.length ? 'Alle bestätigen' : `${ids.length} bestätigen`}
          </button>
        </div>
        {#if expanded.includes(g.artist.id)}
          <ul>
            {#each g.video_ids as id (id)}
              <li>
                <label>
                  <input
                    type="checkbox"
                    checked={!unchecked.includes(id)}
                    disabled={requested.includes(id)}
                    onchange={() => (unchecked = toggle(unchecked, id))}
                  />
                  {nameOf(id)}
                </label>
              </li>
            {/each}
          </ul>
        {/if}
        {#if confirmError[g.artist.id]}
          <p class="error" role="alert">{confirmError[g.artist.id]}</p>
        {/if}
      </article>
    {/each}
  </section>
{/if}

<section aria-label="Unsortierte Videos">
  <h2>Videos</h2>
  <div class="filters">
    <label>
      Suche
      <input type="search" bind:value={q} onchange={() => void load()} />
    </label>
    <label class="inline">
      <input type="checkbox" bind:checked={onlySuggested} onchange={() => void load()} />
      nur mit Vorschlag
    </label>
  </div>
  {#if loaded}
    {#if items.length === 0 && !error}
      <p>Keine unsortierten Videos.</p>
    {:else}
      <ul class="list">
        {#each items as item (item.video.id)}
          <UnsortedRow
            {item}
            requested={requested.includes(item.video.id)}
            failure={failures[item.video.id] ?? null}
            onassign={assign}
          />
        {/each}
      </ul>
      {#if cursor}
        <button onclick={() => void load(true)} disabled={loading}>Mehr laden</button>
      {/if}
    {/if}
  {:else if !error}
    <p>Lade …</p>
  {/if}
</section>

<style>
  h2 {
    font-size: 1.1rem;
  }
  .card {
    padding: 0.75rem 1rem;
    margin-bottom: 0.75rem;
    border: 1px solid var(--line);
    border-radius: 8px;
    background: var(--panel);
  }
  .row {
    display: flex;
    gap: 0.75rem;
    align-items: center;
    flex-wrap: wrap;
  }
  .row strong {
    flex: 1;
  }
  .filters {
    display: flex;
    gap: 1rem;
    align-items: end;
    margin-bottom: 0.5rem;
  }
  .inline {
    display: flex;
    gap: 0.4rem;
    align-items: center;
  }
  .list {
    margin: 0;
    padding: 0;
  }
  .error {
    color: var(--bad);
  }
</style>
