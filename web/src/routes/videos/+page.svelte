<script lang="ts">
  import { onMount, untrack } from 'svelte';
  import { goto } from '$app/navigation';
  import { page } from '$app/state';
  import { api } from '$lib/api';
  import type { Schemas } from '$lib/api';
  import { countActive, parseFilters, toSearch } from '$lib/url-state';
  import {
    ADVANCED_KEYS,
    ORIGINS,
    SEARCH_KEY,
    SORTS,
    VIDEO_FILTER_SPEC as SPEC,
    VIDEO_STATUSES,
    type VideoFilters
  } from '$lib/videos/filters';
  import { VideoList } from '$lib/videos/list.svelte';
  import { formatBytes, formatDuration, formatRelative } from '$lib/format';

  const list = new VideoList();
  const initial = parseFilters<VideoFilters>(page.url, SPEC);
  let filters: VideoFilters = $state(initial);
  let qInput = $state(initial.q);
  let artists: Schemas['Artist'][] = $state([]);
  let timer: ReturnType<typeof setTimeout> | undefined;

  const key = $derived(toSearch(filters, SPEC));
  const advancedCount = $derived(countActive(filters, SPEC, ADVANCED_KEYS));
  let open = $state(countActive(initial, SPEC, ADVANCED_KEYS) > 0);

  onMount(() => {
    void (async () => {
      const res = await api.GET('/artists', { params: { query: { limit: 500, sort: 'name' } } });
      if (res.data) artists = res.data.items ?? [];
    })();
    return () => clearTimeout(timer);
  });

  // Browser back/forward or an external link changed the URL.
  $effect(() => {
    const search = page.url.search;
    untrack(() => {
      if (search !== toSearch(filters, SPEC)) {
        filters = parseFilters<VideoFilters>(page.url, SPEC);
        qInput = filters.q;
      }
    });
  });

  // Filters changed: reflect in URL, reset the list and load the first page.
  $effect(() => {
    const k = key;
    untrack(() => {
      try {
        sessionStorage.setItem(SEARCH_KEY, k);
      } catch {
        /* storage unavailable */
      }
      if (k !== page.url.search) {
        void goto(page.url.pathname + k, { replaceState: true, keepFocus: true, noScroll: true });
      }
      void list.reload($state.snapshot(filters));
    });
  });

  function onQ(e: Event) {
    qInput = (e.currentTarget as HTMLInputElement).value;
    clearTimeout(timer);
    timer = setTimeout(() => (filters.q = qInput.trim()), 300);
  }

  function toggleStatus(s: string, on: boolean) {
    filters.status = on ? [...filters.status, s] : filters.status.filter((x) => x !== s);
  }

  const num = (e: Event): number | null => {
    const v = (e.currentTarget as HTMLInputElement).value;
    return v === '' ? null : Number(v);
  };
  const tri = (e: Event): boolean | null => {
    const v = (e.currentTarget as HTMLSelectElement).value;
    return v === '' ? null : v === 'true';
  };
  const triValue = (b: boolean | null) => (b === null ? '' : String(b));

  function reset() {
    clearTimeout(timer);
    filters = parseFilters<VideoFilters>(new URLSearchParams(), SPEC);
    qInput = '';
  }

  const artistName = (id: number | null) =>
    id === null ? '' : (artists.find((a) => a.id === id)?.name ?? `Künstler #${id}`);
</script>

<h1>Videos</h1>

<form class="filters" onsubmit={(e) => e.preventDefault()} aria-label="Filter">
  <div class="basic">
    <label>
      Suche
      <input type="search" value={qInput} oninput={onQ} placeholder="Name, Künstler, Titel, Pfad" />
    </label>
    <label>
      Sortierung
      <select bind:value={filters.sort}>
        {#each SORTS as s (s)}<option value={s}>{s}</option>{/each}
      </select>
    </label>
    <label class="inline">
      <input
        type="checkbox"
        checked={filters.stalled === true}
        onchange={(e) => (filters.stalled = e.currentTarget.checked ? true : null)}
      />
      Nur hängende
    </label>
  </div>
  <fieldset>
    <legend>Status</legend>
    {#each VIDEO_STATUSES as s (s)}
      <label class="inline">
        <input
          type="checkbox"
          checked={filters.status.includes(s)}
          onchange={(e) => toggleStatus(s, e.currentTarget.checked)}
        />
        {s}
      </label>
    {/each}
  </fieldset>

  <details bind:open>
    <summary>Weitere Filter{advancedCount > 0 ? ` (${advancedCount})` : ''}</summary>
    <div class="grid">
      <label>
        Herkunft
        <select bind:value={filters.origin}>
          <option value="">alle</option>
          {#each ORIGINS as o (o)}<option value={o}>{o}</option>{/each}
        </select>
      </label>
      <label>
        Künstler
        <select
          value={filters.artist_id === null ? '' : String(filters.artist_id)}
          onchange={(e) =>
            (filters.artist_id =
              e.currentTarget.value === '' ? null : Number(e.currentTarget.value))}
        >
          <option value="">alle</option>
          {#if filters.artist_id !== null && !artists.some((a) => a.id === filters.artist_id)}
            <option value={String(filters.artist_id)}>{artistName(filters.artist_id)}</option>
          {/if}
          {#each artists as a (a.id)}<option value={String(a.id)}>{a.name}</option>{/each}
        </select>
      </label>
      <label>Codec (Ergebnis) <input bind:value={filters.video_codec} /></label>
      <label>Codec (Quelle) <input bind:value={filters.src_video_codec} /></label>
      <label>Encode-Profil <input bind:value={filters.encode_profile} /></label>
      <label>Encodiert auf <input bind:value={filters.encoded_on} /></label>
      <label>
        Höhe min
        <input
          type="number"
          min="0"
          value={filters.min_height ?? ''}
          oninput={(e) => (filters.min_height = num(e))}
        />
      </label>
      <label>
        Höhe max
        <input
          type="number"
          min="0"
          value={filters.max_height ?? ''}
          oninput={(e) => (filters.max_height = num(e))}
        />
      </label>
      <label>
        Dauer min (s)
        <input
          type="number"
          min="0"
          value={filters.min_duration_s ?? ''}
          oninput={(e) => (filters.min_duration_s = num(e))}
        />
      </label>
      <label>
        Dauer max (s)
        <input
          type="number"
          min="0"
          value={filters.max_duration_s ?? ''}
          oninput={(e) => (filters.max_duration_s = num(e))}
        />
      </label>
      <label>
        HDR
        <select value={triValue(filters.hdr)} onchange={(e) => (filters.hdr = tri(e))}>
          <option value="">egal</option><option value="true">ja</option>
          <option value="false">nein</option>
        </select>
      </label>
      <label>
        Warnungen
        <select
          value={triValue(filters.has_warnings)}
          onchange={(e) => (filters.has_warnings = tri(e))}
        >
          <option value="">egal</option><option value="true">ja</option>
          <option value="false">nein</option>
        </select>
      </label>
      <label>Angelegt ab <input type="date" bind:value={filters.created_from} /></label>
      <label>Angelegt bis <input type="date" bind:value={filters.created_to} /></label>
    </div>
  </details>
  <button type="button" onclick={reset} disabled={key === ''}>Zurücksetzen</button>
</form>

{#if list.error}
  <p class="error" role="alert">{list.error}</p>
{/if}

{#if list.loaded && !list.error && list.items.length === 0 && !list.loading}
  <p>Keine Videos gefunden.</p>
{:else if list.items.length > 0}
  <p data-testid="total">
    {list.items.length}{list.total !== null ? ` von ${list.total}` : ''} Videos
  </p>
  <table>
    <thead>
      <tr>
        <th>Name</th><th>Status</th><th>Künstler</th><th>Dauer</th><th>Größe (vorher → nachher)</th>
        <th>Codec</th><th>Aktualisiert</th>
      </tr>
    </thead>
    <tbody>
      {#each list.items as v (v.id)}
        <tr>
          <td><a href={`/videos/${v.id}`}>{v.original_name}</a></td>
          <td>
            {v.status}
            {#if v.stalled}<span class="error">▲ hängt</span>{/if}
          </td>
          <td>{v.artist?.name ?? ''}</td>
          <td>{formatDuration(v.duration_s)}</td>
          <td>{formatBytes(v.src_size_bytes)} → {formatBytes(v.size_bytes)}</td>
          <td>{v.video_codec ?? ''}</td>
          <td>{formatRelative(v.updated_at)}</td>
        </tr>
      {/each}
    </tbody>
  </table>
{/if}

{#if list.loading}<p>Lade …</p>{/if}
{#if list.nextCursor && !list.loading}
  <p><button onclick={() => list.loadMore()}>Mehr laden</button></p>
{/if}

<style>
  .filters {
    display: grid;
    gap: 0.6rem;
    margin-bottom: 1rem;
  }
  .basic,
  .grid {
    display: flex;
    flex-wrap: wrap;
    gap: 0.6rem 1rem;
    align-items: end;
  }
  label {
    display: grid;
    gap: 0.2rem;
    font-size: 0.85rem;
  }
  label.inline {
    display: inline-flex;
    gap: 0.3rem;
    align-items: center;
    margin-right: 0.6rem;
  }
  fieldset {
    border: 1px solid var(--line);
    border-radius: 6px;
  }
  select {
    font: inherit;
    padding: 0.4rem;
  }
</style>
