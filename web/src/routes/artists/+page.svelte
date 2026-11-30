<script lang="ts">
  import { onMount } from 'svelte';
  import { formatNumber } from '#lib/format';
  import {
    addAlias,
    ARTIST_GROUPS,
    createArtist,
    deleteArtist,
    loadArtistVideos,
    MERGE_PREVIEW_LIMIT,
    mergeArtist,
    removeAlias,
    renameArtist,
    type Artist
  } from '#lib/artists/api';
  import { api, unwrap } from '#lib/api';
  import { previewMerge, type MergePreview } from '#lib/artists/merge';
  import ArtistPicker, { type PickerResult } from '#lib/components/ArtistPicker.svelte';
  import ConfirmDialog from '#lib/components/ConfirmDialog.svelte';

  type Dialog =
    | { kind: 'create' }
    | { kind: 'rename'; artist: Artist }
    | { kind: 'delete'; artist: Artist }
    | { kind: 'merge'; artist: Artist };

  const SOURCE = { separator: 'Trenner', import: 'Import', manual: 'manuell' } as const;
  const SORTS = [
    ['name', 'Name'],
    ['-video_count', 'meiste Videos'],
    ['-created_at', 'zuletzt angelegt']
  ] as const;

  let items: Artist[] = $state([]);
  let cursor: string | null = $state(null);
  let total: number | null = $state(null);
  let loaded = $state(false);
  let loading = $state(false);
  let error: string | null = $state(null);
  let q = $state('');
  let group = $state('');
  let sort: string = $state('name');
  let rowError: Record<number, string> = $state({});
  let aliasDraft: Record<number, string> = $state({});

  let dialog: Dialog | null = $state(null);
  let busy = $state(false);
  let dialogError: string | null = $state(null);
  // create
  let newName = $state('');
  let newAliases = $state('');
  // rename
  let renameTo = $state('');
  let keepAlias = $state(true);
  // merge
  let mergeTarget: PickerResult | null = $state(null);
  let preview: MergePreview | null = $state(null);
  let previewTotal = $state(0);
  let previewLoading = $state(false);

  const msg = (e: unknown): string => (e instanceof Error ? e.message : String(e));

  async function load(more = false): Promise<void> {
    loading = true;
    try {
      const res = unwrap(
        await api.GET('/artists', {
          params: {
            query: {
              ...(q.trim() ? { q: q.trim() } : {}),
              ...(group ? { group } : {}),
              sort: sort as never,
              ...(more && cursor ? { cursor } : {})
            }
          }
        })
      );
      items = more ? [...items, ...(res.items ?? [])] : (res.items ?? []);
      cursor = res.next_cursor ?? null;
      total = res.total ?? null;
      error = null;
    } catch (e) {
      error = msg(e);
    } finally {
      loaded = true;
      loading = false;
    }
  }

  function replace(a: Artist): void {
    items = items.map((x) => (x.id === a.id ? a : x));
  }

  function open(d: Dialog): void {
    dialogError = null;
    busy = false;
    if (d.kind === 'create') {
      newName = '';
      newAliases = '';
    } else if (d.kind === 'rename') {
      renameTo = d.artist.name;
      keepAlias = true;
    } else if (d.kind === 'merge') {
      mergeTarget = null;
      preview = null;
    }
    dialog = d;
  }

  const close = (): void => {
    dialog = null;
  };

  async function run(action: () => Promise<void>): Promise<void> {
    busy = true;
    dialogError = null;
    try {
      await action();
      close();
    } catch (e) {
      dialogError = msg(e);
    } finally {
      busy = false;
    }
  }

  const doCreate = () =>
    run(async () => {
      const aliases = newAliases
        .split(',')
        .map((s) => s.trim())
        .filter(Boolean);
      await createArtist(newName.trim(), aliases);
      await load();
    });

  const doRename = (a: Artist) =>
    run(async () => replace(await renameArtist(a.id, renameTo.trim(), keepAlias)));

  const doDelete = (a: Artist) =>
    run(async () => {
      await deleteArtist(a.id);
      items = items.filter((x) => x.id !== a.id);
    });

  const doMerge = (a: Artist) =>
    run(async () => {
      if (mergeTarget?.kind !== 'existing') throw new Error('Bitte einen Zielkünstler wählen.');
      await mergeArtist(a.id, mergeTarget.artist.id);
      await load();
    });

  async function onTarget(a: Artist, r: PickerResult | null): Promise<void> {
    mergeTarget = r;
    preview = null;
    if (r?.kind !== 'existing') return;
    previewLoading = true;
    dialogError = null;
    try {
      const { items: videos, total: t } = await loadArtistVideos(a.id);
      previewTotal = t;
      preview = previewMerge(videos, r.artist);
    } catch (e) {
      dialogError = msg(e);
    } finally {
      previewLoading = false;
    }
  }

  async function addAliasTo(a: Artist): Promise<void> {
    const alias = (aliasDraft[a.id] ?? '').trim();
    if (!alias) return;
    try {
      replace(await addAlias(a.id, alias));
      aliasDraft = { ...aliasDraft, [a.id]: '' };
      rowError = { ...rowError, [a.id]: '' };
    } catch (e) {
      rowError = { ...rowError, [a.id]: msg(e) };
    }
  }

  async function removeAliasFrom(a: Artist, alias: string): Promise<void> {
    try {
      replace(await removeAlias(a.id, alias));
      rowError = { ...rowError, [a.id]: '' };
    } catch (e) {
      rowError = { ...rowError, [a.id]: msg(e) };
    }
  }

  onMount(() => void load());
</script>

<h1>Künstler</h1>
<p><a href="/artists/prerun">Vorlauf vor dem Erstbestand</a></p>

<div class="filters">
  <label>
    Suche
    <input type="search" bind:value={q} onchange={() => void load()} />
  </label>
  <label>
    Sortierung
    <select bind:value={sort} onchange={() => void load()}>
      {#each SORTS as [value, label] (value)}<option {value}>{label}</option>{/each}
    </select>
  </label>
  <button class="primary" onclick={() => open({ kind: 'create' })}>Künstler anlegen</button>
</div>

<div class="chips" role="group" aria-label="Buchstabengruppe">
  {#each ['', ...ARTIST_GROUPS] as g (g)}
    <button
      class="chip"
      aria-pressed={group === g}
      onclick={() => {
        group = g;
        void load();
      }}
    >
      {g === '' ? 'alle' : g}
    </button>
  {/each}
</div>

{#if error}<p class="error" role="alert">{error}</p>{/if}

{#if loaded}
  {#if items.length === 0 && !error}
    <p>Keine Künstler.</p>
  {:else if items.length > 0}
    <table>
      <thead>
        <tr><th>Name</th><th>Aliasse</th><th>Gruppe</th><th>Videos</th><th>Quelle</th><th></th></tr>
      </thead>
      <tbody>
        {#each items as a (a.id)}
          <tr data-testid="artist-row" aria-label={a.name}>
            <td>{a.name}</td>
            <td>
              {#each a.aliases as al (al.alias_key)}
                <span class="alias">
                  {al.alias}
                  <button
                    class="x"
                    aria-label={`Alias ${al.alias} entfernen`}
                    onclick={() => void removeAliasFrom(a, al.alias)}
                  >
                    ×
                  </button>
                </span>
              {/each}
              <form
                class="add-alias"
                onsubmit={(e) => {
                  e.preventDefault();
                  void addAliasTo(a);
                }}
              >
                <input
                  type="text"
                  aria-label={`Neuer Alias für ${a.name}`}
                  bind:value={aliasDraft[a.id]}
                />
                <button type="submit">Alias hinzufügen</button>
              </form>
              {#if rowError[a.id]}<div class="error" role="alert">{rowError[a.id]}</div>{/if}
            </td>
            <td>{a.group}</td>
            <td>{formatNumber(a.video_count)}</td>
            <td>{SOURCE[a.source]}</td>
            <td class="actions">
              <button onclick={() => open({ kind: 'rename', artist: a })}>Umbenennen</button>
              <button onclick={() => open({ kind: 'merge', artist: a })}>Zusammenführen</button>
              <button
                disabled={a.video_count > 0}
                title={a.video_count > 0 ? 'Hat noch Videos – erst zusammenführen' : undefined}
                onclick={() => open({ kind: 'delete', artist: a })}
              >
                Löschen
              </button>
            </td>
          </tr>
        {/each}
      </tbody>
    </table>
    {#if cursor}
      <button onclick={() => void load(true)} disabled={loading}>Mehr laden</button>
    {/if}
    {#if total !== null}<p class="meta">{total} Künstler</p>{/if}
  {/if}
{:else if !error}
  <p>Lade …</p>
{/if}

<ConfirmDialog
  open={dialog?.kind === 'create'}
  title="Künstler anlegen"
  confirmLabel="Anlegen"
  {busy}
  oncancel={close}
  onconfirm={() => void doCreate()}
>
  <label class="field">
    Name
    <input type="text" bind:value={newName} />
  </label>
  <label class="field">
    Aliasse (kommagetrennt, optional)
    <input type="text" bind:value={newAliases} />
  </label>
  {@render err()}
</ConfirmDialog>

<ConfirmDialog
  open={dialog?.kind === 'rename'}
  title="Künstler umbenennen"
  confirmLabel="Umbenennen"
  {busy}
  oncancel={close}
  onconfirm={() => dialog?.kind === 'rename' && void doRename(dialog.artist)}
>
  <label class="field">
    Neuer Name
    <input type="text" bind:value={renameTo} />
  </label>
  <label class="inline">
    <input type="checkbox" bind:checked={keepAlias} />
    Alten Namen als Alias behalten
  </label>
  {@render err()}
</ConfirmDialog>

<ConfirmDialog
  open={dialog?.kind === 'delete'}
  title="Künstler löschen"
  confirmLabel="Löschen"
  danger
  {busy}
  oncancel={close}
  onconfirm={() => dialog?.kind === 'delete' && void doDelete(dialog.artist)}
>
  <p>
    „{dialog?.kind === 'delete' ? dialog.artist.name : ''}“ wird aus der Künstlerliste entfernt.
    Dateien sind nicht betroffen.
  </p>
  {@render err()}
</ConfirmDialog>

<ConfirmDialog
  open={dialog?.kind === 'merge'}
  title={dialog?.kind === 'merge' ? `„${dialog.artist.name}“ zusammenführen` : 'Zusammenführen'}
  confirmLabel="Zusammenführen"
  danger
  busy={busy || previewLoading}
  oncancel={close}
  onconfirm={() => dialog?.kind === 'merge' && void doMerge(dialog.artist)}
>
  {#if dialog?.kind === 'merge'}
    {@const src = dialog.artist}
    <p>
      Alle Videos von „{src.name}“ wandern zum Zielkünstler; Name und Aliasse werden Aliasse des
      Ziels.
    </p>
    <ArtistPicker
      label="Zielkünstler"
      allowNew={false}
      excludeId={src.id}
      onselect={(r) => void onTarget(src, r)}
    />
    {#if previewLoading}<p>Lade Vorschau …</p>{/if}
    {#if preview}
      <h3>Ordnerverschiebungen ({preview.moves.length})</h3>
      {#if preview.moves.length === 0}
        <p class="meta">Keine Dateien müssen verschoben werden.</p>
      {:else}
        <ul class="moves" aria-label="Ordnerverschiebungen">
          {#each preview.moves as m (m.videoId)}
            <li><code>{m.from}</code> → <code>{m.to}</code></li>
          {/each}
        </ul>
      {/if}
      {#if preview.skipped > 0}
        <p class="meta">{preview.skipped} Videos ohne Bibliothekspfad werden nicht verschoben.</p>
      {/if}
      {#if previewTotal > MERGE_PREVIEW_LIMIT}
        <p class="meta">
          Vorschau auf die ersten {MERGE_PREVIEW_LIMIT} von {previewTotal} Videos beschränkt.
        </p>
      {/if}
      <p class="meta">Vorschau; Kollisionen löst der Sorter.</p>
    {/if}
    {@render err()}
  {/if}
</ConfirmDialog>

{#snippet err()}
  {#if dialogError}<p class="error" role="alert">{dialogError}</p>{/if}
{/snippet}

<style>
  .filters {
    display: flex;
    gap: 1rem;
    align-items: end;
    margin-bottom: 0.75rem;
  }
  .chips {
    display: flex;
    gap: 0.4rem;
    flex-wrap: wrap;
    margin-bottom: 1rem;
  }
  .chip[aria-pressed='true'] {
    background: var(--accent);
    border-color: var(--accent);
    color: #fff;
  }
  .alias {
    display: inline-flex;
    gap: 0.2rem;
    align-items: center;
    margin: 0 0.3rem 0.3rem 0;
    padding: 0.05rem 0.5rem;
    border: 1px solid var(--line);
    border-radius: 999px;
    font-size: 0.85rem;
  }
  .x {
    padding: 0 0.3rem;
    border: none;
    background: none;
  }
  .add-alias {
    display: flex;
    gap: 0.4rem;
  }
  .actions {
    white-space: nowrap;
  }
  .field,
  .inline {
    display: block;
    margin-top: 0.5rem;
  }
  .field input {
    display: block;
    width: 100%;
    box-sizing: border-box;
    margin-top: 0.25rem;
  }
  .moves {
    max-height: 12rem;
    overflow: auto;
    padding-left: 1.2rem;
    font-size: 0.85rem;
  }
  .meta {
    color: var(--muted);
    font-size: 0.85rem;
  }
  .error {
    color: var(--bad);
  }
</style>
