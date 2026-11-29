<script lang="ts">
  let { label, value, href }: { label: string; value: string; href?: string } = $props();
</script>

<div class="tile">
  <span class="label">{label}</span>
  {#if href}
    <a class="value" {href}>{value}</a>
  {:else}
    <span class="value">{value}</span>
  {/if}
</div>

<style>
  .tile {
    display: flex;
    flex-direction: column;
    gap: 0.2rem;
    padding: 0.7rem 0.9rem;
    border: 1px solid var(--line);
    border-radius: 6px;
    background: var(--panel);
  }
  .label {
    color: var(--muted);
    font-size: 0.8rem;
  }
  .value {
    font-size: 1.3rem;
    font-weight: 600;
  }
</style>
