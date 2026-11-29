<script module lang="ts">
  export type BadgeStatus = 'online' | 'degraded' | 'offline' | 'paused';
  const META: Record<BadgeStatus, { icon: string; text: string }> = {
    online: { icon: '●', text: 'online' },
    degraded: { icon: '▲', text: 'eingeschränkt' },
    offline: { icon: '✖', text: 'offline' },
    paused: { icon: '❚❚', text: 'pausiert' }
  };
</script>

<script lang="ts">
  let { status }: { status: BadgeStatus } = $props();
  const meta = $derived(META[status]);
</script>

<span class="badge" data-status={status}>
  <span aria-hidden="true">{meta.icon}</span>
  {meta.text}
</span>

<style>
  .badge {
    display: inline-block;
    padding: 0.1rem 0.5rem;
    border: 1px solid currentColor;
    border-radius: 999px;
    font-size: 0.85rem;
    white-space: nowrap;
  }
  [data-status='online'] {
    color: var(--ok);
  }
  [data-status='degraded'],
  [data-status='paused'] {
    color: var(--warn);
  }
  [data-status='offline'] {
    color: var(--bad);
    font-weight: 600;
  }
</style>
