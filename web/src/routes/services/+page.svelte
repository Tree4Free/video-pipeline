<script lang="ts">
  import { onMount } from 'svelte';
  import { live } from '#lib/live';
  import { ServicesState } from '#lib/services/state.svelte';
  import { formatRelative } from '#lib/format';
  import StatusBadge from '#lib/components/StatusBadge.svelte';

  const view = new ServicesState();
  let now = $state(Date.now());

  onMount(() => {
    void view.load();
    const unsub = live.subscribe({ id: 'services', channels: ['heartbeats'] }, (msg) => {
      if (msg.type === 'heartbeat') view.applyHeartbeat(msg.instance);
    });
    const tick = setInterval(() => (now = Date.now()), 1000);
    return () => {
      unsub();
      clearInterval(tick);
    };
  });

  let wasOpen = false;
  $effect(() => {
    const open = live.status === 'open';
    if (open && !wasOpen && view.loaded) void view.load();
    wasOpen = open;
  });

  const offlineCount = $derived(view.items.filter((i) => i.status === 'offline').length);
</script>

<h1>Services</h1>

{#if live.status !== 'open'}
  <p class="notice">Live-Verbindung unterbrochen – Daten evtl. veraltet</p>
{/if}
{#if view.error}
  <p class="error" role="alert">{view.error}</p>
{/if}

{#if view.loaded}
  <p data-testid="offline-count" class:error={offlineCount > 0}>{offlineCount} offline</p>
  <table>
    <thead>
      <tr>
        <th>Instanz</th><th>Service</th><th>Host</th><th>Version</th><th>Status</th><th>Detail</th>
        <th>Letzter Heartbeat</th><th>Gestartet</th><th>Fähigkeiten</th><th>Auslastung</th><th></th>
      </tr>
    </thead>
    <tbody>
      {#each view.items as i (i.instance)}
        {@const offline = i.status === 'offline'}
        <tr
          class:offline
          aria-label={offline ? `${i.instance} (offline)` : i.instance}
          data-status={i.status}
        >
          <td>{i.instance}</td>
          <td>{i.service}</td>
          <td>{i.host}</td>
          <td>{i.version}</td>
          <td>
            <StatusBadge status={i.status} />
            {#if i.paused}<StatusBadge status="paused" />{/if}
          </td>
          <td>{i.status_detail ?? ''}</td>
          <td>{formatRelative(i.last_heartbeat_at, now)}</td>
          <td>{formatRelative(i.started_at, now)}</td>
          <td>
            {#if i.capabilities}
              {@const c = i.capabilities}
              {#if c.platform}<div>Plattform: {c.platform}</div>{/if}
              {#if c.profiles?.length}<div>Profile: {c.profiles.join(', ')}</div>{/if}
              {#if c.hwaccel?.length}<div>HW: {c.hwaccel.join(', ')}</div>{/if}
              {#if c.parallel_jobs !== undefined}<div>Parallel: {c.parallel_jobs}</div>{/if}
            {/if}
          </td>
          <td>
            {#if i.load?.max_jobs !== undefined}{i.load.active_jobs ?? 0}/{i.load.max_jobs}{/if}
          </td>
          <td>
            {#if !i.pausable}
              <!-- catalog etc. have no pause/resume consumers (#254) -->
            {:else if view.pending.has(i.instance)}
              <button disabled>angefordert …</button>
            {:else if i.paused}
              <button disabled={offline} onclick={() => void view.resume(i.instance)}>
                Fortsetzen
              </button>
            {:else}
              <button disabled={offline} onclick={() => void view.pause(i.instance)}>
                Pausieren
              </button>
            {/if}
          </td>
        </tr>
      {/each}
    </tbody>
  </table>
{:else if !view.error}
  <p>Lade …</p>
{/if}

<style>
  tr.offline {
    opacity: 0.65;
    box-shadow: inset 4px 0 var(--bad);
  }
</style>
