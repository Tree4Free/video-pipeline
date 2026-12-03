<script lang="ts">
  import { onMount, untrack } from 'svelte';
  import { live } from '#lib/live';
  import {
    VideoDetailState,
    isCancellable,
    isLibraryVideo,
    REASON_MAX
  } from '#lib/videos/detail.svelte';
  import { SEARCH_KEY } from '#lib/videos/filters';
  import { logsHref } from '#lib/logs/filters';
  import {
    formatBytes,
    formatDuration,
    formatNumber,
    formatPercent100,
    formatRelative
  } from '#lib/format';
  import EventTimeline from '#lib/components/EventTimeline.svelte';
  import ConfirmDialog from '#lib/components/ConfirmDialog.svelte';
  import EncodeStatusBadge from '#lib/components/EncodeStatusBadge.svelte';
  import { loadProfileNames } from '#lib/encode/api';
  import ProgressBar from '#lib/components/ProgressBar.svelte';
  import type { Schemas } from '#lib/api';

  let { data }: { data: { id: string } } = $props();

  const view = new VideoDetailState(Number(untrack(() => data.id)));
  let thumbFailed = $state(false);
  let copied = $state(false);
  let cancelOpen = $state(false);
  let cancelReason = $state('');
  let cancelBusy = $state(false);
  let profiles: string[] = $state([]);
  let profile = $state('');
  let reencodeOpen = $state(false);

  async function queue(confirmReencode = false) {
    reencodeOpen = false;
    await view.encodeAction('queue', { profile, confirmReencode });
  }

  async function confirmCancel() {
    cancelBusy = true;
    await view.cancel(cancelReason);
    cancelBusy = false;
    cancelOpen = false;
    cancelReason = '';
  }

  let backHref = $state('/videos');
  $effect(() => {
    try {
      backHref = `/videos${sessionStorage.getItem(SEARCH_KEY) ?? ''}`;
    } catch {
      /* storage unavailable */
    }
  });

  onMount(() => {
    void view.load();
    void loadProfileNames().then((p) => (profiles = p));
  });

  const correlationId = $derived(view.video?.correlation_id);
  $effect(() => {
    const cid = correlationId;
    if (!cid) return;
    return live.subscribe(
      {
        id: `video-${view.id}`,
        channels: ['events', 'progress'],
        filter: { correlation_ids: [cid] }
      },
      (m) => view.applyLive(m)
    );
  });

  let wasOpen = false;
  $effect(() => {
    const open = live.status === 'open';
    if (open && !wasOpen && view.loaded && view.video) void view.load();
    wasOpen = open;
  });

  async function copy(text: string) {
    try {
      await navigator.clipboard.writeText(text);
      copied = true;
    } catch {
      copied = false;
    }
  }

  const probe = (p: Schemas['ProbeInfo'] | null | undefined) =>
    p
      ? [
          ['Container', p.container ?? '–'],
          ['Codec', p.video_codec ?? '–'],
          ['Auflösung', p.width && p.height ? `${p.width}×${p.height}` : '–'],
          ['FPS', formatNumber(p.fps, 2)],
          ['HDR', p.hdr ?? 'nein'],
          ['Bitrate', p.bitrate != null ? `${formatNumber(p.bitrate / 1000)} kbit/s` : '–'],
          ['Größe', formatBytes(p.size_bytes)],
          ['Dauer', formatDuration(p.duration_s)]
        ]
      : [];
  const showProgress = $derived(
    (view.video?.status === 'ENCODING' || view.video?.encode_status === 'ENCODING') &&
      view.progress !== null
      ? view.progress
      : null
  );
</script>

<p><a href={backHref}>← Zur Liste</a></p>

{#if !view.loaded}
  <p>Lade …</p>
{:else if view.notFound}
  <h1>Video nicht gefunden</h1>
  <p role="alert" class="error">Video {data.id} existiert nicht.</p>
{:else if view.video}
  {@const v = view.video}
  <h1>{v.original_name}</h1>
  {#if view.error}<p class="error" role="alert">{view.error}</p>{/if}
  <p>
    <strong>{v.status}</strong>
    {#if v.status_since}seit {formatRelative(v.status_since)}{/if}
    · Korrelations-ID <code>{v.correlation_id}</code>
    <button onclick={() => copy(v.correlation_id)}>{copied ? 'Kopiert' : 'Kopieren'}</button>
    · <a href={logsHref({ correlation_id: v.correlation_id })}>Logs zu diesem Video</a>
  </p>
  {#if v.replaces != null}<p>
      Ersetzt <a href={`/videos/${v.replaces}`}>Video #{v.replaces}</a>
    </p>{/if}
  {#if v.replaced_by != null}
    <p>Ersetzt durch <a href={`/videos/${v.replaced_by}`}>Video #{v.replaced_by}</a></p>
  {/if}

  {#if v.stalled}
    <div class="banner" role="status">
      <strong>▲ Job hängt</strong> – seit längerem kein Event.
      <button class="primary" onclick={() => view.retry()} disabled={view.retryRequested}>
        {view.retryRequested ? 'angefordert …' : 'Erneut versuchen'}
      </button>
    </div>
  {/if}
  {#if isCancellable(v)}
    <p>
      <button class="danger" onclick={() => (cancelOpen = true)} disabled={view.cancelRequested}>
        {view.cancelRequested ? 'Abbruch angefordert …' : 'Abbrechen'}
      </button>
    </p>
  {/if}
  {#if view.cancelMessage}<p role="status">{view.cancelMessage}</p>{/if}
  {#if view.cancelError}<p class="error" role="alert">{view.cancelError}</p>{/if}
  {#if view.retryMessage}<p role="status">{view.retryMessage}</p>{/if}
  {#if view.retryError}<p class="error" role="alert">{view.retryError}</p>{/if}

  {#if showProgress}
    <p>
      Encoding auf {showProgress.instance}:
      <ProgressBar value={showProgress.percent} label="Encoding-Fortschritt" />
    </p>
  {/if}

  {#if !thumbFailed}
    <img
      class="thumb"
      src={`/api/v1/videos/${v.id}/thumbnail`}
      alt="Vorschaubild"
      loading="lazy"
      onerror={() => (thumbFailed = true)}
    />
  {/if}

  {#if isLibraryVideo(v)}
    <section aria-labelledby="enc">
      <h2 id="enc">Encoding</h2>
      <p>
        <EncodeStatusBadge status={v.encode_status} detail={v.encode_detail} />
        {#if v.encode_status === 'DONE' && v.source?.size_bytes && v.result?.size_bytes}
          Einsparung {formatPercent100((1 - v.result.size_bytes / v.source.size_bytes) * 100)}
        {/if}
      </p>
      {#if (v.encode_status === 'SKIPPED' || v.encode_status === 'FAILED') && v.encode_detail}
        <p>Grund: {v.encode_detail}</p>
      {/if}
      <dl>
        <dt>Größe vorher → nachher</dt>
        <dd>{formatBytes(v.source?.size_bytes)} → {formatBytes(v.result?.size_bytes)}</dd>
        {#if v.encode?.profile}<dt>Profil</dt>
          <dd>{v.encode.profile}</dd>{/if}
      </dl>
      <p class="actions">
        {#if v.encode_status !== 'QUEUED' && v.encode_status !== 'ENCODING'}
          <label class="inline">
            Profil
            <select bind:value={profile} disabled={view.encodeRequested}>
              <option value="">automatisch (Regeln)</option>
              {#each profiles as p (p)}<option value={p}>{p}</option>{/each}
            </select>
          </label>
          <button
            class="primary"
            disabled={view.encodeRequested}
            onclick={() => (v.encode_status === 'DONE' ? (reencodeOpen = true) : void queue())}
          >
            {view.encodeRequested ? 'angefordert …' : 'Kodieren'}
          </button>
        {/if}
        {#if v.encode_status !== 'EXCLUDED'}
          <button disabled={view.encodeRequested} onclick={() => void view.encodeAction('exclude')}>
            Nicht kodieren
          </button>
        {:else}
          <button onclick={() => void view.encodeAction('include')}>Wieder zulassen</button>
        {/if}
        {#if v.encode_status === 'FAILED' && !v.stalled}
          <button disabled={view.retryRequested} onclick={() => view.retry()}>
            Erneut versuchen
          </button>
        {/if}
      </p>
      {#if view.encodeMessage}<p role="status">{view.encodeMessage}</p>{/if}
      {#if view.encodeError}<p class="error" role="alert">{view.encodeError}</p>{/if}
    </section>
  {/if}

  <div class="cols">
    <section aria-labelledby="src">
      <h2 id="src">Quelle</h2>
      <dl>
        {#each probe(v.source) as [k, val] (k)}<dt>{k}</dt>
          <dd>{val}</dd>{/each}
      </dl>
    </section>
    <section aria-labelledby="res">
      <h2 id="res">Ergebnis</h2>
      {#if v.result}
        <dl>
          {#each probe(v.result) as [k, val] (k)}<dt>{k}</dt>
            <dd>{val}</dd>{/each}
        </dl>
      {:else}
        <p>Noch kein Ergebnis.</p>
      {/if}
      {#if v.encode}
        <dl>
          {#if v.encode.profile}<dt>Profil</dt>
            <dd>{v.encode.profile}</dd>{/if}
          {#if v.encode.encoded_on}<dt>Instanz</dt>
            <dd>{v.encode.encoded_on}</dd>{/if}
          {#if v.encode.encode_seconds != null}
            <dt>Encode-Dauer</dt>
            <dd>{formatDuration(v.encode.encode_seconds)}</dd>
          {/if}
          {#if v.encode.settings?.vmaf != null}
            <dt>VMAF</dt>
            <dd>{String(v.encode.settings.vmaf)}</dd>
          {/if}
        </dl>
      {/if}
      {#if v.stored_path}<p>Pfad: <code>{v.stored_path}</code></p>{/if}
    </section>
  </div>

  {#if v.warnings?.length}
    <section aria-labelledby="warn">
      <h2 id="warn">Warnungen</h2>
      <ul>
        {#each v.warnings as w, i (i)}<li><code>{w.code}</code> {w.message}</li>{/each}
      </ul>
    </section>
  {/if}

  <section aria-labelledby="tl">
    <h2 id="tl">Zeitleiste</h2>
    <EventTimeline events={view.events} truncated={view.eventsTruncated} />
  </section>
{/if}

<ConfirmDialog
  open={reencodeOpen}
  title="Erneut kodieren?"
  confirmLabel="Erneut kodieren"
  danger
  onconfirm={() => void queue(true)}
  oncancel={() => (reencodeOpen = false)}
>
  <p>Dieses Video ist bereits kodiert. Erneut verlustbehaftet kodieren?</p>
</ConfirmDialog>

<ConfirmDialog
  open={cancelOpen}
  title="Job abbrechen?"
  confirmLabel="Job abbrechen"
  danger
  busy={cancelBusy}
  onconfirm={() => void confirmCancel()}
  oncancel={() => (cancelOpen = false)}
>
  <p>
    Der laufende bzw. wartende Job dieses Videos wird abgebrochen. Das Video bleibt erhalten; es
    kann später erneut angestoßen werden.
  </p>
  <label>
    Grund (optional)
    <textarea bind:value={cancelReason} rows="3" maxlength={REASON_MAX}></textarea>
  </label>
</ConfirmDialog>

<style>
  button.danger {
    border-color: var(--bad);
  }
  textarea {
    display: block;
    width: 100%;
    margin-top: 0.25rem;
  }
  .cols {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(18rem, 1fr));
    gap: 1rem;
  }
  dl {
    display: grid;
    grid-template-columns: max-content 1fr;
    gap: 0.2rem 1rem;
  }
  dt {
    color: var(--muted);
  }
  dd {
    margin: 0;
  }
  .banner {
    padding: 0.6rem 1rem;
    border: 1px solid var(--warn);
    border-radius: 6px;
    color: var(--warn);
  }
  .thumb {
    max-width: 20rem;
    border-radius: 6px;
  }
</style>
