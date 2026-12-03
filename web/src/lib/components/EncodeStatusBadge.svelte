<script lang="ts">
  import type { EncodeStatus } from '#lib/api';
  import { encodeStatusLabel } from '#lib/labels';

  let { status, detail = null }: { status: EncodeStatus; detail?: string | null } = $props();
  const title = $derived(
    (status === 'SKIPPED' || status === 'FAILED') && detail ? detail : undefined
  );
</script>

<span class="badge" data-status={status} {title}>{encodeStatusLabel[status]}</span>

<style>
  .badge {
    display: inline-block;
    padding: 0.1rem 0.5rem;
    border: 1px solid currentColor;
    border-radius: 999px;
    font-size: 0.85rem;
    white-space: nowrap;
  }
  [data-status='DONE'] {
    color: var(--ok);
  }
  [data-status='QUEUED'],
  [data-status='ENCODING'],
  [data-status='SKIPPED'] {
    color: var(--warn);
  }
  [data-status='FAILED'] {
    color: var(--bad);
    font-weight: 600;
  }
  [data-status='NONE'],
  [data-status='EXCLUDED'] {
    color: var(--muted);
  }
</style>
