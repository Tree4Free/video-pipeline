<script lang="ts">
  import { onMount } from 'svelte';
  import { page } from '$app/state';
  import { api, unwrap, ApiError } from '#lib/api';
  import type { Schemas } from '#lib/api';
  import ConfirmDialog from '#lib/components/ConfirmDialog.svelte';
  import { formatBytes, formatDuration, formatPercent100, formatRelative } from '#lib/format';
  import { ACTIONS, ACTION_ORDER, resolveDuplicate } from '#lib/duplicates/actions';
  import type { DuplicateAction } from '#lib/duplicates/actions';
  import {
    criterionLabel,
    formatCriterionValue,
    matchTypeLabel,
    statusLabel,
    thresholdLabel
  } from '#lib/duplicates/labels';

  const id = $derived(Number(page.params.id));
  let detail: Schemas['DuplicateDetail'] | null = $state(null);
  let error: string | null = $state(null);
  let message: string | null = $state(null);
  let pending: DuplicateAction | null = $state(null);
  let note = $state('');
  let busy = $state(false);
  let failedImages: Record<string, boolean> = $state({});

  async function load(): Promise<void> {
    try {
      detail = unwrap(
        await api.GET('/duplicates/{duplicate_id}', { params: { path: { duplicate_id: id } } })
      );
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    }
  }

  onMount(() => void load());

  const thumb = (videoId: number, t: number) =>
    `/api/v1/videos/${videoId}/thumbnail?t=${t}&width=320`;

  function ask(action: DuplicateAction): void {
    note = '';
    pending = action;
  }

  async function confirm(): Promise<void> {
    if (!pending) return;
    const action = pending;
    busy = true;
    error = null;
    message = null;
    try {
      await resolveDuplicate(id, action, note);
      pending = null;
      message = 'Entscheidung gesendet';
      setTimeout(() => void load(), 1000);
    } catch (e) {
      pending = null;
      if (e instanceof ApiError && e.status === 409) {
        error = 'Fall wurde bereits entschieden';
        void load();
      } else {
        error = e instanceof Error ? e.message : String(e);
      }
    } finally {
      busy = false;
    }
  }

  const winnerText = { new: '✔ Neu', existing: '✔ Bestand', equal: '＝ gleich' } as const;
  const sourceRows = (p: Schemas['ProbeInfo']): [string, string][] => [
    ['Container', p.container ?? '–'],
    ['Video-Codec', p.video_codec ?? '–'],
    ['Audio-Codecs', p.audio_codecs?.join(', ') || '–'],
    ['Größe', formatBytes(p.size_bytes)],
    ['Bitrate', p.bitrate != null ? `${Math.round(p.bitrate / 1000)} kbit/s` : '–'],
    ['Auflösung', p.width && p.height ? `${p.width}×${p.height}` : '–'],
    ['FPS', p.fps != null ? String(p.fps) : '–'],
    ['Bittiefe', p.bit_depth != null ? String(p.bit_depth) : '–'],
    ['HDR', p.hdr ?? '–'],
    ['Dauer', formatDuration(p.duration_s)]
  ];
</script>

<p><a href="/duplicates">← Duplikate</a></p>
<h1>Duplikat-Fall {id}</h1>

{#if message}<p class="notice" role="status">{message}</p>{/if}
{#if error}<p class="error" role="alert">{error}</p>{/if}

{#if detail}
  {@const open = detail.status === 'OPEN'}
  <p>
    Status: <strong>{statusLabel[detail.status]}</strong>
    · Art: {matchTypeLabel[detail.match_type]}
    · erkannt {formatRelative(detail.detected_at)}
    {#if !open}
      · entschieden von {detail.resolved_by ?? '–'} ({formatRelative(detail.resolved_at)})
    {/if}
  </p>
  <p>
    Neu: <a href={`/videos/${detail.new_video.id}`}>{detail.new_video.original_name}</a>
    · Bestand:
    <a href={`/videos/${detail.existing_video.id}`}>{detail.existing_video.original_name}</a>
  </p>

  <h2>Qualitätsvergleich</h2>
  {#if detail.comparison}
    <p data-testid="verdict">
      Gesamturteil: {detail.comparison.new_is_better ? 'Neu ist besser' : 'Bestand ist besser'}
    </p>
    <table data-testid="criteria">
      <thead>
        <tr><th>Kriterium</th><th>Neu</th><th>Bestand</th><th>Gewicht</th><th>Gewinner</th></tr>
      </thead>
      <tbody>
        {#each detail.comparison.criteria as c, i (i)}
          <tr data-winner={c.winner} aria-label={criterionLabel[c.name] ?? c.name}>
            <td>{criterionLabel[c.name] ?? c.name}</td>
            <td class:win={c.winner === 'new'}>
              {formatCriterionValue(c.name, c.new_value, formatDuration)}
            </td>
            <td class:win={c.winner === 'existing'}>
              {formatCriterionValue(c.name, c.existing_value, formatDuration)}
            </td>
            <td>{c.weight ?? '–'}</td>
            <td>{winnerText[c.winner] ?? '–'}</td>
          </tr>
        {/each}
      </tbody>
    </table>
  {:else}
    <p>Kein Vergleich verfügbar.</p>
  {/if}

  <h2>Vorschaubilder</h2>
  {#if detail.matched_segments.length === 0}
    <p>Keine übereinstimmenden Stellen.</p>
  {/if}
  {#each detail.matched_segments as s, i (i)}
    <div class="pair" data-testid="segment">
      {#each [{ key: 'new', label: 'Neu', video: detail.new_video.id, t: s.new_t_s }, { key: 'existing', label: 'Bestand', video: detail.existing_video.id, t: s.existing_t_s }] as side (side.key)}
        <figure>
          {#if failedImages[`${i}-${side.key}`]}
            <div class="placeholder">Bild nicht verfügbar</div>
          {:else}
            <img
              src={thumb(side.video, side.t)}
              alt={`${side.label} bei ${formatDuration(side.t)}`}
              loading="lazy"
              onerror={() => (failedImages[`${i}-${side.key}`] = true)}
            />
          {/if}
          <figcaption>
            {side.label} · {formatDuration(
              side.t
            )}{#if side.key === 'existing' && s.distance !== undefined}
              · Distanz {s.distance}{/if}
          </figcaption>
        </figure>
      {/each}
    </div>
  {/each}

  <h2>Quell-Metadaten</h2>
  <div class="sources">
    {#each [{ title: 'Neu', info: detail.new_source }, { title: 'Bestand', info: detail.existing_source }] as src (src.title)}
      <table aria-label={`Quelle ${src.title}`}>
        <caption>{src.title}</caption>
        <tbody>
          {#each sourceRows(src.info) as [k, v] (k)}
            <tr><th scope="row">{k}</th><td>{v}</td></tr>
          {/each}
        </tbody>
      </table>
    {/each}
  </div>

  <h2>Match-Werte und Schwellwerte</h2>
  <p>
    Übereinstimmung neu: {formatPercent100(detail.query_match_pct)} · Bestand:
    {formatPercent100(detail.target_match_pct)}
  </p>
  {#if detail.thresholds && Object.keys(detail.thresholds).length > 0}
    <dl data-testid="thresholds">
      {#each Object.entries(detail.thresholds) as [k, v] (k)}
        <dt>{thresholdLabel(k)}</dt>
        <dd>{v}</dd>
      {/each}
    </dl>
  {/if}

  {#if open}
    <h2>Entscheidung</h2>
    <div class="actions">
      {#each ACTION_ORDER as a (a)}
        <button onclick={() => ask(a)} disabled={busy}>{ACTIONS[a].label}</button>
      {/each}
    </div>
    <p class="hint">Hinweis: „Später entscheiden“ lässt den Fall offen (kein eigener Status).</p>
  {/if}
{:else if !error}
  <p>Lade …</p>
{/if}

<ConfirmDialog
  open={pending !== null}
  title={pending ? ACTIONS[pending].label : ''}
  confirmLabel={pending ? ACTIONS[pending].confirmLabel : 'OK'}
  danger={pending ? ACTIONS[pending].danger : false}
  {busy}
  onconfirm={() => void confirm()}
  oncancel={() => (pending = null)}
>
  {#if pending}
    <p>{ACTIONS[pending].consequence}</p>
    <label>
      Notiz (optional)
      <textarea bind:value={note} rows="3"></textarea>
    </label>
  {/if}
</ConfirmDialog>

<style>
  .pair {
    display: flex;
    gap: 1rem;
    margin-bottom: 1rem;
    flex-wrap: wrap;
  }
  figure {
    margin: 0;
  }
  img,
  .placeholder {
    width: 320px;
    max-width: 100%;
    min-height: 120px;
    background: var(--panel);
    border: 1px solid var(--line);
  }
  .placeholder {
    display: grid;
    place-items: center;
    color: var(--muted);
  }
  .sources {
    display: flex;
    gap: 2rem;
    flex-wrap: wrap;
  }
  td.win {
    font-weight: 700;
  }
  .actions {
    display: flex;
    gap: 0.5rem;
    flex-wrap: wrap;
  }
  textarea {
    display: block;
    width: 100%;
  }
  .hint {
    color: var(--muted);
  }
</style>
