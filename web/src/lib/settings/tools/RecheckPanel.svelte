<script lang="ts">
  import { formatPercent100 } from '$lib/format';
  import { recheckChangeLabel } from '$lib/labels';
  import { matchTypeLabel } from '$lib/duplicates/labels';
  import {
    issuesFrom,
    recheckDuplicates,
    toolErrorMessage,
    type RecheckResult,
    type RecheckThresholds
  } from '../api';
  import type { ToolsContext } from './types';

  let { key, merged }: ToolsContext = $props();

  type Change = keyof typeof recheckChangeLabel;
  const CHANGES = Object.keys(recheckChangeLabel) as Change[];

  /** Field paths per config key (checked against schemas/config). */
  const FIELDS: Record<string, [section: string, field: keyof RecheckThresholds][]> = {
    'hash-service': [
      ['matching', 'distance_tolerance'],
      ['matching', 'quality_tolerance'],
      ['matching', 'candidate_min_hits']
    ],
    analyzer: [
      ['duplicate_decision', 'match_percent_duplicate'],
      ['duplicate_decision', 'match_percent_partial']
    ]
  };

  const sent = $derived.by(() => {
    const out: Record<string, number> = {};
    for (const [section, field] of FIELDS[key] ?? []) {
      const v = (merged[section] as Record<string, unknown> | undefined)?.[field];
      if (typeof v === 'number') out[field] = v;
    }
    return out as RecheckThresholds;
  });
  const sentLabel = $derived(
    Object.entries(sent)
      .map(([k, v]) => `${k} = ${v}`)
      .join(', ')
  );

  let idsText = $state('');
  let busy = $state(false);
  let error = $state<string | null>(null);
  let result = $state<RecheckResult | null>(null);
  let filter = $state<Change | null>(null);

  const parsedIds = $derived(
    idsText
      .split(',')
      .map((s) => s.trim())
      .filter((s) => s !== '')
      .map(Number)
  );
  const idsInvalid = $derived(
    parsedIds.some((n) => !Number.isInteger(n) || n < 1) || parsedIds.length > 100
  );

  const counts = $derived(
    CHANGES.map((c) => [c, result?.pairs.filter((p) => p.change === c).length ?? 0] as const)
  );
  const rows = $derived(result?.pairs.filter((p) => filter === null || p.change === filter) ?? []);

  const match = (
    m:
      | {
          match_type: keyof typeof matchTypeLabel;
          query_match_pct: number;
          target_match_pct: number;
        }
      | undefined
  ) =>
    m
      ? `${matchTypeLabel[m.match_type]} ${formatPercent100(m.query_match_pct)} / ${formatPercent100(m.target_match_pct)}`
      : '–';

  async function run(): Promise<void> {
    busy = true;
    error = null;
    try {
      result = await recheckDuplicates($state.snapshot(sent), parsedIds);
      filter = null;
    } catch (e) {
      result = null;
      const issues = issuesFrom(e);
      error =
        issues.length > 0
          ? issues.map((i) => `${i.pointer || '/'}: ${i.message}`).join('; ')
          : toolErrorMessage(e);
    } finally {
      busy = false;
    }
  }
</script>

<section class="tool" aria-label="Duplikate erneut prüfen" data-testid="recheck-panel">
  <h2>Erneut prüfen</h2>
  <p class="hint">
    Zeigt, wie sich die Schwellwerte aus dem Entwurf auf bestehende Paare auswirken. Es wird nichts
    gespeichert. Die Schwellwerte liegen auf zwei Seiten (Hash-Service und Analyzer): Änderungen auf
    beiden Seiten nacheinander prüfen.
  </p>
  <p data-testid="recheck-sent">
    Geprüft mit: {sentLabel || 'nichts'}; übrige Werte aus der gespeicherten Konfiguration.
  </p>

  <label>
    Nur diese Duplikat-IDs (kommagetrennt, höchstens 100; leer = alle offenen Paare)
    <input type="text" bind:value={idsText} placeholder="1, 2, 3" />
  </label>
  {#if idsInvalid}
    <p class="error" role="alert">Ungültige Duplikat-IDs.</p>
  {/if}

  <button type="button" disabled={busy || idsInvalid} onclick={() => void run()}>
    Erneut prüfen
  </button>

  {#if error}<p class="error" role="alert">{error}</p>{/if}

  {#if result}
    <div data-testid="recheck-summary">
      <ul class="chips">
        {#each counts as [c, n] (c)}
          <li>
            <button
              type="button"
              aria-pressed={filter === c}
              onclick={() => (filter = filter === c ? null : c)}
            >
              {recheckChangeLabel[c]}: {n}
            </button>
          </li>
        {/each}
      </ul>
      {#if result.truncated}
        <p role="status">Nur die ersten 100 Videos geprüft.</p>
      {/if}
      <p class="hint">
        Wirksame Schwellwerte: {Object.entries(result.thresholds)
          .map(([k, v]) => `${k} = ${v}`)
          .join(', ')}
      </p>
    </div>

    {#if rows.length === 0}
      <p>Keine Paare.</p>
    {:else}
      <table data-testid="recheck-results">
        <thead>
          <tr>
            <th>Änderung</th><th>Videos</th><th>Duplikat</th><th>Vorher</th><th>Nachher</th>
          </tr>
        </thead>
        <tbody>
          {#each rows as p, i (i)}
            <tr data-change={p.change}>
              <td><span class="badge">{recheckChangeLabel[p.change]}</span></td>
              <td><code>{p.video_id}</code> ↔ <code>{p.other_video_id}</code></td>
              <td>
                {#if p.duplicate_id}
                  <a href={`/duplicates/${p.duplicate_id}`}>#{p.duplicate_id}</a>
                {:else}–{/if}
              </td>
              <td>{match(p.before)}</td>
              <td>{match(p.after)}</td>
            </tr>
          {/each}
        </tbody>
      </table>
    {/if}
  {/if}
</section>

<style>
  .tool {
    margin-top: 1.5rem;
    border-top: 1px solid var(--line);
    padding-top: 1rem;
  }
  .hint {
    opacity: 0.8;
  }
  .error {
    color: var(--bad);
  }
  .chips {
    display: flex;
    gap: 0.5rem;
    list-style: none;
    padding: 0;
  }
  .chips [aria-pressed='true'] {
    font-weight: 700;
    border-bottom: 2px solid currentColor;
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
  .badge {
    border: 1px solid currentColor;
    border-radius: 0.5rem;
    padding: 0 0.35rem;
  }
</style>
