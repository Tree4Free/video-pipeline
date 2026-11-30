<script lang="ts">
  import { sortRuleLabel } from '#lib/labels';
  import { issuesFrom, testSortRules, toolErrorMessage, type SortTestResult } from '../api';
  import type { Issue } from '../validate';
  import type { ToolsContext } from './types';

  let { draft, valid }: ToolsContext = $props();

  const MAX = 200;
  const STORE = 'vp.sortTest.names';

  function load(): string {
    try {
      return localStorage.getItem(STORE) ?? '';
    } catch {
      return '';
    }
  }
  function save(v: string): void {
    try {
      localStorage.setItem(STORE, v);
    } catch {
      /* storage unavailable */
    }
  }

  let text = $state(load());
  let source = $state<'saved' | 'draft'>('saved');
  let busy = $state(false);
  let error: string | null = $state(null);
  let issues: Issue[] = $state([]);
  let results = $state<SortTestResult[] | null>(null);

  const names = $derived(
    text
      .split('\n')
      .map((l) => l.trim())
      .filter((l) => l !== '')
  );
  const useDraft = $derived(source === 'draft' && valid);

  async function run(): Promise<void> {
    busy = true;
    error = null;
    issues = [];
    save(text);
    try {
      results = await testSortRules(names, useDraft ? $state.snapshot(draft) : undefined);
    } catch (e) {
      results = null;
      issues = issuesFrom(e);
      if (issues.length === 0) error = toolErrorMessage(e);
    } finally {
      busy = false;
    }
  }
</script>

<section class="tool" aria-label="Sortierregeln testen" data-testid="sort-tester">
  <h2>Sortierregeln testen</h2>
  <p class="hint">Es wird nichts verschoben und nichts gespeichert.</p>

  <label>
    Beispielnamen (eine Zeile je Name)
    <textarea rows="6" bind:value={text} placeholder="Lena Muster - Sommerlied.mp4"></textarea>
  </label>
  <p class:over={names.length > MAX} data-testid="sort-count">{names.length} / {MAX}</p>

  <fieldset>
    <legend>Konfiguration</legend>
    <label>
      <input type="radio" bind:group={source} value="saved" /> gespeicherter Stand
    </label>
    <label>
      <input type="radio" bind:group={source} value="draft" disabled={!valid} /> aktueller Entwurf
    </label>
    {#if !valid}
      <span class="hint">Entwurf ungültig – bitte zuerst die Fehler oben beheben.</span>
    {/if}
  </fieldset>

  <button
    type="button"
    disabled={busy || names.length === 0 || names.length > MAX}
    onclick={() => void run()}
  >
    Testen
  </button>

  {#if error}<p class="error" role="alert">{error}</p>{/if}
  {#if issues.length > 0}
    <ul class="error" role="alert" data-testid="sort-issues">
      {#each issues as i (i.pointer + i.message)}
        <li>{i.pointer || '/'}: {i.message}</li>
      {/each}
    </ul>
  {/if}

  {#if results}
    <table data-testid="sort-results">
      <thead>
        <tr>
          <th>Name</th><th>Regel</th><th>Künstler</th><th>Alias-Treffer</th><th>Titel</th>
          <th>Gruppe</th><th>Zielpfad</th>
        </tr>
      </thead>
      <tbody>
        {#each results as r, i (i)}
          <tr data-rule={r.rule} class:unsorted={r.rule === 'unorganized'}>
            <td>{r.name}</td>
            <td>{sortRuleLabel[r.rule]}</td>
            <td>
              {r.artist ?? '–'}
              {#if r.artist_is_new}<span class="badge">neu</span>{/if}
            </td>
            <td>{r.matched_alias ?? '–'}</td>
            <td>{r.title}</td>
            <td>{r.group ?? '–'}</td>
            <td><code>{r.target_path}</code></td>
          </tr>
        {/each}
      </tbody>
    </table>
  {/if}
</section>

<style>
  .tool {
    margin-top: 1.5rem;
    border-top: 1px solid var(--line);
    padding-top: 1rem;
  }
  textarea {
    display: block;
    width: 100%;
    font-family: monospace;
  }
  .hint {
    opacity: 0.8;
  }
  .error,
  .over {
    color: var(--bad);
  }
  table {
    border-collapse: collapse;
    width: 100%;
    margin-top: 0.75rem;
  }
  th,
  td {
    text-align: left;
    padding: 0.25rem 0.5rem;
    border-bottom: 1px solid var(--line);
    vertical-align: top;
  }
  .unsorted {
    background: color-mix(in srgb, var(--bad) 10%, transparent);
  }
  .badge {
    font-size: 0.8em;
    border: 1px solid currentColor;
    border-radius: 0.5rem;
    padding: 0 0.35rem;
  }
</style>
