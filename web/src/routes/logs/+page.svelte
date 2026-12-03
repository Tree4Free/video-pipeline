<script lang="ts">
  import { untrack } from 'svelte';
  import { SvelteSet } from 'svelte/reactivity';
  import { goto } from '$app/navigation';
  import { page } from '$app/state';
  import { live } from '#lib/live';
  import {
    countActive,
    fromLocalInput,
    parseFilters,
    toLocalInput,
    toSearch
  } from '#lib/url-state';
  import {
    LOG_FILTER_SPEC as SPEC,
    LOG_LEVELS,
    SERVICES,
    liveBlocker,
    matchesLive,
    toWsFilter,
    type LogFilters
  } from '#lib/logs/filters';
  import { LIVE_MAX_ROWS, LogList } from '#lib/logs/list.svelte';
  import LogRow from '#lib/components/LogRow.svelte';

  const list = new LogList();
  const initial = parseFilters<LogFilters>(page.url, SPEC);
  let filters: LogFilters = $state(initial);
  // Debounced text inputs: local copy, committed to `filters` after 300 ms.
  const textOf = (f: LogFilters) => ({
    instance: f.instance,
    q: f.q,
    correlation_id: f.correlation_id,
    video_id: f.video_id === null ? '' : String(f.video_id)
  });
  let text = $state(textOf(initial));
  const timers: Record<string, ReturnType<typeof setTimeout> | undefined> = {};
  const expanded = new SvelteSet<number>();

  const search = () => toSearch(filters, SPEC);
  const active = $derived(countActive(filters, SPEC));

  // Browser back/forward or an external link changed the URL.
  $effect(() => {
    const s = page.url.search;
    untrack(() => {
      if (s === search()) return;
      filters = parseFilters<LogFilters>(page.url, SPEC);
      text = textOf(filters);
    });
  });

  // Filters changed: reflect in URL.
  $effect(() => {
    const s = search();
    untrack(() => {
      if (s !== page.url.search) void goto(page.url.pathname + s, { replace: true, reset: false });
    });
  });

  // Filters changed: reset the list and load the first page.
  const filterKey = $derived(toSearch(filters, SPEC));
  $effect(() => {
    void filterKey;
    untrack(() => {
      gap = false;
      void list.load($state.snapshot(filters));
    });
  });

  function commit(key: 'instance' | 'q' | 'correlation_id' | 'video_id', value: string) {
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

  function toggleService(s: string, on: boolean) {
    filters.service = on ? [...filters.service, s] : filters.service.filter((x) => x !== s);
  }

  function reset() {
    for (const t of Object.values(timers)) clearTimeout(t);
    filters = parseFilters<LogFilters>(new URLSearchParams(), SPEC);
    text = textOf(filters);
  }

  const byCorrelation = (cid: string) => {
    filters = { ...filters, correlation_id: cid };
    text.correlation_id = cid;
  };
  const toggle = (id: number) => {
    if (!expanded.delete(id)) expanded.add(id);
  };

  // ---- live ----
  let liveOn = $state(false);
  let paused = $state(false);
  let gap = $state(false); // connection was interrupted while live: entries may be missing
  let liveError: string | null = $state(null);
  const blocker = $derived(liveBlocker(filters));
  const subscribed = $derived(liveOn && !blocker);

  $effect(() => {
    if (!subscribed) return;
    const f = $state.snapshot(filters);
    return live.subscribe({ id: 'logs', channels: ['logs'], filter: toWsFilter(f) }, (m) => {
      untrack(() => {
        if (m.type === 'log') {
          if (matchesLive(m.log, f)) list.receive(m.log, paused);
        } else if (m.type === 'logs_dropped') list.noteDropped(m.count);
        else if (m.type === 'error' && m.code === 'invalid_filter') {
          liveError = m.message;
          liveOn = false;
        }
      });
    });
  });

  let wasOpen = true;
  $effect(() => {
    const open = live.status === 'open';
    untrack(() => {
      if (subscribed && open && !wasOpen) gap = true;
      wasOpen = open;
    });
  });

  // Live switched off after rows were cut or missed: reload so that "Mehr laden" is right again.
  $effect(() => {
    if (subscribed) return;
    untrack(() => {
      paused = false;
      if (list.trimmed || list.missed > 0 || list.pending.length > 0) void list.reload();
      gap = false;
    });
  });

  function resume() {
    paused = false;
    list.flush();
  }
  function reload() {
    gap = false;
    void list.reload();
  }
</script>

<h1>Logs</h1>

<form class="filters" onsubmit={(e) => e.preventDefault()} aria-label="Filter">
  <div class="row">
    <fieldset>
      <legend>Service</legend>
      {#each SERVICES as s (s)}
        <label class="inline">
          <input
            type="checkbox"
            checked={filters.service.includes(s)}
            onchange={(e) => toggleService(s, e.currentTarget.checked)}
          />
          {s}
        </label>
      {/each}
    </fieldset>
  </div>
  <div class="row">
    <label>
      Instanz
      <input
        value={text.instance}
        oninput={(e) => commit('instance', e.currentTarget.value)}
        placeholder="encoder@macmini"
      />
    </label>
    <label>
      Level ab
      <select bind:value={filters.level}>
        <option value="">alle</option>
        {#each LOG_LEVELS as l (l)}<option value={l}>{l}</option>{/each}
      </select>
    </label>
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
  </div>
  <div class="row">
    <label>
      Freitext
      <input type="search" value={text.q} oninput={(e) => commit('q', e.currentTarget.value)} />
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
    <button type="button" onclick={reset} disabled={active === 0}>
      Zurücksetzen{active > 0 ? ` (${active})` : ''}
    </button>
    <label class="inline" title={blocker ?? ''}>
      <input type="checkbox" bind:checked={liveOn} disabled={blocker !== null} />
      Live
    </label>
    {#if subscribed}
      <button type="button" onclick={() => (paused ? resume() : (paused = true))}>
        {paused ? 'Fortsetzen' : 'Pausieren'}
      </button>
    {/if}
  </div>
</form>

{#if list.error}
  <p class="error" role="alert">{list.error}</p>
{/if}
{#if liveError}
  <p class="error" role="alert">{liveError}</p>
{/if}
{#if subscribed && live.status !== 'open'}
  <p role="status">Live-Verbindung unterbrochen</p>
{/if}
{#if list.pending.length > 0}
  <p>
    <button type="button" onclick={resume}>{list.pending.length} neue Einträge anzeigen</button>
  </p>
{/if}
{#if list.missed > 0 || gap}
  <p role="status">
    {#if list.missed > 0}{list.missed} Einträge übersprungen{:else}Live-Verbindung war unterbrochen{/if}
    <button type="button" onclick={reload}>Neu laden</button>
  </p>
{/if}
{#if list.trimmed}
  <p role="status">Ältere Einträge ausgeblendet (höchstens {LIVE_MAX_ROWS} im Live-Modus)</p>
{/if}

{#if list.loaded && !list.error && list.items.length === 0 && !list.loading}
  <p>Keine Logs gefunden.</p>
{:else if list.items.length > 0}
  <p data-testid="count">{list.items.length} Einträge geladen</p>
  <div class="scroll">
    <table aria-label="Logs">
      <thead>
        <tr><th>Zeit</th><th>Instanz</th><th>Level</th><th>Nachricht</th></tr>
      </thead>
      <tbody>
        {#each list.items as e (e.id)}
          <LogRow
            entry={e}
            expanded={expanded.has(e.id)}
            ontoggle={toggle}
            onfilterCorrelation={byCorrelation}
          />
        {/each}
      </tbody>
    </table>
  </div>
{/if}
{#if list.loading}<p>Lade …</p>{/if}
{#if list.nextCursor && !list.loading}
  <p><button type="button" onclick={() => list.more()}>Mehr laden</button></p>
{/if}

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
  fieldset {
    display: flex;
    flex-wrap: wrap;
    gap: 0.3rem 1rem;
    border: 1px solid var(--line);
    border-radius: 6px;
    margin: 0;
  }
  select {
    font: inherit;
    padding: 0.4rem;
  }
  .scroll {
    overflow-x: auto;
  }
  table {
    width: 100%;
    border-collapse: collapse;
    font-size: 0.9rem;
  }
  th {
    text-align: left;
    padding: 0.25rem 0.5rem;
    border-bottom: 1px solid var(--line);
  }
</style>
