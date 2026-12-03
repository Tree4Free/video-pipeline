<script lang="ts">
  import { onMount } from 'svelte';
  import { live } from '#lib/live';
  import { DashboardState, type DashboardWindow } from '#lib/dashboard/state.svelte';
  import {
    formatBytes,
    formatDuration,
    formatNumber,
    formatPercent01,
    formatRelative
  } from '#lib/format';
  import ProgressBar from '#lib/components/ProgressBar.svelte';
  import StatTile from '#lib/components/StatTile.svelte';
  import { videosHref } from '#lib/encode/api';
  import { encodeStatusLabel } from '#lib/labels';

  const view = new DashboardState();
  let now = $state(Date.now());

  onMount(() => {
    void view.load();
    const unsub = live.subscribe(
      {
        id: 'dashboard',
        channels: ['events', 'progress'],
        filter: { event_types: ['video.*', 'encode.*'] }
      },
      (msg) => {
        if (msg.type === 'progress') view.applyProgress(msg.progress);
        else if (msg.type === 'event') view.applyEvent(msg.event);
      }
    );
    const tick = setInterval(() => (now = Date.now()), 1000);
    return () => {
      unsub();
      clearInterval(tick);
      view.dispose();
    };
  });

  // Reload once when the live connection comes back.
  let wasOpen = false;
  $effect(() => {
    const open = live.status === 'open';
    if (open && !wasOpen && view.data) void view.load();
    wasOpen = open;
  });

  const windows: DashboardWindow[] = ['1h', '24h', '7d', '30d'];
</script>

<h1>Dashboard</h1>

{#if live.status !== 'open'}
  <p class="notice">Live-Verbindung unterbrochen – Daten evtl. veraltet</p>
{/if}
{#if view.error}
  <p class="error" role="alert">{view.error}</p>
{/if}

{#if view.data}
  {@const d = view.data}
  <p>
    <label>
      Zeitfenster
      <select bind:value={view.window} onchange={() => void view.load()}>
        {#each windows as w (w)}<option value={w}>{w}</option>{/each}
      </select>
    </label>
  </p>

  <section aria-labelledby="h-stats">
    <h2 id="h-stats">Kennzahlen</h2>
    <div class="tiles">
      <StatTile label="Gespeicherte Videos" value={formatNumber(d.throughput.videos_stored)} />
      {#if d.throughput.videos_per_hour !== undefined}
        <StatTile label="Videos/h" value={formatNumber(d.throughput.videos_per_hour, 1)} />
      {/if}
      <StatTile label="Eingangsvolumen" value={formatBytes(d.throughput.bytes_in)} />
      <StatTile label="Eingesparter Speicher" value={formatBytes(d.storage_saved_bytes)} />
      {#if view.preview}
        {@const p = view.preview}
        {#if p.filter === null}
          <StatTile label="Mögliche Einsparung" value="Regeln aus" href="/settings/analyzer" />
        {:else}
          <StatTile
            label="Mögliche Einsparung"
            value={`${formatNumber(p.count)} ${p.count === 1 ? 'Video' : 'Videos'} · ${formatBytes(p.total_size_bytes)}`}
            href={videosHref(p.filter)}
          />
        {/if}
      {/if}
      <StatTile label="Fehlerquote" value={formatPercent01(d.error_rate)} />
      <StatTile label="Hängende Jobs" value={formatNumber(d.stalled_count)} />
      {#if d.open_duplicates !== undefined}
        <StatTile
          label="Offene Duplikate"
          value={formatNumber(d.open_duplicates)}
          href="/duplicates"
        />
      {/if}
      {#if d.open_rejects !== undefined}
        <StatTile label="Offene Rejects" value={formatNumber(d.open_rejects)} href="/rejects" />
      {/if}
      {#if d.unsorted_count !== undefined}
        <StatTile label="Unsortiert" value={formatNumber(d.unsorted_count)} href="/unsorted" />
      {/if}
    </div>
  </section>

  <section aria-labelledby="h-queues">
    <h2 id="h-queues">Warteschlangen</h2>
    <h3 id="h-queues-pipeline">Pipeline</h3>
    <table aria-labelledby="h-queues-pipeline">
      <thead><tr><th>Status</th><th>Anzahl</th><th>Ältester seit</th></tr></thead>
      <tbody>
        {#each d.queues as q (q.status)}
          <tr>
            <td>{q.status}</td>
            <td>{q.count}</td>
            <td>{formatRelative(q.oldest_since, now)}</td>
          </tr>
        {/each}
      </tbody>
    </table>
    <h3 id="h-queues-encoding">Encoding</h3>
    {#if d.encode_queues.length === 0}
      <p>Keine Encodes in der Warteschlange</p>
    {:else}
      <table aria-labelledby="h-queues-encoding">
        <thead><tr><th>Status</th><th>Anzahl</th><th>Ältester seit</th></tr></thead>
        <tbody>
          {#each d.encode_queues as q (q.encode_status)}
            <tr>
              <td>{encodeStatusLabel[q.encode_status]}</td>
              <td>{q.count}</td>
              <td>{formatRelative(q.oldest_since, now)}</td>
            </tr>
          {/each}
        </tbody>
      </table>
    {/if}
  </section>

  <section aria-labelledby="h-encodes">
    <h2 id="h-encodes">Laufende Encodes</h2>
    {#if d.active_encodes.length === 0}
      <p>Keine laufenden Encodes</p>
    {:else}
      <table>
        <thead>
          <tr>
            <th>Video</th><th>Profil</th><th>Instanz</th><th>Fortschritt</th><th>fps</th><th>
              Speed
            </th><th>Restzeit</th>
          </tr>
        </thead>
        <tbody>
          {#each d.active_encodes as e (e.video_id)}
            <tr>
              <td>{e.original_name ?? `#${e.video_id}`}</td>
              <td>{e.profile}</td>
              <td>{e.instance}</td>
              <td><ProgressBar value={e.percent} label={`Fortschritt #${e.video_id}`} /></td>
              <td>{formatNumber(e.fps, 1)}</td>
              <td>{e.speed === undefined ? '–' : `${formatNumber(e.speed, 2)}×`}</td>
              <td>{formatDuration(e.eta_s)}</td>
            </tr>
          {/each}
        </tbody>
      </table>
    {/if}
  </section>
{:else if !view.error}
  <p>Lade …</p>
{/if}
