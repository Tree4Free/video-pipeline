<script lang="ts">
  import { onDestroy, onMount } from 'svelte';
  import { live } from '#lib/live';
  import { formatNumber, formatRelative } from '#lib/format';
  import {
    forecast,
    PrerunState,
    toImportRequest,
    type CandidateRow,
    type RowAction
  } from '#lib/artists/prerun.svelte';
  import ArtistPicker, { type PickerResult } from '#lib/components/ArtistPicker.svelte';
  import ConfirmDialog from '#lib/components/ConfirmDialog.svelte';
  import StatTile from '#lib/components/StatTile.svelte';

  const PAGE = 100;
  const ACTIONS: [RowAction, string][] = [
    ['import', 'Import'],
    ['alias', 'Alias'],
    ['skip', 'Verwerfen']
  ];

  const s = new PrerunState();
  let sort: 'files' | 'name' = $state('files');
  let q = $state('');
  let shown = $state(PAGE);
  let confirmScan = $state(false);
  let confirmImport = $state(false);
  let showExamples = $state(false);

  const result = $derived(s.result);
  const completed = $derived(result?.status === 'completed');
  const plan = $derived(toImportRequest(s.rows));
  const fc = $derived(forecast(s.rows, result?.unorganized_forecast ?? 0));
  const counts = $derived({
    news: plan.request.artists.filter((a) => a.alias_of === undefined).length,
    aliases: plan.request.artists.filter((a) => a.alias_of !== undefined).length,
    skipped: s.rows.filter((r) => r.action === 'skip').length,
    known: s.rows.filter((r) => r.known).length
  });
  const visible = $derived.by(() => {
    const needle = q.trim().toLowerCase();
    const rows = s.rows.filter((r) => !needle || r.name.toLowerCase().includes(needle));
    return rows.sort((a, b) =>
      sort === 'files' ? b.file_count - a.file_count : a.name.localeCompare(b.name)
    );
  });

  function setAction(r: CandidateRow, action: RowAction): void {
    r.action = action;
    if (action === 'alias' && !r.aliasOf && r.similar_to[0]) {
      r.aliasOf = r.similar_to[0];
      r.suggested = true;
    }
    s.persist();
  }

  function pickAlias(r: CandidateRow, p: PickerResult | null): void {
    r.aliasOf = p?.kind === 'existing' ? { id: p.artist.id, name: p.artist.name } : null;
    r.suggested = false;
    s.persist();
  }

  function importAllWithoutSimilar(): void {
    for (const r of s.rows) if (!r.known && r.similar_to.length === 0) r.action = 'import';
    s.persist();
  }

  function skipAllKnown(): void {
    for (const r of s.rows) if (r.known) r.action = 'skip';
    s.persist();
  }

  const onScan = (): void => {
    if (completed && s.rows.length > 0) confirmScan = true;
    else void s.start();
  };

  async function runScan(): Promise<void> {
    confirmScan = false;
    await s.start();
  }

  async function runImport(): Promise<void> {
    if (await s.doImport()) confirmImport = false;
  }

  onMount(() => {
    void s.refresh();
    const unsub = live.subscribe(
      {
        id: 'artist-prerun',
        channels: ['events'],
        filter: { event_types: ['artist.prerun_completed'] }
      },
      () => void s.refresh()
    );
    return unsub;
  });
  onDestroy(() => s.destroy());
</script>

<h1>Vorlauf vor dem Erstbestand</h1>
<p><a href="/artists">← zurück zur Künstlerliste</a></p>

<section class="head">
  {#if !s.loaded}
    <p>Lade …</p>
  {:else if !result}
    <p>Noch kein Vorlauf.</p>
  {:else if result.status === 'running'}
    <p role="status">Vorlauf läuft …</p>
  {:else if result.status === 'failed'}
    <p class="error" role="alert">Der letzte Vorlauf ist fehlgeschlagen. Bitte neu starten.</p>
  {:else}
    <p>
      Letzter Vorlauf: gestartet {formatRelative(result.started_at)}, abgeschlossen
      {formatRelative(result.completed_at)}.
    </p>
  {/if}
  <button class="primary" disabled={s.starting || s.running} onclick={onScan}>Scan starten</button>
</section>

{#if s.notice}<p role="status">{s.notice}</p>{/if}
{#if s.error}<p class="error" role="alert">{s.error}</p>{/if}

{#if completed}
  <section class="tiles" aria-label="Prognose">
    <StatTile label="Gescannte Dateien" value={formatNumber(result?.files_scanned)} />
    <StatTile label="Kandidaten (gesamt)" value={formatNumber(s.rows.length)} />
    <StatTile label="davon bekannt" value={formatNumber(counts.known)} />
    <StatTile label="würde importiert (Dateien)" value={formatNumber(fc.importFiles)} />
    <StatTile label="verworfen (Dateien)" value={formatNumber(fc.skipFiles)} />
    <StatTile label="in _Unsortiert ≈" value={formatNumber(fc.unorganized)} />
  </section>
  <p class="meta">
    „≈“: Die Prognose des Servers gilt für den Import aller Kandidaten. Jeder verworfene, noch nicht
    bekannte Kandidat erhöht die Zahl um seine Dateien.
  </p>
  {#if (result?.unorganized_examples ?? []).length > 0}
    <button
      class="link"
      aria-expanded={showExamples}
      onclick={() => (showExamples = !showExamples)}
    >
      Beispiele für _Unsortiert
    </button>
    {#if showExamples}
      <ul>
        {#each result?.unorganized_examples ?? [] as ex (ex)}<li>{ex}</li>{/each}
      </ul>
    {/if}
  {/if}

  <div class="filters">
    <label>
      Suche
      <input type="search" bind:value={q} oninput={() => (shown = PAGE)} />
    </label>
    <label>
      Sortierung
      <select bind:value={sort}>
        <option value="files">Dateien</option>
        <option value="name">Name</option>
      </select>
    </label>
    <button onclick={importAllWithoutSimilar}>Alle ohne Ähnlichkeit importieren</button>
    <button onclick={skipAllKnown}>Alle bekannten verwerfen</button>
  </div>

  <table>
    <thead>
      <tr><th>Name</th><th>Dateien</th><th>Beispiele</th><th>Status</th><th>Aktion</th></tr>
    </thead>
    <tbody>
      {#each visible.slice(0, shown) as r (r.name)}
        <tr data-testid="candidate-row" aria-label={r.name}>
          <td>
            <input
              type="text"
              aria-label={`Name ${r.name}`}
              bind:value={r.edited}
              oninput={() => s.persist()}
              aria-invalid={r.action !== 'skip' && r.edited.trim() === ''}
            />
          </td>
          <td>{formatNumber(r.file_count)}</td>
          <td class="meta" title={r.examples.join('\n')}>{r.examples.join(', ')}</td>
          <td>
            {#if r.known}<span class="meta">bereits bekannt</span>{/if}
            {#if r.similar_to.length > 0}
              <span class="meta">ähnlich zu {r.similar_to.map((x) => x.name).join(', ')}</span>
            {/if}
          </td>
          <td>
            <div class="seg" role="group" aria-label={`Aktion ${r.name}`}>
              {#each ACTIONS as [a, label] (a)}
                <button aria-pressed={r.action === a} onclick={() => setAction(r, a)}>
                  {label}
                </button>
              {/each}
            </div>
            {#if r.action === 'alias'}
              <p class="meta">
                {#if r.aliasOf}
                  Alias von <strong>{r.aliasOf.name}</strong>{r.suggested ? ' (Vorschlag)' : ''}
                {:else}
                  Zielkünstler wählen
                {/if}
              </p>
              <ArtistPicker label="Alias von" allowNew={false} onselect={(p) => pickAlias(r, p)} />
            {/if}
          </td>
        </tr>
      {/each}
    </tbody>
  </table>
  {#if visible.length > shown}
    <button onclick={() => (shown += PAGE)}>
      Mehr anzeigen ({visible.length - shown} weitere)
    </button>
  {/if}

  {#if s.importAccepted}
    <p role="status">Import angenommen. <a href="/artists">Zur Künstlerliste</a></p>
  {/if}
  {#if plan.merged.length > 0}
    <p class="meta">Doppelte Namen werden zusammengeführt: {plan.merged.join(', ')}</p>
  {/if}
  {#if plan.invalid.length > 0}
    <p class="error" role="alert">
      Name oder Zielkünstler fehlt bei: {plan.invalid.join(', ')}
    </p>
  {/if}
  <p>
    <button
      class="primary"
      disabled={plan.invalid.length > 0 || plan.request.artists.length === 0 || s.importing}
      onclick={() => {
        s.importError = null;
        confirmImport = true;
      }}
    >
      {plan.request.artists.length} Künstler importieren
    </button>
  </p>
{/if}

<ConfirmDialog
  open={confirmScan}
  title="Scan erneut starten?"
  confirmLabel="Scan starten"
  danger
  busy={s.starting}
  onconfirm={() => void runScan()}
  oncancel={() => (confirmScan = false)}
>
  Ein neuer Scan verwirft die bisherige Bearbeitung der Kandidaten.
</ConfirmDialog>

<ConfirmDialog
  open={confirmImport}
  title="Import bestätigen"
  confirmLabel="Importieren"
  busy={s.importing}
  onconfirm={() => void runImport()}
  oncancel={() => (confirmImport = false)}
>
  <ul>
    <li>{counts.news} neue Künstler</li>
    <li>{counts.aliases} als Alias bestehender Künstler</li>
    <li>{counts.skipped} verworfen</li>
  </ul>
  {#if s.importError}<p class="error" role="alert">{s.importError}</p>{/if}
</ConfirmDialog>

<style>
  .head,
  .filters {
    display: flex;
    gap: 1rem;
    align-items: end;
    flex-wrap: wrap;
    margin-bottom: 0.75rem;
  }
  .tiles {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(11rem, 1fr));
    gap: 0.6rem;
    margin: 1rem 0 0.5rem;
  }
  .seg {
    display: inline-flex;
    gap: 0.2rem;
  }
  .seg button[aria-pressed='true'] {
    background: var(--accent);
    border-color: var(--accent);
    color: #fff;
  }
  td input[type='text'] {
    width: 100%;
    box-sizing: border-box;
  }
  .meta {
    color: var(--muted);
    font-size: 0.85rem;
  }
  .link {
    border: none;
    background: none;
    padding: 0;
    text-decoration: underline;
  }
</style>
