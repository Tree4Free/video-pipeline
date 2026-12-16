<script lang="ts">
  import { onMount } from 'svelte';
  import { formatNumber } from '#lib/format';
  import { ARTIST_GROUPS, ARTIST_SOURCE_LABELS, createArtist, type Artist } from '#lib/artists/api';
  import { api, unwrap } from '#lib/api';
  import ConfirmDialog from '#lib/components/ConfirmDialog.svelte';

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

  let creating = $state(false);
  let busy = $state(false);
  let dialogError: string | null = $state(null);
  let newName = $state('');
  let newAliases = $state('');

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

  function openCreate(): void {
    dialogError = null;
    busy = false;
    newName = '';
    newAliases = '';
    creating = true;
  }

  async function doCreate(): Promise<void> {
    busy = true;
    dialogError = null;
    try {
      const aliases = newAliases
        .split(',')
        .map((s) => s.trim())
        .filter(Boolean);
      await createArtist(newName.trim(), aliases);
      creating = false;
      await load();
    } catch (e) {
      dialogError = msg(e);
    } finally {
      busy = false;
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
  <button class="primary" onclick={openCreate}>Künstler anlegen</button>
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
    <p class="meta">
      Name, Aliasse, Zusammenführen und Löschen über die Einstellungen je Künstler.
    </p>
    <table>
      <thead>
        <tr><th>Name</th><th>Aliasse</th><th>Gruppe</th><th>Videos</th><th>Quelle</th><th></th></tr>
      </thead>
      <tbody>
        {#each items as a (a.id)}
          <tr data-testid="artist-row" aria-label={a.name}>
            <td><a href={`/artists/${a.id}`}>{a.name}</a></td>
            <td>
              {#each a.aliases as al (al.alias_key)}<span class="alias">{al.alias}</span>{/each}
            </td>
            <td>{a.group}</td>
            <td>{formatNumber(a.video_count)}</td>
            <td>{ARTIST_SOURCE_LABELS[a.source]}</td>
            <td class="actions">
              <a href={`/artists/${a.id}`} aria-label={`Einstellungen für ${a.name}`}>
                Einstellungen
              </a>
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
  open={creating}
  title="Künstler anlegen"
  confirmLabel="Anlegen"
  {busy}
  oncancel={() => (creating = false)}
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
  {#if dialogError}<p class="error" role="alert">{dialogError}</p>{/if}
</ConfirmDialog>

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
    display: inline-block;
    margin: 0 0.3rem 0.3rem 0;
    padding: 0.05rem 0.5rem;
    border: 1px solid var(--line);
    border-radius: 999px;
    font-size: 0.85rem;
  }
  .actions {
    white-space: nowrap;
  }
  .field {
    display: block;
    margin-top: 0.5rem;
  }
  .field input {
    display: block;
    width: 100%;
    box-sizing: border-box;
    margin-top: 0.25rem;
  }
  .meta {
    color: var(--muted);
    font-size: 0.85rem;
  }
  .error {
    color: var(--bad);
  }
</style>
