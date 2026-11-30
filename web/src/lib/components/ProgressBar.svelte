<script lang="ts">
  import { formatPercent100 } from '#lib/format';

  let { value, label }: { value: number; label?: string } = $props();
  const clamped = $derived(Math.min(100, Math.max(0, value)));
</script>

<span class="bar">
  <progress max="100" value={clamped} aria-label={label ?? 'Fortschritt'}></progress>
  <span>{formatPercent100(clamped)}</span>
</span>

<style>
  .bar {
    display: inline-flex;
    gap: 0.5rem;
    align-items: center;
  }
  progress {
    width: 9rem;
    accent-color: var(--accent);
  }
</style>
