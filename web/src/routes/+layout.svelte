<script lang="ts">
  import '../app.css';
  import { page } from '$app/state';
  import { areas } from '#lib/nav';
  import { session, logout } from '#lib/session.svelte';
  import { live } from '#lib/live';
  import BuildInfo from '#lib/components/BuildInfo.svelte';

  let { children } = $props();

  $effect(() => {
    if (session.user) live.connect();
    else live.close();
  });

  const statusLabel = {
    connecting: 'verbindet …',
    open: 'live',
    reconnecting: 'getrennt – verbinde neu …',
    closed: 'offline',
    unauthorized: 'Sitzung abgelaufen'
  } as const;

  const isActive = (path: string) =>
    path === '/' ? page.url.pathname === '/' : page.url.pathname.startsWith(path);
</script>

{#if session.user}
  <header>
    <strong>Video-Pipeline</strong>
    <span class="live" data-status={live.status} title="Live-Verbindung">
      ● {statusLabel[live.status]}
    </span>
    <span class="spacer"></span>
    <span>{session.user.username}</span>
    <button onclick={() => logout()}>Abmelden</button>
  </header>
  <div class="shell">
    <nav aria-label="Bereiche">
      {#each areas as area (area.path)}
        <a href={area.path} aria-current={isActive(area.path) ? 'page' : undefined}>{area.label}</a>
      {/each}
      <BuildInfo />
    </nav>
    <main>{@render children()}</main>
  </div>
{:else}
  <main class="solo">{@render children()}</main>
{/if}

<style>
  header {
    display: flex;
    gap: 1rem;
    align-items: center;
    padding: 0.6rem 1rem;
    border-bottom: 1px solid var(--line);
    background: var(--panel);
  }
  .spacer {
    flex: 1;
  }
  .live[data-status='open'] {
    color: var(--ok);
  }
  .live[data-status='reconnecting'],
  .live[data-status='connecting'] {
    color: var(--warn);
  }
  .live[data-status='unauthorized'],
  .live[data-status='closed'] {
    color: var(--bad);
  }
  .shell {
    display: flex;
    min-height: calc(100vh - 3rem);
  }
  nav {
    display: flex;
    flex-direction: column;
    width: 11rem;
    padding: 0.8rem 0;
    border-right: 1px solid var(--line);
  }
  nav a {
    padding: 0.4rem 1rem;
    color: var(--fg);
    text-decoration: none;
  }
  nav a[aria-current='page'] {
    background: var(--panel);
    box-shadow: inset 3px 0 var(--accent);
    font-weight: 600;
  }
  main {
    flex: 1;
    padding: 1rem 1.5rem;
  }
  .solo {
    max-width: 24rem;
    margin: 10vh auto;
  }
</style>
