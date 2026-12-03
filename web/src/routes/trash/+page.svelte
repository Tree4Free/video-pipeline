<script lang="ts">
  import { onMount } from 'svelte';
  import { api, ApiError, idempotencyHeaders, unwrap } from '#lib/api';
  import type { Schemas } from '#lib/api';
  import { live } from '#lib/live';
  import { formatBytes, formatRelative } from '#lib/format';
  import { trashKindLabel } from '#lib/labels';
  import ConfirmDialog from '#lib/components/ConfirmDialog.svelte';

  type Entry = Schemas['TrashEntry'];
  type Summary = Schemas['TrashSummary'];

  const RELOAD_DELAY_MS = 500;
  const CONFIRM_WORD = 'LÖSCHEN';
  /** The sorter confirms a purge with `trash.purged`; without it the entry stays listed. */
  const PURGE_CONFIRM_TIMEOUT_MS = 30_000;

  let summary: Summary | null = $state(null);
  let items: Entry[] = $state([]);
  let cursor: string | null = $state(null);
  let loaded = $state(false);
  let loading = $state(false);
  let error: string | null = $state(null);
  let notice: string | null = $state(null);
  /** `entry` = single purge, `all` = empty the whole trash. */
  let purgeTarget: Entry | 'all' | null = $state(null);
  let busy = $state(false);
  let reloadTimer: ReturnType<typeof setTimeout> | undefined;
  /** IDs of entries whose purge was accepted (202) but not yet confirmed (entry still listed). */
  let pending: number[] = $state([]);
  /** Why a requested purge does not complete (sorter not running / no confirmation). */
  let purgeProblem: { kind: 'sorter'; text: string } | { kind: 'timeout'; count: number } | null =
    $state(null);
  let confirmTimer: ReturnType<typeof setTimeout> | undefined;

  async function load(more = false): Promise<void> {
    loading = true;
    try {
      const [s, list] = await Promise.all([
        more ? Promise.resolve(summary) : api.GET('/trash/summary').then(unwrap),
        api.GET('/trash', { params: { query: more && cursor ? { cursor } : {} } }).then(unwrap)
      ]);
      summary = s;
      items = more ? [...items, ...(list.items ?? [])] : (list.items ?? []);
      cursor = list.next_cursor ?? null;
      error = null;
      prunePending();
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    } finally {
      loaded = true;
      loading = false;
    }
  }

  /** Drops entries that are gone from the list (purge confirmed) from `pending`. */
  function prunePending(): void {
    if (pending.length === 0) return;
    pending = pending.filter((id) => items.some((e) => e.id === id));
    if (pending.length === 0) {
      clearTimeout(confirmTimer);
      purgeProblem = null;
    }
  }

  /** Reason text when no sorter instance is online and running, else `null`. */
  async function sorterProblem(): Promise<string | null> {
    try {
      const res = unwrap(await api.GET('/services'));
      const sorters = (res.items ?? []).filter((s) => s.service === 'sorter');
      if (sorters.some((s) => s.status === 'online' && !s.paused)) return null;
      const s = sorters[0];
      let state = 'offline';
      if (s?.paused) state = 'pausiert';
      else if (s?.status === 'degraded') state = `eingeschränkt: ${s.status_detail ?? 'unbekannt'}`;
      return `Sorter ist ${state} – das Löschen wird erst ausgeführt, wenn er wieder läuft.`;
    } catch {
      return null; // The status check is best effort; the timeout still reports.
    }
  }

  /** Marks accepted purges as pending, checks the sorter and arms the confirmation timeout. */
  async function trackPurge(ids: number[]): Promise<void> {
    pending = ids.filter((id) => items.some((e) => e.id === id));
    if (pending.length === 0) return;
    clearTimeout(confirmTimer);
    confirmTimer = setTimeout(() => void confirmTimeout(), PURGE_CONFIRM_TIMEOUT_MS);
    const problem = await sorterProblem();
    if (problem && pending.length > 0) purgeProblem = { kind: 'sorter', text: problem };
  }

  async function confirmTimeout(): Promise<void> {
    await load();
    if (pending.length === 0) return;
    purgeProblem = { kind: 'timeout', count: pending.length };
    pending = [];
  }

  function scheduleReload(): void {
    clearTimeout(reloadTimer);
    reloadTimer = setTimeout(() => void load(), RELOAD_DELAY_MS);
  }

  /** Runs a command; 409 shows `conflict` and reloads, everything else shows the problem detail. */
  async function run(send: () => Promise<unknown>, conflict: string): Promise<boolean> {
    notice = null;
    error = null;
    purgeProblem = null;
    try {
      await send();
      await load();
      return true;
    } catch (e) {
      if (e instanceof ApiError && e.status === 409) {
        notice = conflict;
        await load();
      } else {
        error = e instanceof Error ? e.message : String(e);
      }
      return false;
    }
  }

  const restore = (e: Entry) =>
    run(
      async () =>
        unwrap(
          await api.POST('/trash/{trash_id}/restore', {
            params: { path: { trash_id: e.id } },
            headers: idempotencyHeaders()
          })
        ),
      `„${e.original_name ?? e.id}“ wurde inzwischen gelöscht oder wiederhergestellt, oder das Ziel ist belegt.`
    );

  async function confirmPurge(): Promise<void> {
    const target = purgeTarget;
    if (!target) return;
    busy = true;
    const ids = target === 'all' ? items.map((e) => e.id) : [target.id];
    let accepted: boolean;
    if (target === 'all') {
      const expected = summary?.count ?? 0;
      accepted = await run(
        async () =>
          unwrap(
            await api.POST('/trash/purge', {
              body: { confirm: true, expected_count: expected },
              headers: idempotencyHeaders()
            })
          ),
        'Papierkorb hat sich geändert – bitte erneut prüfen.'
      );
    } else {
      accepted = await run(
        async () =>
          unwrap(
            await api.POST('/trash/{trash_id}/purge', {
              params: { path: { trash_id: target.id } },
              body: { confirm: true },
              headers: idempotencyHeaders()
            })
          ),
        `„${target.original_name ?? target.id}“ wurde inzwischen gelöscht oder wiederhergestellt.`
      );
    }
    busy = false;
    purgeTarget = null;
    if (accepted) await trackPurge(ids);
  }

  onMount(() => {
    void load();
    const unsub = live.subscribe(
      { id: 'trash', channels: ['events'], filter: { event_types: ['trash.*'] } },
      () => scheduleReload()
    );
    return () => {
      unsub();
      clearTimeout(reloadTimer);
      clearTimeout(confirmTimer);
    };
  });
</script>

<h1>Papierkorb</h1>

{#if error}
  <p class="error" role="alert">{error}</p>
{/if}
{#if notice}
  <p class="notice" role="status">{notice}</p>
{/if}
{#if purgeProblem?.kind === 'sorter'}
  <p class="error" role="alert">
    {purgeProblem.text} Status unter <a href="/services">Dienste</a> und <a href="/logs">Logs</a> prüfen.
  </p>
{:else if purgeProblem?.kind === 'timeout'}
  <p class="error" role="alert">
    Der Sorter hat das Löschen von {purgeProblem.count}
    {purgeProblem.count === 1 ? 'Eintrag' : 'Einträgen'} noch nicht bestätigt. Status unter
    <a href="/services">Dienste</a> und Sorter-Logs unter <a href="/logs">Logs</a> prüfen.
  </p>
{/if}
{#if pending.length > 0}
  <p class="notice" role="status" data-testid="purge-pending">
    Löschen angefordert – wartet auf Bestätigung des Sorters.
  </p>
{/if}

{#if summary}
  <section class="summary" aria-label="Zusammenfassung">
    <p data-testid="trash-summary">
      <strong>{summary.count}</strong>
      {summary.count === 1 ? 'Eintrag' : 'Einträge'},
      <strong>{formatBytes(summary.total_size_bytes)}</strong>
      {#if summary.oldest_added_at}· ältester {formatRelative(summary.oldest_added_at)}{/if}
    </p>
    {#if summary.by_kind.length > 0}
      <ul>
        {#each summary.by_kind as k (k.kind)}
          <li>{trashKindLabel[k.kind]}: {k.count} ({formatBytes(k.size_bytes)})</li>
        {/each}
      </ul>
    {/if}
    <button
      type="button"
      class="danger"
      disabled={summary.count === 0}
      onclick={() => (purgeTarget = 'all')}
    >
      Alle endgültig löschen
    </button>
  </section>
{/if}

{#if loaded}
  {#if items.length === 0 && !error}
    <p>Der Papierkorb ist leer.</p>
  {:else if items.length > 0}
    <table>
      <thead>
        <tr><th>Art</th><th>Datei</th><th>Pfad</th><th>Größe</th><th>Hinzugefügt</th><th></th></tr>
      </thead>
      <tbody>
        {#each items as e (e.id)}
          <tr data-testid="trash-row" aria-label={`Eintrag ${e.id}`}>
            <td>{trashKindLabel[e.kind]}</td>
            <td>{e.original_name ?? '–'}</td>
            <td><code>{e.path}</code></td>
            <td>{formatBytes(e.size_bytes)}</td>
            <td>{formatRelative(e.added_at)}</td>
            <td class="actions">
              {#if pending.includes(e.id)}
                <span>Löschen angefordert …</span>
              {/if}
              <button
                type="button"
                disabled={pending.includes(e.id)}
                onclick={() => void restore(e)}
              >
                Wiederherstellen
              </button>
              <button
                type="button"
                class="danger"
                disabled={pending.includes(e.id)}
                onclick={() => (purgeTarget = e)}
              >
                Endgültig löschen
              </button>
            </td>
          </tr>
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
  open={purgeTarget !== null}
  title={purgeTarget === 'all' ? 'Papierkorb leeren?' : 'Endgültig löschen?'}
  confirmLabel="Endgültig löschen"
  danger
  requireText={purgeTarget === 'all' ? CONFIRM_WORD : undefined}
  {busy}
  onconfirm={() => void confirmPurge()}
  oncancel={() => (purgeTarget = null)}
>
  {#if purgeTarget === 'all' && summary}
    <p>
      Es werden <strong>{summary.count}</strong>
      {summary.count === 1 ? 'Eintrag' : 'Einträge'} mit insgesamt
      <strong>{formatBytes(summary.total_size_bytes)}</strong> endgültig gelöscht.
    </p>
    <p>Das kann nicht rückgängig gemacht werden.</p>
  {:else if purgeTarget && purgeTarget !== 'all'}
    <p>
      „{purgeTarget.original_name ?? purgeTarget.path}“ (<strong>
        {formatBytes(purgeTarget.size_bytes)}
      </strong>) wird endgültig gelöscht.
    </p>
    <p>Das kann nicht rückgängig gemacht werden.</p>
  {/if}
</ConfirmDialog>

<style>
  .summary {
    margin-bottom: 1rem;
  }
  .actions {
    white-space: nowrap;
  }
  button.danger {
    border-color: var(--bad);
  }
</style>
