<script lang="ts">
  import { api } from '#lib/api/client';
  import { buildInfo as ui, formatCommit, makeBuildInfo, type BuildInfo } from '#lib/build-info';

  let { info = ui }: { info?: BuildInfo } = $props();

  let backend = $state<BuildInfo | null>(null);

  $effect(() => {
    let cancelled = false;
    api
      .GET('/health')
      .then(({ data }) => {
        if (!cancelled && data) {
          const c = data.commit.replace(/-dirty$/, '');
          backend = makeBuildInfo(c.slice(0, 12), data.commit.endsWith('-dirty'));
        }
      })
      .catch(() => {});
    return () => {
      cancelled = true;
    };
  });

  const mismatch = $derived(
    backend !== null &&
      info.commit !== 'unknown' &&
      backend.commit !== 'unknown' &&
      info.commit !== backend.commit
  );
</script>

{#snippet hash(i: BuildInfo)}
  {#if i.url}
    <a href={i.url} target="_blank" rel="noopener"><code>{formatCommit(i)}</code></a>
  {:else}
    <code>{formatCommit(i)}</code>
  {/if}
{/snippet}

<div class="build-info">
  <span>UI {@render hash(info)}</span>
  {#if backend}
    <span>Backend {@render hash(backend)}</span>
  {/if}
  {#if mismatch}
    <span
      class="warn"
      role="img"
      title="UI und Backend stammen aus unterschiedlichen Builds – Seite neu laden"
      aria-label="UI und Backend stammen aus unterschiedlichen Builds – Seite neu laden"
    >
      ⚠
    </span>
  {/if}
</div>

<style>
  .build-info {
    display: flex;
    flex-direction: column;
    gap: 0.15rem;
    margin-top: auto;
    padding: 0.6rem 1rem 0;
    font-size: 0.72rem;
    color: var(--muted);
    opacity: 0.8;
  }
  a {
    color: inherit;
  }
  .warn {
    color: var(--warn);
  }
</style>
