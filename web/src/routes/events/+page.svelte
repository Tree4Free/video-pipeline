<script lang="ts">
  import { untrack } from 'svelte';
  import { goto } from '$app/navigation';
  import { page } from '$app/state';
  import { api, ApiError, unwrap } from '$lib/api';
  import type { Schemas } from '$lib/api';
  import { live } from '$lib/live';
  import {
    countActive,
    fromLocalInput,
    parseFilters,
    toLocalInput,
    toSearch
  } from '$lib/url-state';
  import {
    EVENT_FILTER_SPEC as SPEC,
    ORDERS,
    SERVICES,
    liveBlocker,
    matchesFilters,
    videoIdOf,
    type EventFilters
  } from '$lib/events/filters';
  import { EventLog } from '$lib/events/log.svelte';
  import { EVENT_TYPES } from '$lib/events/types.gen';
  import EventRow from '$lib/components/EventRow.svelte';

  const list = new EventLog();
  let buffer: Schemas['EventEnvelope'][] = $state([]); // live events not yet shown
  const initial = parseFilters<EventFilters>(page.url, SPEC);
  let filters: EventFilters = $state(initial);
  let selected: string | null = $state(page.url.searchParams.get('event') || null);
  // Debounced text inputs: local copy, committed to `filters` after 300 ms.
  let text = $state({
    q: initial.q,
    source: initial.source,
    correlation_id: initial.correlation_id,
    video_id: initial.video_id === null ? '' : String(initial.video_id)
  });
  let typeInput = $state('');
  const timers: Record<string, ReturnType<typeof setTimeout> | undefined> = {};

  const suggestions = [
    ...new Set([...EVENT_TYPES.map((t) => `${t.split('.')[0]}.*`), ...EVENT_TYPES])
  ].sort();

  const search = () => {
    const base = toSearch(filters, SPEC);
    if (!selected) return base;
    return `${base || '?'}${base ? '&' : ''}event=${encodeURIComponent(selected)}`;
  };
  const active = $derived(countActive(filters, SPEC));

  // Browser back/forward or an external link changed the URL.
  $effect(() => {
    const s = page.url.search;
    untrack(() => {
      if (s === search()) return;
      filters = parseFilters<EventFilters>(page.url, SPEC);
      selected = page.url.searchParams.get('event') || null;
      text = {
        q: filters.q,
        source: filters.source,
        correlation_id: filters.correlation_id,
        video_id: filters.video_id === null ? '' : String(filters.video_id)
      };
    });
  });

  // Selection / filters changed: reflect in URL.
  $effect(() => {
    const s = search();
    untrack(() => {
      if (s !== page.url.search) {
        void goto(page.url.pathname + s, { replaceState: true, keepFocus: true, noScroll: true });
      }
    });
  });

  // Filters changed: reset the list and load the first page.
  const filterKey = $derived(toSearch(filters, SPEC));
  $effect(() => {
    void filterKey;
    untrack(() => {
      buffer = [];
      void list.load($state.snapshot(filters));
    });
  });

  function commit(key: 'q' | 'source' | 'correlation_id' | 'video_id', value: string) {
    text[key] = value;
    clearTimeout(timers[key]);
    timers[key] = setTimeout(() => {
      const v = value.trim();
      if (key === 'video_id') {
        const n = Number(v);
        filters.video_id = v !== '' && Number.isInteger(n) && n >= 0 ? n : null;
      } else filters[key] = v;
    }, 300);
  }

  function addType() {
    const t = typeInput.trim();
    typeInput = '';
    if (t && !filters.type.includes(t)) filters.type = [...filters.type, t];
  }

  function reset() {
    for (const t of Object.values(timers)) clearTimeout(t);
    filters = parseFilters<EventFilters>(new URLSearchParams(), SPEC);
    text = { q: '', source: '', correlation_id: '', video_id: '' };
    typeInput = '';
  }

  // ---- detail panel ----
  let detail: Schemas['EventEnvelope'] | null = $state(null);
  let detailError: string | null = $state(null);
  let detailMissing = $state(false);
  let copied = $state(false);
  let detailSeq = 0;

  $effect(() => {
    const id = selected;
    untrack(() => void loadDetail(id));
  });

  async function loadDetail(id: string | null) {
    const seq = ++detailSeq;
    detail = null;
    detailError = null;
    detailMissing = false;
    copied = false;
    if (!id) return;
    try {
      const e = unwrap(await api.GET('/events/{event_id}', { params: { path: { event_id: id } } }));
      if (seq === detailSeq) detail = e;
    } catch (e) {
      if (seq !== detailSeq) return;
      if (e instanceof ApiError && e.status === 404) detailMissing = true;
      else detailError = e instanceof Error ? e.message : String(e);
    }
  }

  async function copy(text: string) {
    try {
      await navigator.clipboard.writeText(text);
      copied = true;
    } catch {
      copied = false;
    }
  }

  const select = (id: string) => (selected = selected === id ? null : id);
  const byCorrelation = (cid: string) => {
    filters = { ...filters, correlation_id: cid };
    text.correlation_id = cid;
  };

  // ---- live ----
  let liveOn = $state(false);
  const blocker = $derived(liveBlocker(filters));

  $effect(() => {
    if (!liveOn || blocker) return;
    const f = $state.snapshot(filters);
    const hasPattern = f.type.some((t) => t.includes('*'));
    return live.subscribe(
      {
        id: 'event-log',
        channels: ['events'],
        filter: {
          // Patterns are not understood by the stream; those are matched client-side below.
          ...(f.type.length > 0 && !hasPattern ? { event_types: f.type } : {}),
          ...(f.service ? { services: [f.service] } : {}),
          ...(f.correlation_id ? { correlation_ids: [f.correlation_id] } : {})
        }
      },
      (m) => {
        if (m.type !== 'event' || !matchesFilters(m.event, f)) return;
        untrack(() => {
          const id = m.event.id;
          if (buffer.some((e) => e.id === id) || list.items.some((e) => e.id === id)) return;
          buffer = [m.event, ...buffer];
        });
      }
    );
  });

  function showNew() {
    list.prepend(buffer);
    buffer = [];
  }

  const absolute = (iso: string) => new Date(iso).toLocaleString('de-DE');
</script>

<h1>Event-Log</h1>

<form class="filters" onsubmit={(e) => e.preventDefault()} aria-label="Filter">
  <div class="row">
    <label>
      Typ
      <input
        list="event-types"
        bind:value={typeInput}
        placeholder="video.hashed oder encode.*"
        onkeydown={(e) => {
          if (e.key === 'Enter') {
            e.preventDefault();
            addType();
          }
        }}
        onchange={addType}
      />
      <datalist id="event-types">
        {#each suggestions as s (s)}<option value={s}></option>{/each}
      </datalist>
    </label>
    <label>
      Service
      <select bind:value={filters.service}>
        <option value="">alle</option>
        {#each SERVICES as s (s)}<option value={s}>{s}</option>{/each}
      </select>
    </label>
    <label>
      Quelle
      <input
        value={text.source}
        oninput={(e) => commit('source', e.currentTarget.value)}
        placeholder="analyzer@nas-01"
      />
    </label>
    <label>
      Video-ID
      <input
        inputmode="numeric"
        value={text.video_id}
        oninput={(e) => commit('video_id', e.currentTarget.value)}
      />
    </label>
    <label>
      Korrelations-ID
      <input
        value={text.correlation_id}
        oninput={(e) => commit('correlation_id', e.currentTarget.value)}
      />
    </label>
  </div>
  <div class="row">
    <label>
      Von (lokale Zeit)
      <input
        type="datetime-local"
        value={toLocalInput(filters.from)}
        onchange={(e) => (filters.from = fromLocalInput(e.currentTarget.value))}
      />
    </label>
    <label>
      Bis (lokale Zeit)
      <input
        type="datetime-local"
        value={toLocalInput(filters.to)}
        onchange={(e) => (filters.to = fromLocalInput(e.currentTarget.value))}
      />
    </label>
    <label>
      Freitext (Payload)
      <input type="search" value={text.q} oninput={(e) => commit('q', e.currentTarget.value)} />
    </label>
    <label>
      Reihenfolge
      <select bind:value={filters.order}>
        {#each ORDERS as o (o)}
          <option value={o}>{o === 'desc' ? 'neueste zuerst' : 'älteste zuerst'}</option>
        {/each}
      </select>
    </label>
    <button type="button" onclick={reset} disabled={active === 0}>
      Zurücksetzen{active > 0 ? ` (${active})` : ''}
    </button>
    <label class="inline" title={blocker ?? ''}>
      <input type="checkbox" bind:checked={liveOn} disabled={blocker !== null} />
      Live
    </label>
  </div>
  {#if filters.type.length > 0}
    <ul class="tokens" aria-label="Gewählte Typen">
      {#each filters.type as t (t)}
        <li>
          {t}
          <button
            type="button"
            aria-label={`Typ ${t} entfernen`}
            onclick={() => (filters.type = filters.type.filter((x) => x !== t))}
          >
            ×
          </button>
        </li>
      {/each}
    </ul>
  {/if}
</form>

{#if list.error}
  <p class="error" role="alert">{list.error}</p>
{/if}

{#if buffer.length > 0}
  <p>
    <button type="button" onclick={showNew}>{buffer.length} neue Events anzeigen</button>
  </p>
{/if}

<div class="layout">
  <div>
    {#if list.loaded && !list.error && list.items.length === 0 && !list.loading}
      <p>Keine Events gefunden.</p>
    {:else if list.items.length > 0}
      <p data-testid="count">{list.items.length} Events geladen</p>
      <ol aria-label="Events">
        {#each list.items as e (e.id)}
          {@const vid = videoIdOf(e)}
          <EventRow event={e} highlight={e.id === selected ? 'selected' : 'none'} onselect={select}>
            {#if vid !== null}<a href={`/videos/${vid}`}>Video #{vid}</a>{/if}
          </EventRow>
        {/each}
      </ol>
    {/if}
    {#if list.loading}<p>Lade …</p>{/if}
    {#if list.nextCursor && !list.loading}
      <p><button type="button" onclick={() => list.more()}>Mehr laden</button></p>
    {/if}
  </div>

  {#if selected}
    <aside aria-label="Event-Details">
      <header>
        <h2>Event-Details</h2>
        <button type="button" onclick={() => (selected = null)}>Schließen</button>
      </header>
      {#if detailMissing}
        <p role="alert">Event nicht gefunden.</p>
      {:else if detailError}
        <p class="error" role="alert">{detailError}</p>
      {:else if !detail}
        <p>Lade …</p>
      {:else}
        {@const vid = videoIdOf(detail)}
        <dl>
          <dt>Typ</dt>
          <dd>{detail.type} (v{detail.version})</dd>
          <dt>ID</dt>
          <dd><code>{detail.id}</code></dd>
          <dt>Zeit</dt>
          <dd>{absolute(detail.time)}</dd>
          <dt>Quelle</dt>
          <dd>{detail.source}</dd>
          <dt>Betreff</dt>
          <dd>{detail.subject ?? '–'}</dd>
          <dt>Korrelation</dt>
          <dd><code>{detail.correlation_id ?? '–'}</code></dd>
          <dt>Ursache</dt>
          <dd>
            {#if detail.causation_id}
              <button type="button" class="link" onclick={() => select(detail!.causation_id!)}>
                Ursache anzeigen
              </button>
            {:else}–{/if}
          </dd>
        </dl>
        <p class="links">
          {#if vid !== null}<a href={`/videos/${vid}`}>Zum Video #{vid}</a>{/if}
          {#if detail.correlation_id}
            <button type="button" onclick={() => byCorrelation(detail!.correlation_id!)}>
              Kausalkette anzeigen
            </button>
          {/if}
        </p>
        <h3>Daten</h3>
        <pre>{JSON.stringify(detail.data, null, 2)}</pre>
        <button type="button" onclick={() => copy(JSON.stringify(detail!.data, null, 2))}>
          {copied ? 'Kopiert' : 'Kopieren'}
        </button>
      {/if}
    </aside>
  {/if}
</div>

<style>
  .filters {
    display: grid;
    gap: 0.6rem;
    margin-bottom: 1rem;
  }
  .row {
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
  }
  select {
    font: inherit;
    padding: 0.4rem;
  }
  .tokens {
    display: flex;
    flex-wrap: wrap;
    gap: 0.4rem;
    margin: 0;
    padding: 0;
    list-style: none;
  }
  .tokens li {
    border: 1px solid var(--line);
    border-radius: 999px;
    padding: 0.1rem 0.2rem 0.1rem 0.6rem;
  }
  .layout {
    display: grid;
    grid-template-columns: minmax(0, 1fr);
    gap: 1rem;
  }
  @media (min-width: 60rem) {
    .layout:has(aside) {
      grid-template-columns: minmax(0, 1fr) 24rem;
    }
  }
  ol {
    margin: 0;
    padding: 0;
  }
  aside {
    border: 1px solid var(--line);
    border-radius: 6px;
    padding: 0.6rem 0.8rem;
    align-self: start;
    position: sticky;
    top: 0.5rem;
  }
  aside header {
    display: flex;
    justify-content: space-between;
    align-items: center;
  }
  dl {
    display: grid;
    grid-template-columns: max-content 1fr;
    gap: 0.2rem 0.8rem;
  }
  dt {
    color: var(--muted);
  }
  dd {
    margin: 0;
    overflow-wrap: anywhere;
  }
  pre {
    overflow: auto;
    max-height: 20rem;
  }
  .link {
    padding: 0;
    border: 0;
    background: none;
    color: var(--accent);
    text-decoration: underline;
  }
</style>
