<script lang="ts">
  import { onMount } from 'svelte';
  import { SvelteSet } from 'svelte/reactivity';
  import { api, ApiError, idempotencyHeaders, unwrap } from '#lib/api';
  import type { Schemas } from '#lib/api';
  import { live } from '#lib/live';
  import { formatRelative } from '#lib/format';
  import { rejectReasonLabel } from '#lib/labels';
  import ConfirmDialog from '#lib/components/ConfirmDialog.svelte';

  type Reject = Schemas['Reject'];
  type Filter = 'open' | 'RETRIED' | 'DELETED' | 'any';

  const RELOAD_DELAY_MS = 1000;
  const filterLabel: Record<Filter, string> = {
    open: 'offen',
    RETRIED: 'erneut versucht',
    DELETED: 'im Papierkorb',
    any: 'alle'
  };

  let items: Reject[] = $state([]);
  let cursor: string | null = $state(null);
  let loaded = $state(false);
  let loading = $state(false);
  let error: string | null = $state(null);
  let notice: string | null = $state(null);
  let filter: Filter = $state('open');
  const expanded = new SvelteSet<number>();
  /** Rejects with an accepted (202) command that is not yet reflected in the list. */
  const requested = new SvelteSet<number>();
  let trashTarget: Reject | null = $state(null);
  let busy = $state(false);
  let reloadTimer: ReturnType<typeof setTimeout> | undefined;

  async function load(more = false): Promise<void> {
    loading = true;
    try {
      const res = unwrap(
        await api.GET('/rejects', {
          params: { query: { resolved: filter, ...(more && cursor ? { cursor } : {}) } }
        })
      );
      items = more ? [...items, ...(res.items ?? [])] : (res.items ?? []);
      cursor = res.next_cursor ?? null;
      error = null;
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    } finally {
      loaded = true;
      loading = false;
    }
  }

  function scheduleReload(): void {
    clearTimeout(reloadTimer);
    reloadTimer = setTimeout(() => void load(), RELOAD_DELAY_MS);
  }

  /** Runs a command; maps the contract's error statuses to messages. */
  async function run(r: Reject, send: () => Promise<unknown>): Promise<void> {
    notice = null;
    error = null;
    try {
      await send();
      requested.add(r.id);
      scheduleReload();
    } catch (e) {
      if (e instanceof ApiError && e.status === 409) {
        notice = `„${r.original_name ?? r.id}“ wurde bereits bearbeitet.`;
        void load();
      } else {
        error = e instanceof Error ? e.message : String(e);
      }
    }
  }

  const retry = (r: Reject) =>
    run(r, async () =>
      unwrap(
        await api.POST('/rejects/{reject_id}/retry', {
          params: { path: { reject_id: r.id } },
          headers: idempotencyHeaders()
        })
      )
    );

  async function confirmTrash(): Promise<void> {
    const r = trashTarget;
    if (!r) return;
    busy = true;
    await run(r, async () =>
      unwrap(
        await api.POST('/rejects/{reject_id}/trash', {
          params: { path: { reject_id: r.id } },
          headers: idempotencyHeaders()
        })
      )
    );
    busy = false;
    trashTarget = null;
  }

  function toggle(id: number): void {
    if (!expanded.delete(id)) expanded.add(id);
  }

  onMount(() => {
    void load();
    const unsub = live.subscribe(
      { id: 'rejects', channels: ['events'], filter: { event_types: ['reject.*', 'trash.*'] } },
      () => scheduleReload()
    );
    return () => {
      unsub();
      clearTimeout(reloadTimer);
    };
  });
</script>

<h1>Rejects</h1>

<div class="filters">
  <label>
    Status
    <select
      bind:value={filter}
      onchange={() => {
        requested.clear();
        void load();
      }}
    >
      {#each Object.entries(filterLabel) as [value, label] (value)}
        <option {value}>{label}</option>
      {/each}
    </select>
  </label>
</div>

{#if error}
  <p class="error" role="alert">{error}</p>
{/if}
{#if notice}
  <p class="notice" role="status">{notice}</p>
{/if}

{#if loaded}
  {#if items.length === 0 && !error}
    <p>Keine Rejects.</p>
  {:else if items.length > 0}
    <table>
      <thead>
        <tr>
          <th></th><th>Datei</th><th>Grund</th><th>Dienst</th><th>Zeitpunkt</th><th>Pfad</th><th
          ></th>
        </tr>
      </thead>
      <tbody>
        {#each items as r (r.id)}
          <tr
            data-testid="reject-row"
            class:resolved={r.resolved !== null}
            aria-label={`Reject ${r.id}`}
          >
            <td>
              <button
                type="button"
                aria-expanded={expanded.has(r.id)}
                aria-label={`Details zu Reject ${r.id}`}
                onclick={() => toggle(r.id)}
              >
                {expanded.has(r.id) ? '▾' : '▸'}
              </button>
            </td>
            <td>
              {#if r.video_id != null}
                <a href={`/videos/${r.video_id}`}>{r.original_name ?? `Video ${r.video_id}`}</a>
              {:else}
                {r.original_name ?? '–'}
              {/if}
            </td>
            <td title={r.reason_code}>{rejectReasonLabel[r.reason_code]}</td>
            <td>{r.service}</td>
            <td>{formatRelative(r.created_at)}</td>
            <td><code>{r.file_path}</code></td>
            <td class="actions">
              {#if r.resolved}
                <span class="badge">{filterLabel[r.resolved]}</span>
              {:else if requested.has(r.id)}
                <span class="badge">angefordert</span>
              {:else}
                <button type="button" onclick={() => void retry(r)}>Erneut versuchen</button>
                <button
                  type="button"
                  disabled={r.video_id == null}
                  title={r.video_id == null
                    ? 'Nie ingestierte Dateien bleiben unter rejected/'
                    : undefined}
                  onclick={() => (trashTarget = r)}
                >
                  In den Papierkorb
                </button>
              {/if}
            </td>
          </tr>
          {#if expanded.has(r.id)}
            <tr class="detail" data-testid="reject-detail">
              <td></td>
              <td colspan="6">
                <pre>{r.reason_detail ?? 'Keine Detailmeldung.'}</pre>
                {#if r.event_id}<small>Event <code>{r.event_id}</code></small>{/if}
              </td>
            </tr>
          {/if}
        {/each}
      </tbody>
    </table>
    {#if cursor}
      <button onclick={() => void load(true)} disabled={loading}>Mehr laden</button>
    {/if}
  {/if}
{:else if !error}
  <p>Lade …</p>
{/if}

<ConfirmDialog
  open={trashTarget !== null}
  title="In den Papierkorb verschieben?"
  confirmLabel="In den Papierkorb"
  danger
  {busy}
  onconfirm={() => void confirmTrash()}
  oncancel={() => (trashTarget = null)}
>
  {#if trashTarget}
    <p>
      Die Datei „{trashTarget.original_name ?? trashTarget.file_path}“ wird aus
      <code>rejected/</code> in den Papierkorb verschoben. Dort kann sie wiederhergestellt oder endgültig
      gelöscht werden.
    </p>
  {/if}
</ConfirmDialog>

<style>
  .filters {
    margin-bottom: 1rem;
  }
  tr.resolved {
    opacity: 0.55;
  }
  .actions {
    white-space: nowrap;
  }
  .badge {
    padding: 0.1rem 0.5rem;
    border: 1px solid currentColor;
    border-radius: 999px;
    font-size: 0.85rem;
  }
  pre {
    margin: 0;
    white-space: pre-wrap;
  }
</style>
