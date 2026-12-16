<script lang="ts">
  import { goto } from '$app/navigation';
  import { page } from '$app/state';
  import { formatNumber, formatRelative } from '#lib/format';
  import {
    addAlias,
    ARTIST_SOURCE_LABELS,
    deleteArtist,
    getArtist,
    loadArtistVideos,
    MERGE_PREVIEW_LIMIT,
    mergeArtist,
    removeAlias,
    renameArtist,
    type Artist
  } from '#lib/artists/api';
  import { previewMerge, type MergePreview } from '#lib/artists/merge';
  import ArtistPicker, { type PickerResult } from '#lib/components/ArtistPicker.svelte';
  import ConfirmDialog from '#lib/components/ConfirmDialog.svelte';

  const id = $derived(Number(page.params.id));

  let artist: Artist | null = $state(null);
  let error: string | null = $state(null);

  // Name section
  let nameDraft = $state('');
  let keepAlias = $state(true);
  let nameBusy = $state(false);
  let nameError: string | null = $state(null);
  let nameSaved = $state(false);

  // Alias section
  let aliasDraft = $state('');
  let aliasBusy = $state(false);
  let aliasError: string | null = $state(null);

  // Dialogs (merge, delete)
  let dialog: 'merge' | 'delete' | null = $state(null);
  let busy = $state(false);
  let dialogError: string | null = $state(null);
  let mergeTarget: PickerResult | null = $state(null);
  let preview: MergePreview | null = $state(null);
  let previewTotal = $state(0);
  let previewLoading = $state(false);

  const msg = (e: unknown): string => (e instanceof Error ? e.message : String(e));

  function show(a: Artist): void {
    artist = a;
    nameDraft = a.name;
  }

  async function load(artistId: number): Promise<void> {
    artist = null;
    error = null;
    try {
      show(await getArtist(artistId));
    } catch (e) {
      error = msg(e);
    }
  }

  $effect(() => {
    void load(id);
  });

  const nameChanged = $derived.by(() => {
    const draft = nameDraft.trim();
    return draft !== '' && draft !== (artist as Artist | null)?.name;
  });

  async function saveName(): Promise<void> {
    if (!artist || !nameChanged) return;
    nameBusy = true;
    nameError = null;
    nameSaved = false;
    try {
      show(await renameArtist(artist.id, nameDraft.trim(), keepAlias));
      keepAlias = true;
      nameSaved = true;
    } catch (e) {
      nameError = msg(e);
    } finally {
      nameBusy = false;
    }
  }

  async function addAliases(): Promise<void> {
    if (!artist) return;
    // Several aliases can be entered at once, separated by commas.
    const aliases = aliasDraft
      .split(',')
      .map((s) => s.trim())
      .filter(Boolean);
    if (aliases.length === 0) return;
    aliasBusy = true;
    aliasError = null;
    try {
      // On a conflict, the aliases not yet added stay in the input for correction.
      for (let i = 0; i < aliases.length; i++) {
        show(await addAlias(artist.id, aliases[i]!));
        aliasDraft = aliases.slice(i + 1).join(', ');
      }
    } catch (e) {
      aliasError = msg(e);
    } finally {
      aliasBusy = false;
    }
  }

  async function dropAlias(alias: string): Promise<void> {
    if (!artist) return;
    aliasError = null;
    try {
      show(await removeAlias(artist.id, alias));
    } catch (e) {
      aliasError = msg(e);
    }
  }

  function open(d: 'merge' | 'delete'): void {
    dialogError = null;
    busy = false;
    mergeTarget = null;
    preview = null;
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

  const doDelete = (a: Artist) =>
    run(async () => {
      await deleteArtist(a.id);
      await goto('/artists');
    });

  const doMerge = (a: Artist) =>
    run(async () => {
      if (mergeTarget?.kind !== 'existing') throw new Error('Bitte einen Zielkünstler wählen.');
      const target = await mergeArtist(a.id, mergeTarget.artist.id);
      await goto(`/artists/${target.id}`);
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
</script>

<p><a href="/artists">← Alle Künstler</a></p>

{#if error}
  <p class="error" role="alert">{error}</p>
{:else if !artist}
  <p>Lade …</p>
{:else}
  {@const a = artist}
  <h1>{a.name}</h1>

  <dl class="props">
    <dt>Gruppe</dt>
    <dd>{a.group}</dd>
    <dt>Videos</dt>
    <dd>
      {#if a.video_count > 0}
        <a href={`/videos?artist_id=${a.id}`}>{formatNumber(a.video_count)}</a>
      {:else}
        0
      {/if}
    </dd>
    <dt>Quelle</dt>
    <dd>{ARTIST_SOURCE_LABELS[a.source]}</dd>
    <dt>Angelegt</dt>
    <dd title={new Date(a.created_at).toLocaleString('de-DE')}>{formatRelative(a.created_at)}</dd>
    <dt>Vergleichsschlüssel</dt>
    <dd><code>{a.match_key}</code></dd>
  </dl>

  <section aria-labelledby="name-heading">
    <h2 id="name-heading">Name</h2>
    <p class="meta">
      Der Name bestimmt den Bibliotheksordner. Beim Umbenennen verschiebt der Sorter die Videos in
      den neuen Ordner.
    </p>
    <form
      onsubmit={(e) => {
        e.preventDefault();
        void saveName();
      }}
    >
      <label class="field">
        Künstlername
        <input type="text" bind:value={nameDraft} oninput={() => (nameSaved = false)} />
      </label>
      {#if nameChanged}
        <label class="inline">
          <input type="checkbox" bind:checked={keepAlias} />
          Alten Namen als Alias behalten
        </label>
      {/if}
      <button type="submit" class="primary" disabled={!nameChanged || nameBusy}>
        Namen speichern
      </button>
      {#if nameSaved}<span class="ok" role="status">Gespeichert.</span>{/if}
    </form>
    {#if nameError}<p class="error" role="alert">{nameError}</p>{/if}
  </section>

  <section aria-labelledby="alias-heading">
    <h2 id="alias-heading">Aliasse</h2>
    <p class="meta">
      Aliasse werden beim Sortieren wie der Name erkannt (ohne Rücksicht auf Groß-/Kleinschreibung
      und Akzente). Videos mit einem Alias im Dateinamen landen im Ordner von „{a.name}“.
    </p>
    {#if a.aliases.length === 0}
      <p>Keine Aliasse.</p>
    {:else}
      <ul class="aliases" aria-label="Aliasse">
        {#each a.aliases as al (al.alias_key)}
          <li class="alias">
            {al.alias}
            <button
              class="x"
              aria-label={`Alias ${al.alias} entfernen`}
              onclick={() => void dropAlias(al.alias)}
            >
              ×
            </button>
          </li>
        {/each}
      </ul>
    {/if}
    <form
      class="add-alias"
      onsubmit={(e) => {
        e.preventDefault();
        void addAliases();
      }}
    >
      <label class="field">
        Neue Aliasse (kommagetrennt)
        <input type="text" bind:value={aliasDraft} />
      </label>
      <button type="submit" disabled={aliasBusy || aliasDraft.trim() === ''}>
        Alias hinzufügen
      </button>
    </form>
    {#if aliasError}<p class="error" role="alert">{aliasError}</p>{/if}
  </section>

  <section aria-labelledby="danger-heading">
    <h2 id="danger-heading">Zusammenführen und Löschen</h2>
    <p class="meta">
      Zusammenführen verschiebt alle Videos zu einem anderen Künstler; Name und Aliasse werden
      Aliasse des Ziels. Löschen ist nur ohne Videos möglich.
    </p>
    <div class="actions">
      <button onclick={() => open('merge')}>Zusammenführen</button>
      <button
        disabled={a.video_count > 0}
        title={a.video_count > 0 ? 'Hat noch Videos – erst zusammenführen' : undefined}
        onclick={() => open('delete')}
      >
        Löschen
      </button>
    </div>
  </section>

  <ConfirmDialog
    open={dialog === 'delete'}
    title="Künstler löschen"
    confirmLabel="Löschen"
    danger
    {busy}
    oncancel={close}
    onconfirm={() => void doDelete(a)}
  >
    <p>„{a.name}“ wird aus der Künstlerliste entfernt. Dateien sind nicht betroffen.</p>
    {@render err()}
  </ConfirmDialog>

  <ConfirmDialog
    open={dialog === 'merge'}
    title={`„${a.name}“ zusammenführen`}
    confirmLabel="Zusammenführen"
    danger
    busy={busy || previewLoading}
    oncancel={close}
    onconfirm={() => void doMerge(a)}
  >
    <p>
      Alle Videos von „{a.name}“ wandern zum Zielkünstler; Name und Aliasse werden Aliasse des
      Ziels.
    </p>
    <ArtistPicker
      label="Zielkünstler"
      allowNew={false}
      excludeId={a.id}
      onselect={(r) => void onTarget(a, r)}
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
  </ConfirmDialog>
{/if}

{#snippet err()}
  {#if dialogError}<p class="error" role="alert">{dialogError}</p>{/if}
{/snippet}

<style>
  .props {
    display: grid;
    grid-template-columns: max-content 1fr;
    gap: 0.3rem 1rem;
    margin-bottom: 1.5rem;
  }
  .props dt {
    color: var(--muted);
  }
  .props dd {
    margin: 0;
  }
  section {
    margin-bottom: 1.5rem;
    max-width: 40rem;
  }
  .aliases {
    display: flex;
    flex-wrap: wrap;
    list-style: none;
    padding: 0;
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
  .field,
  .inline {
    display: block;
    margin: 0.5rem 0;
  }
  .field input {
    display: block;
    width: 100%;
    box-sizing: border-box;
    margin-top: 0.25rem;
  }
  .actions {
    display: flex;
    gap: 0.5rem;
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
  .ok {
    margin-left: 0.5rem;
    color: var(--ok);
  }
  .error {
    color: var(--bad);
  }
</style>
