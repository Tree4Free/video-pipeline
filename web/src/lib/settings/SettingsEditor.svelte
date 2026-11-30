<script lang="ts">
  import { onMount, type Snippet } from 'svelte';
  import { beforeNavigate } from '$app/navigation';
  import { ApiError } from '$lib/api';
  import { formatRelative } from '$lib/format';
  import ConfirmDialog from '$lib/components/ConfirmDialog.svelte';
  import SchemaField from './form/SchemaField.svelte';
  import JsonField from './form/JsonField.svelte';
  import { collectFields, unclaimedIssues, type FormCtx } from './form/widgets';
  import {
    getRevision,
    getSettings,
    errorMessage,
    issuesFrom,
    listHistory,
    putSettings,
    restoreRevision,
    type ConfigEntry,
    type ConfigRevision
  } from './api';
  import { diffJson, type Change } from './diff';
  import type { ToolsContext } from './tools/types';
  import { mergeDefaults, removeAt, setAt } from './merge';
  import { configDef, type JsonObject } from './schemas';
  import { validateConfig, type Issue } from './validate';

  let { key, tools }: { key: string; tools?: Snippet<[ToolsContext]> } = $props();

  const def = $derived(configDef(key));

  let loaded = $state(false);
  let error: string | null = $state(null);
  let notice: string | null = $state(null);
  /** Stored override and its revision; `null` = no stored value yet (defaults are shown). */
  let entry = $state<ConfigEntry | null>(null);
  let draft: JsonObject = $state({});
  let comment = $state('');
  let serverIssues: Issue[] = $state([]);
  let saving = $state(false);
  let tab: 'edit' | 'history' = $state('edit');
  let jsonMode = $state(false);

  const base = $derived((entry?.value ?? {}) as unknown as JsonObject);
  const dirty = $derived(diffJson(base, draft).length > 0);
  const merged = $derived((def ? mergeDefaults(def.defaults, draft) : draft) as JsonObject);
  const clientIssues = $derived(def ? validateConfig(def.key, draft) : []);
  const issues = $derived([...clientIssues, ...serverIssues]);
  const cover = $derived(def ? collectFields(def.schema) : null);
  const looseIssues = $derived(cover && !jsonMode ? unclaimedIssues(issues, cover) : issues);

  const ctx: FormCtx = $derived({
    root: def?.schema ?? {},
    merged,
    draft,
    issues,
    set: (pointer, value) => {
      draft = setAt(draft, pointer, value as never);
      serverIssues = [];
    },
    reset: (pointer) => {
      draft = removeAt(draft, pointer);
      serverIssues = [];
    }
  });

  async function load(): Promise<void> {
    if (!def) return;
    try {
      entry = await getSettings(def.key);
      draft = $state.snapshot((entry?.value ?? {}) as unknown as JsonObject);
      serverIssues = [];
      error = null;
    } catch (e) {
      error = errorMessage(e);
    } finally {
      loaded = true;
    }
  }

  onMount(() => void load());

  beforeNavigate(({ cancel }) => {
    if (dirty && !window.confirm('Ungespeicherte Änderungen verwerfen?')) cancel();
  });

  // ── Save ──
  let conflict: { server: ConfigEntry | null; changes: Change[] } | null = $state(null);

  async function save(): Promise<void> {
    if (!def || saving) return;
    saving = true;
    notice = null;
    error = null;
    try {
      entry = await putSettings(
        def.key,
        draft,
        entry?.revision ?? null,
        comment.trim() || undefined
      );
      draft = $state.snapshot(entry.value as unknown as JsonObject);
      comment = '';
      serverIssues = [];
      notice = `Gespeichert als Revision ${entry.revision}.`;
      history = null;
    } catch (e) {
      await onWriteError(e);
    } finally {
      saving = false;
    }
  }

  async function onWriteError(e: unknown): Promise<void> {
    if (e instanceof ApiError && e.status === 412 && def) {
      let server: ConfigEntry | null = null;
      try {
        server = await getSettings(def.key);
      } catch {
        /* the dialog still works without the server state */
      }
      conflict = {
        server,
        changes: diffJson((server?.value ?? {}) as unknown as JsonObject, draft)
      };
    } else if (e instanceof ApiError && (e.status === 422 || e.status === 400)) {
      serverIssues = issuesFrom(e);
      if (serverIssues.length === 0) error = e.message;
    } else {
      error = errorMessage(e);
    }
  }

  async function reloadAfterConflict(): Promise<void> {
    conflict = null;
    notice = 'Neu geladen; eigene Änderungen wurden verworfen.';
    await load();
  }

  // ── Whole value as JSON ──
  let jsonError: string | null = $state(null);
  function onJson(value: unknown): void {
    if (typeof value !== 'object' || value === null || Array.isArray(value)) {
      jsonError = 'Die Konfiguration muss ein JSON-Objekt sein.';
      return;
    }
    jsonError = null;
    draft = value as JsonObject;
    serverIssues = [];
  }

  // ── History ──
  let history: ConfigRevision[] | null = $state(null);
  let historyCursor: string | null = $state(null);
  let historyBusy = $state(false);
  let selected = $state<ConfigEntry | null>(null);
  let restoreOpen = $state(false);

  const revisionChanges = $derived(
    selected ? diffJson(base, (selected.value ?? {}) as unknown as JsonObject) : []
  );

  async function loadHistory(more = false): Promise<void> {
    if (!def) return;
    historyBusy = true;
    try {
      const page = await listHistory(def.key, more ? historyCursor : null);
      history = more ? [...(history ?? []), ...(page.items ?? [])] : (page.items ?? []);
      historyCursor = page.next_cursor ?? null;
      error = null;
    } catch (e) {
      error = errorMessage(e);
    } finally {
      historyBusy = false;
    }
  }

  async function showHistory(): Promise<void> {
    tab = 'history';
    if (history === null) await loadHistory();
  }

  async function select(revision: number): Promise<void> {
    if (!def) return;
    try {
      selected = await getRevision(def.key, revision);
      error = null;
    } catch (e) {
      error = errorMessage(e);
    }
  }

  async function restore(): Promise<void> {
    if (!def || !selected || !entry) return;
    saving = true;
    try {
      const restored = await restoreRevision(def.key, selected.revision, entry.revision);
      const from = selected.revision;
      entry = restored;
      draft = $state.snapshot(restored.value as unknown as JsonObject);
      serverIssues = [];
      selected = null;
      history = null;
      restoreOpen = false;
      tab = 'edit';
      notice = `Revision ${from} wiederhergestellt als Revision ${restored.revision}.`;
    } catch (e) {
      restoreOpen = false;
      await onWriteError(e);
    } finally {
      saving = false;
    }
  }

  const operationLabel = { put: 'Gespeichert', restore: 'Wiederhergestellt' } as const;
  const show = (v: unknown) => (v === undefined ? '–' : JSON.stringify(v));
  const kindLabel = { added: 'neu', removed: 'entfernt', changed: 'geändert' } as const;
</script>

{#if !def}
  <p role="alert">Unbekannter Bereich „{key}“.</p>
{:else if !loaded}
  <p>Lade …</p>
{:else}
  <div class="tabs" role="tablist">
    <button role="tab" aria-selected={tab === 'edit'} onclick={() => (tab = 'edit')}>
      Bearbeiten
    </button>
    <button role="tab" aria-selected={tab === 'history'} onclick={() => void showHistory()}>
      Verlauf
    </button>
  </div>

  {#if error}<p class="error" role="alert">{error}</p>{/if}
  {#if notice}<p class="notice" role="status">{notice}</p>{/if}

  {#if tab === 'edit'}
    <p class="meta" data-testid="settings-meta">
      {#if entry}
        Revision {entry.revision}, zuletzt geändert {formatRelative(
          entry.updated_at
        )}{entry.updated_by ? ` von ${entry.updated_by}` : ''}.
      {:else}
        Standardwerte; noch nicht gespeichert.
      {/if}
    </p>

    <label class="toggle">
      <input type="checkbox" bind:checked={jsonMode} />
      Als JSON bearbeiten
    </label>

    {#if looseIssues.length > 0}
      <ul class="errors" role="alert" data-testid="loose-issues">
        {#each looseIssues as i (i.pointer + i.message)}
          <li>{i.pointer || '/'}: {i.message}</li>
        {/each}
      </ul>
    {/if}

    {#if jsonMode}
      <JsonField
        id="settings-json"
        value={draft}
        invalid={issues.length > 0 || jsonError !== null}
        onchange={onJson}
        rows={24}
      />
      {#if jsonError}<p class="error" role="alert">{jsonError}</p>{/if}
    {:else}
      <SchemaField schema={def.schema} pointer="" name={def.title} {ctx} />
    {/if}

    <div class="save">
      <label>
        Kommentar (optional)
        <input type="text" maxlength="500" bind:value={comment} />
      </label>
      <button
        type="button"
        class="primary"
        disabled={!dirty || issues.length > 0 || jsonError !== null || saving}
        onclick={() => void save()}
      >
        Speichern
      </button>
    </div>

    {#if tools}
      {@render tools({
        key: def.key,
        draft,
        merged,
        valid: issues.length === 0 && jsonError === null,
        dirty
      })}
    {/if}
  {:else}
    <div class="history">
      {#if history === null}
        <p>Lade …</p>
      {:else if history.length === 0}
        <p>Noch keine Revisionen.</p>
      {:else}
        <table data-testid="history-table">
          <thead>
            <tr>
              <th>Revision</th><th>Zeit</th><th>Benutzer</th><th>Kommentar</th><th>Operation</th>
              <th></th>
            </tr>
          </thead>
          <tbody>
            {#each history as r (r.revision)}
              <tr data-testid="history-row" aria-current={selected?.revision === r.revision}>
                <td>{r.revision}</td>
                <td>{formatRelative(r.updated_at)}</td>
                <td>{r.updated_by ?? '–'}</td>
                <td>{r.comment ?? ''}</td>
                <td>
                  {r.operation ? operationLabel[r.operation] : ''}{r.restored_from
                    ? ` (aus Revision ${r.restored_from})`
                    : ''}
                </td>
                <td>
                  <button type="button" onclick={() => void select(r.revision)}>
                    Diff zu Revision {r.revision}
                  </button>
                </td>
              </tr>
            {/each}
          </tbody>
        </table>
        {#if historyCursor}
          <button type="button" disabled={historyBusy} onclick={() => void loadHistory(true)}>
            Mehr laden
          </button>
        {/if}
      {/if}

      {#if selected}
        <section aria-label="Diff" data-testid="revision-diff">
          <h2>Revision {selected.revision} gegenüber dem aktuellen Stand</h2>
          {#if revisionChanges.length === 0}
            <p>Keine Unterschiede.</p>
          {:else}
            {@render changeTable(revisionChanges)}
          {/if}
          <button
            type="button"
            class="primary"
            disabled={saving || selected.revision === entry?.revision}
            onclick={() => (restoreOpen = true)}
          >
            Wiederherstellen
          </button>
        </section>
      {/if}
    </div>
  {/if}
{/if}

{#snippet changeTable(changes: Change[])}
  <table class="diff">
    <thead><tr><th>Pfad</th><th></th><th>Aktuell</th><th>Neu</th></tr></thead>
    <tbody>
      {#each changes as c (c.pointer)}
        <tr data-kind={c.kind}>
          <td><code>{c.pointer}</code></td>
          <td>{kindLabel[c.kind]}</td>
          <td><code>{show(c.before)}</code></td>
          <td><code>{show(c.after)}</code></td>
        </tr>
      {/each}
    </tbody>
  </table>
{/snippet}

<ConfirmDialog
  open={restoreOpen}
  title="Revision wiederherstellen?"
  confirmLabel="Wiederherstellen"
  busy={saving}
  onconfirm={() => void restore()}
  oncancel={() => (restoreOpen = false)}
>
  <p>
    Revision {selected?.revision} wird als neue Revision gespeichert; der Verlauf bleibt erhalten.
    {#if dirty}Ungespeicherte Änderungen im Formular gehen verloren.{/if}
  </p>
</ConfirmDialog>

<ConfirmDialog
  open={conflict !== null}
  title="Die Einstellungen wurden inzwischen geändert"
  confirmLabel="Neu laden (eigene Änderungen verwerfen)"
  onconfirm={() => void reloadAfterConflict()}
  oncancel={() => (conflict = null)}
>
  <p>
    {#if conflict?.server}Der Server-Stand ist Revision {conflict.server.revision}.{/if}
    Unterschiede zwischen Server-Stand und deinen Änderungen:
  </p>
  {#if conflict}
    {#if conflict.changes.length === 0}
      <p>Keine Unterschiede.</p>
    {:else}
      {@render changeTable(conflict.changes)}
    {/if}
  {/if}
</ConfirmDialog>

<style>
  .tabs {
    display: flex;
    gap: 0.25rem;
    margin-bottom: 0.75rem;
  }
  .tabs [aria-selected='true'] {
    font-weight: 700;
    border-bottom: 2px solid currentColor;
  }
  .meta {
    opacity: 0.8;
  }
  .error,
  .errors {
    color: var(--bad);
  }
  .notice {
    color: var(--ok, inherit);
  }
  .save {
    display: flex;
    gap: 1rem;
    align-items: flex-end;
    margin-top: 1rem;
    position: sticky;
    bottom: 0;
    padding: 0.5rem 0;
    background: var(--bg, transparent);
  }
  .save input {
    min-width: 20rem;
  }
  table {
    border-collapse: collapse;
    width: 100%;
  }
  th,
  td {
    text-align: left;
    padding: 0.25rem 0.5rem;
    border-bottom: 1px solid var(--line);
    vertical-align: top;
  }
  tr[aria-current='true'] {
    background: color-mix(in srgb, currentColor 8%, transparent);
  }
  .diff tr[data-kind='added'] td:nth-child(2) {
    color: var(--ok, green);
  }
  .diff tr[data-kind='removed'] td:nth-child(2) {
    color: var(--bad);
  }
</style>
