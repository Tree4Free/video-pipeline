<script lang="ts">
  import { page } from '$app/state';
  import { CONFIG_DEFS } from '$lib/settings/schemas';

  let { children } = $props();
</script>

<h1>Einstellungen</h1>
<nav class="sub" aria-label="Einstellungsbereiche">
  <a href="/settings" aria-current={page.url.pathname === '/settings' ? 'page' : undefined}>
    Übersicht
  </a>
  {#each CONFIG_DEFS as d (d.key)}
    <a
      href={`/settings/${d.key}`}
      aria-current={page.url.pathname === `/settings/${d.key}` ? 'page' : undefined}
    >
      {d.title}
    </a>
  {/each}
</nav>
{@render children()}

<style>
  .sub {
    display: flex;
    flex-wrap: wrap;
    gap: 1rem;
    margin-bottom: 1rem;
  }
  .sub a[aria-current='page'] {
    font-weight: 700;
    text-decoration: underline;
  }
</style>
