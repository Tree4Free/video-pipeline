<script lang="ts">
  import type { LogEntry } from '#lib/api';

  let {
    entry,
    expanded,
    ontoggle,
    onfilterCorrelation
  }: {
    entry: LogEntry;
    expanded: boolean;
    ontoggle: (id: number) => void;
    onfilterCorrelation: (cid: string) => void;
  } = $props();

  const time = $derived(
    new Date(entry.ts).toLocaleTimeString('de-DE', { hour12: false }) +
      '.' +
      String(new Date(entry.ts).getMilliseconds()).padStart(3, '0')
  );
  const date = $derived(new Date(entry.ts).toLocaleDateString('de-DE'));
  const fields = $derived(Object.entries(entry.fields));
</script>

<tr class="entry" data-level={entry.level}>
  <td class="ts"><time datetime={entry.ts} title={`${date} ${time}`}>{time}</time></td>
  <td class="instance">{entry.instance}</td>
  <td><span class="level" data-level={entry.level}>{entry.level}</span></td>
  <td class="message">
    <button
      type="button"
      class="toggle"
      aria-expanded={expanded}
      aria-label={`Details zu Eintrag ${entry.id}`}
      onclick={() => ontoggle(entry.id)}
    >
      {expanded ? '▾' : '▸'}
    </button>
    {entry.message}
    {#if entry.video_id !== null}
      <a href={`/videos/${entry.video_id}`}>Video #{entry.video_id}</a>
    {/if}
  </td>
</tr>
{#if expanded}
  <tr class="detail">
    <td colspan="4">
      <dl>
        <dt>Zeit</dt>
        <dd>{date} {time}</dd>
        <dt>target</dt>
        <dd><code>{entry.target}</code></dd>
        {#each fields as [k, v] (k)}
          <dt>{k}</dt>
          <dd>{String(v)}</dd>
        {/each}
        {#if entry.correlation_id}
          <dt>Korrelation</dt>
          <dd>
            <code>{entry.correlation_id}</code>
            <button type="button" onclick={() => onfilterCorrelation(entry.correlation_id!)}>
              Nach Korrelation filtern
            </button>
          </dd>
        {/if}
        {#if entry.video_id !== null}
          <dt>Video</dt>
          <dd><a href={`/videos/${entry.video_id}`}>Video #{entry.video_id}</a></dd>
        {/if}
      </dl>
    </td>
  </tr>
{/if}

<style>
  td {
    padding: 0.25rem 0.5rem;
    vertical-align: top;
    border-bottom: 1px solid var(--line);
  }
  .ts,
  .instance {
    white-space: nowrap;
    font-variant-numeric: tabular-nums;
  }
  .message {
    overflow-wrap: anywhere;
  }
  .toggle {
    padding: 0 0.3rem;
    border: 0;
    background: none;
  }
  .level {
    display: inline-block;
    min-width: 4.2em;
    text-align: center;
    border: 1px solid var(--muted);
    border-radius: 4px;
    font-size: 0.75rem;
    padding: 0 0.3rem;
    color: var(--muted);
  }
  .level[data-level='ERROR'] {
    border-color: var(--bad);
    color: var(--bad);
    font-weight: 600;
  }
  .level[data-level='WARN'] {
    border-color: var(--warn);
    color: var(--warn);
  }
  dl {
    display: grid;
    grid-template-columns: max-content 1fr;
    gap: 0.2rem 0.8rem;
    margin: 0;
  }
  dt {
    color: var(--muted);
  }
  dd {
    margin: 0;
    overflow-wrap: anywhere;
  }
</style>
