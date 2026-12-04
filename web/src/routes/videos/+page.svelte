<script lang="ts">
  import { onDestroy, onMount, untrack } from 'svelte';
  import { goto } from '$app/navigation';
  import { page } from '$app/state';
  import { api } from '#lib/api';
  import type { Schemas } from '#lib/api';
  import { countActive, parseFilters, toSearch } from '#lib/url-state';
  import {
    ADVANCED_KEYS,
    ENCODE_STATUSES,
    ORIGINS,
    SEARCH_KEY,
    SORTS,
    VIDEO_FILTER_SPEC as SPEC,
    VIDEO_STATUSES,
    type VideoFilters
  } from '#lib/videos/filters';
  import { VideoList } from '#lib/videos/list.svelte';
  import { MAX_IDS, VideoSelection } from '#lib/videos/selection.svelte';
  import { formatBytes, formatDuration, formatRelative } from '#lib/format';
  import { encodeStatusLabel } from '#lib/labels';
  import {
    loadProfileNames,
    reencodeCandidates,
    retryEncodes,
    selectForEncoding,
    summarizeSelection
  } from '#lib/encode/api';
  import EncodeStatusBadge from '#lib/components/EncodeStatusBadge.svelte';
  import ConfirmDialog from '#lib/components/ConfirmDialog.svelte';
  import RenameDialog from '#lib/videos/RenameDialog.svelte';
  import { RenameTracker } from '#lib/videos/rename.svelte';
  import { errorMessage, renameVideo } from '#lib/videos/rename';
  import { nfc, splitFileName } from '#lib/naming';
  import { live } from '#lib/live';

  const MIB = 1024 * 1024;
  const RETRY_MAX = 100;
  const list = new VideoList();
  const selection = new VideoSelection();
  const initial = parseFilters<VideoFilters>(page.url, SPEC);
  let filters: VideoFilters = $state(initial);
  let qInput = $state(initial.q);
  let artists: Schemas['Artist'][] = $state([]);
  let timer: ReturnType<typeof setTimeout> | undefined;
  let profiles: string[] = $state([]);
  let profile = $state('');
  let busy = $state(false);
  let actionMessage: string | null = $state(null);
  let actionError: string | null = $state(null);
  /** Videos waiting for the “encode again” confirmation. */
  let reencodeIds: number[] | null = $state(null);

  const renames = new RenameTracker();
  let renameTarget: Schemas['VideoSummary'] | null = $state(null);
  let renameBusy = $state(false);
  let renameError: string | null = $state(null);
  let renameOpener: HTMLElement | null = null;

  const key = $derived(toSearch(filters, SPEC));
  const advancedCount = $derived(countActive(filters, SPEC, ADVANCED_KEYS));
  let open = $state(countActive(initial, SPEC, ADVANCED_KEYS) > 0);

  onDestroy(() => renames.dispose());

  $effect(() =>
    live.subscribe(
      {
        id: 'videos-rename',
        channels: ['events'],
        filter: { event_types: ['library.moved', 'sort.failed'] }
      },
      (m) => {
        const p = renames.apply(m);
        if (p) {
          list.patch(p.videoId, {
            stored_path: p.storedPath,
            ...(p.title ? { title: p.title } : {})
          });
        }
      }
    )
  );

  function openRename(v: Schemas['VideoSummary'], e: Event) {
    renameOpener = e.currentTarget as HTMLElement;
    renameError = null;
    renameTarget = v;
  }

  function closeRename() {
    renameTarget = null;
    renameError = null;
    renameOpener?.focus();
  }

  async function submitRename(title: string) {
    const v = renameTarget;
    const ext = v?.stored_path ? splitFileName(v.stored_path)?.ext : undefined;
    if (!v || ext === undefined) return;
    renameBusy = true;
    renameError = null;
    const name = nfc(title);
    try {
      const accepted = await renameVideo(v.id, name);
      renames.start(v.id, accepted, name, ext);
      closeRename();
    } catch (e) {
      renameError = errorMessage(e);
    } finally {
      renameBusy = false;
    }
  }

  const renameable = (v: Schemas['VideoSummary']) => v.status === 'STORED' && !!v.stored_path;
  const fileName = (v: Schemas['VideoSummary']) => v.stored_path?.split('/').at(-1) ?? '';

  onMount(() => {
    void loadProfileNames().then((p) => (profiles = p));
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
        void goto(page.url.pathname + k, { replace: true, reset: false });
      }
      selection.clear();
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

  const mib = (bytes: number | null) => (bytes === null ? '' : Math.round(bytes / MIB));
  const sizeInput = (e: Event) => {
    const n = num(e);
    return n === null ? null : Math.round(n * MIB);
  };
  const codecList = (e: Event) =>
    (e.currentTarget as HTMLInputElement).value
      .split(',')
      .map((c) => c.trim().toLowerCase())
      .filter(Boolean);

  const failedSelected = $derived(
    selection.allMatching
      ? []
      : list.items.filter((v) => selection.ids.has(v.id) && v.encode_status === 'FAILED')
  );
  const selectedCount = $derived(selection.count(list.total));
  const allVisible = $derived(
    list.items.length > 0 && list.items.every((v) => selection.ids.has(v.id))
  );
  const tooLarge = $derived(selection.tooLarge(list.total));

  async function run(fn: () => Promise<void>) {
    busy = true;
    actionError = null;
    actionMessage = null;
    try {
      await fn();
    } catch (e) {
      actionError = e instanceof Error ? e.message : String(e);
    } finally {
      busy = false;
    }
  }

  const finish = async () => {
    selection.clear();
    await list.reload($state.snapshot(filters));
  };

  const queue = () =>
    run(async () => {
      const res = await selectForEncoding({
        action: 'queue',
        confirm_reencode: false,
        ...(profile ? { profile } : {}),
        ...selection.target($state.snapshot(filters))
      });
      actionMessage = summarizeSelection(res);
      const again = reencodeCandidates(res);
      if (again.length > 0) {
        reencodeIds = again;
        return;
      }
      await finish();
    });

  const confirmReencode = () =>
    run(async () => {
      const ids = reencodeIds ?? [];
      let taken = 0;
      for (let i = 0; i < ids.length; i += MAX_IDS) {
        const res = await selectForEncoding({
          action: 'queue',
          confirm_reencode: true,
          ...(profile ? { profile } : {}),
          video_ids: ids.slice(i, i + MAX_IDS)
        });
        taken += res.items.length;
      }
      reencodeIds = null;
      actionMessage = `${taken} bereits kodierte Videos erneut übernommen`;
      await finish();
    });

  const cancelReencode = () => {
    reencodeIds = null;
    void finish();
  };

  const setExcluded = (action: 'exclude' | 'include') =>
    run(async () => {
      const res = await selectForEncoding({
        action,
        confirm_reencode: false,
        ...selection.target($state.snapshot(filters))
      });
      actionMessage = summarizeSelection(res);
      await finish();
    });

  const retry = () =>
    run(async () => {
      const out = await retryEncodes(
        failedSelected.slice(0, RETRY_MAX).map((v) => v.id),
        profile || undefined
      );
      actionMessage = `${out.ok.length} Wiederholungen angefordert`;
      if (out.failed.length > 0) {
        actionError = out.failed.map((f) => `Video ${f.id}: ${f.message}`).join('; ');
      }
      await finish();
    });

  function reset() {
    clearTimeout(timer);
    filters = parseFilters<VideoFilters>(new URLSearchParams(), SPEC);
    qInput = '';
  }

  /** Same rule as the API: hidden statuses are off unless switched on or asked for by status. */
  const hidingStatuses = $derived(filters.include_hidden !== true && filters.status.length === 0);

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
    <label class="inline">
      <input
        type="checkbox"
        checked={filters.include_hidden === true}
        onchange={(e) => (filters.include_hidden = e.currentTarget.checked ? true : null)}
      />
      Verworfene, abgewiesene und ersetzte anzeigen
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

  <fieldset>
    <legend>Encode-Status</legend>
    {#each ENCODE_STATUSES as s (s)}
      <label class="inline">
        <input
          type="checkbox"
          checked={filters.encode_status.includes(s)}
          onchange={(e) =>
            (filters.encode_status = e.currentTarget.checked
              ? [...filters.encode_status, s]
              : filters.encode_status.filter((x) => x !== s))}
        />
        {encodeStatusLabel[s]}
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
      <label>
        Größe min (MiB)
        <input
          type="number"
          min="0"
          value={mib(filters.min_size_bytes)}
          oninput={(e) => (filters.min_size_bytes = sizeInput(e))}
        />
      </label>
      <label>
        Größe max (MiB)
        <input
          type="number"
          min="0"
          value={mib(filters.max_size_bytes)}
          oninput={(e) => (filters.max_size_bytes = sizeInput(e))}
        />
      </label>
      <label>
        Codec (kommagetrennt)
        <input value={filters.codec.join(', ')} onchange={(e) => (filters.codec = codecList(e))} />
      </label>
      <label>
        Codec ausschließen
        <input
          value={filters.exclude_codec.join(', ')}
          onchange={(e) => (filters.exclude_codec = codecList(e))}
        />
      </label>
      <label>
        Bits pro Pixel min
        <input
          type="number"
          min="0"
          step="0.01"
          value={filters.min_bits_per_pixel ?? ''}
          oninput={(e) => (filters.min_bits_per_pixel = num(e))}
        />
      </label>
      <label>
        Bits pro Pixel max
        <input
          type="number"
          min="0"
          step="0.01"
          value={filters.max_bits_per_pixel ?? ''}
          oninput={(e) => (filters.max_bits_per_pixel = num(e))}
        />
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
  {#if selectedCount > 0}
    <div class="toolbar" role="toolbar" aria-label="Auswahl">
      <span data-testid="selected">
        {selection.allMatching ? 'ca. ' : ''}{selectedCount} ausgewählt
      </span>
      {#if allVisible && !selection.allMatching && list.total !== null && list.total > list.items.length}
        <button type="button" class="link" onclick={() => selection.selectAllMatching()}>
          Alle {list.total} Treffer auswählen
        </button>
      {/if}
      <button type="button" class="link" onclick={() => selection.clear()}>Auswahl aufheben</button>
      <label class="inline">
        Profil
        <select bind:value={profile} disabled={busy}>
          <option value="">automatisch (Regeln)</option>
          {#each profiles as p (p)}<option value={p}>{p}</option>{/each}
        </select>
      </label>
      <button
        type="button"
        class="primary"
        disabled={busy || tooLarge}
        onclick={() => void queue()}
      >
        Kodieren
      </button>
      <button type="button" disabled={busy || tooLarge} onclick={() => void setExcluded('exclude')}>
        Nicht kodieren
      </button>
      <button type="button" disabled={busy || tooLarge} onclick={() => void setExcluded('include')}>
        Wieder zulassen
      </button>
      {#if failedSelected.length > 0}
        <button type="button" disabled={busy} onclick={() => void retry()}>Erneut versuchen</button>
      {/if}
      {#if tooLarge}
        <span class="error">
          Zu viele Videos: höchstens {selection.allMatching ? '10000' : MAX_IDS} pro Aktion.
        </span>
      {/if}
    </div>
  {/if}
  {#if actionMessage}<p role="status">{actionMessage}</p>{/if}
  {#if actionError}<p class="error" role="alert">{actionError}</p>{/if}
  <table>
    <thead>
      <tr>
        <th>
          <input
            type="checkbox"
            aria-label="Alle sichtbaren auswählen"
            checked={allVisible}
            onchange={(e) => selection.setVisible(list.items, e.currentTarget.checked)}
          />
        </th>
        <th>Name</th><th>Status</th><th>Encoding</th><th>Künstler</th><th>Dauer</th><th>
          Größe (vorher → nachher)
        </th>
        <th>Codec</th><th>Aktualisiert</th><th>Aktionen</th>
      </tr>
    </thead>
    <tbody>
      {#each list.items as v (v.id)}
        <tr>
          <td>
            <input
              type="checkbox"
              aria-label={`Auswählen: ${v.original_name}`}
              checked={selection.ids.has(v.id)}
              onchange={() => selection.toggle(v.id)}
            />
          </td>
          <td>
            <a href={`/videos/${v.id}`}>{v.original_name}</a>
            {#if renameable(v)}<div class="meta">{fileName(v)}</div>{/if}
            {#if renames.entries[v.id]}
              {@const r = renames.entries[v.id]!}
              {#if r.state === 'pending'}
                <div class="meta" role="status">Umbenennung angefordert …</div>
              {:else if r.state === 'done'}
                <div class="meta" role="status">{r.message}</div>
              {:else if r.state === 'failed'}
                <div class="error" role="alert">{r.message}</div>
              {:else}
                <div class="error" role="alert">
                  {r.message} Status unter <a href="/services">Dienste</a> und
                  <a href="/logs">Logs</a> prüfen.
                </div>
              {/if}
            {/if}
          </td>
          <td>
            {v.status}
            {#if v.stalled}<span class="error">▲ hängt</span>{/if}
          </td>
          <td><EncodeStatusBadge status={v.encode_status} detail={v.encode_detail} /></td>
          <td>{v.artist?.name ?? ''}</td>
          <td>{formatDuration(v.duration_s)}</td>
          <td>{formatBytes(v.src_size_bytes)} → {formatBytes(v.size_bytes)}</td>
          <td>{v.video_codec ?? ''}</td>
          <td>{formatRelative(v.updated_at)}</td>
          <td>
            {#if renameable(v)}
              <button
                type="button"
                aria-label={`Umbenennen: ${v.original_name}`}
                disabled={renames.entries[v.id]?.state === 'pending'}
                onclick={(e) => openRename(v, e)}
              >
                Umbenennen
              </button>
            {/if}
          </td>
        </tr>
      {/each}
    </tbody>
  </table>
{/if}

<ConfirmDialog
  open={reencodeIds !== null}
  title="Erneut kodieren?"
  confirmLabel="Erneut kodieren"
  danger
  {busy}
  onconfirm={() => void confirmReencode()}
  oncancel={cancelReencode}
>
  <p>
    {reencodeIds?.length ?? 0} Videos sind bereits kodiert. Erneut verlustbehaftet kodieren?
  </p>
</ConfirmDialog>

<RenameDialog
  video={renameTarget}
  busy={renameBusy}
  error={renameError}
  onsubmit={(t) => void submitRename(t)}
  oncancel={closeRename}
/>

{#if list.loading}<p>Lade …</p>{/if}
{#if list.nextCursor && !list.loading}
  <p><button onclick={() => list.loadMore()}>Mehr laden</button></p>
{/if}
{#if hidingStatuses}
  <p class="hint" data-testid="hidden-hint">
    Verworfene, abgewiesene und ersetzte Videos sind ausgeblendet.
  </p>
{/if}

<style>
  .meta {
    color: var(--muted, inherit);
    font-size: 0.85rem;
  }
  .error {
    color: var(--bad);
  }
  .hint {
    color: var(--muted, inherit);
    font-size: 0.9em;
  }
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
  .toolbar {
    display: flex;
    flex-wrap: wrap;
    gap: 0.5rem 0.8rem;
    align-items: center;
    margin: 0.5rem 0;
  }
  button.link {
    border: none;
    background: none;
    color: var(--accent, inherit);
    text-decoration: underline;
    padding: 0;
    cursor: pointer;
  }
  select {
    font: inherit;
    padding: 0.4rem;
  }
</style>
