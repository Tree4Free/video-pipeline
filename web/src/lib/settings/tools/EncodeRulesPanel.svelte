<script lang="ts">
  import { onMount } from 'svelte';
  import { ApiError } from '#lib/api';
  import ConfirmDialog from '#lib/components/ConfirmDialog.svelte';
  import {
    MAX_FILTER_SELECTION,
    policyFromConfig,
    previewEncodeRules,
    selectForEncoding,
    summarizeSelection,
    videosHref,
    type EncodePreview
  } from '#lib/encode/api';
  import { formatBytes, formatNumber } from '#lib/format';
  import type { ToolsContext } from './types';

  let { merged, valid, dirty }: ToolsContext = $props();

  const policy = $derived(policyFromConfig(merged));
  const policyKey = $derived(policy ? JSON.stringify(policy) : null);
  const sentLabel = $derived(
    policy
      ? `mode = ${policy.mode}, min_size_mb = ${policy.min_size_mb}, min_bits_per_pixel = ${policy.min_bits_per_pixel}, skip_codecs = [${policy.skip_codecs.join(', ')}]`
      : 'nichts'
  );

  let busy = $state(false);
  let error = $state<string | null>(null);
  let preview = $state<EncodePreview | null>(null);
  let previewKey = $state<string | null>(null);
  let confirming = $state(false);
  let applying = $state(false);
  let applyResult = $state<string | null>(null);
  let applyError = $state<string | null>(null);

  const count = $derived(preview?.count ?? 0);
  const stale = $derived(preview !== null && previewKey !== policyKey);
  const canPreview = $derived(valid && policy !== null && !busy);

  const message = (e: unknown): string => {
    if (e instanceof ApiError) {
      if (e.status === 400) return `Anfrage abgelehnt (400): ${e.message}`;
      if (e.status === 503) return 'Catalog nicht erreichbar (503). Bitte später erneut versuchen.';
    }
    return e instanceof Error ? e.message : String(e);
  };

  async function run(): Promise<void> {
    if (!policy) return;
    busy = true;
    error = null;
    try {
      const key = JSON.stringify(policy);
      preview = await previewEncodeRules($state.snapshot(policy));
      previewKey = key;
    } catch (e) {
      preview = null;
      error = message(e);
    } finally {
      busy = false;
    }
  }

  onMount(() => {
    if (valid && policy) void run();
  });

  const blockReason = $derived.by(() => {
    if (dirty) return 'Erst speichern – angewandt werden nur gespeicherte Regeln.';
    if (stale) return 'Vorschau veraltet – erneut prüfen.';
    if (preview && preview.count === 0) return 'Keine Treffer.';
    if (preview && preview.count > MAX_FILTER_SELECTION) {
      return `Mehr als ${formatNumber(MAX_FILTER_SELECTION)} Treffer: Regeln enger fassen oder über die Videoliste in Teilen auswählen.`;
    }
    return null;
  });

  async function apply(): Promise<void> {
    if (!preview?.filter) return;
    applying = true;
    applyError = null;
    applyResult = null;
    try {
      const res = await selectForEncoding({
        action: 'queue',
        confirm_reencode: false,
        filter: preview.filter
      });
      applyResult = summarizeSelection(res);
      confirming = false;
      await run();
    } catch (e) {
      applyError = message(e);
      confirming = false;
    } finally {
      applying = false;
    }
  }
</script>

<section class="tool" aria-label="Encode-Regeln" data-testid="encode-rules-panel">
  <h2>Encode-Regeln: Vorschau auf den Bestand</h2>
  <p class="hint">
    Zeigt, welche noch nicht kodierten Videos die Regeln aus dem Entwurf treffen würden. Es wird
    nichts gespeichert.
  </p>
  <p data-testid="encode-rules-sent">Geprüft mit: {sentLabel}.</p>

  <button type="button" disabled={!canPreview} onclick={() => void run()}>Vorschau</button>

  {#if error}<p class="error" role="alert">{error}</p>{/if}

  {#if preview}
    <div data-testid="encode-rules-summary">
      <p>
        {formatNumber(preview.count)}
        {preview.count === 1 ? 'Video' : 'Videos'}, {formatBytes(preview.total_size_bytes)} (nicht kodiert,
        Regeln erfüllt)
      </p>
      <p class="hint">Die mögliche Einsparung ist nur ein Bruchteil dieser Größe.</p>
      {#if stale}
        <p role="status">Vorschau veraltet – erneut prüfen</p>
      {/if}
      {#if preview.filter !== null && preview.count > 0}
        <p><a href={videosHref(preview.filter)}>Treffer anzeigen</a></p>
      {/if}
    </div>

    {#if preview.filter === null}
      <p data-testid="encode-rules-off">
        Regeln sind aus (<code>mode: off</code>) – es wird nur manuell kodiert.
      </p>
    {:else}
      <button
        type="button"
        disabled={blockReason !== null || busy || applying}
        onclick={() => (confirming = true)}
      >
        Regeln auf Bestand anwenden
      </button>
      {#if blockReason}<p class="hint">{blockReason}</p>{/if}
    {/if}
  {/if}

  {#if applyResult}<p role="status">{applyResult}</p>{/if}
  {#if applyError}<p class="error" role="alert">{applyError}</p>{/if}
</section>

<ConfirmDialog
  open={confirming}
  title="Regeln auf Bestand anwenden?"
  confirmLabel={`${formatNumber(count)} ${count === 1 ? 'Video' : 'Videos'} einreihen`}
  busy={applying}
  onconfirm={() => void apply()}
  oncancel={() => (confirming = false)}
>
  <p>
    {formatNumber(count)}
    {count === 1 ? 'Video' : 'Videos'} ({formatBytes(preview?.total_size_bytes ?? 0)}) werden
    eingereiht.
  </p>
  <p>
    Es werden die gespeicherten Regeln angewandt; die Videos werden jetzt zum Kodieren eingereiht.
  </p>
</ConfirmDialog>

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
</style>
