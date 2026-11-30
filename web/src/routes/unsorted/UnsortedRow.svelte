<script lang="ts">
  import ArtistPicker, { type PickerResult } from '#lib/components/ArtistPicker.svelte';
  import type { UnsortedItem } from '#lib/artists/api';

  interface Props {
    item: UnsortedItem;
    requested: boolean;
    onassign: (item: UnsortedItem, picked: PickerResult, title: string) => Promise<void>;
  }

  let { item, requested, onassign }: Props = $props();

  // svelte-ignore state_referenced_locally
  let title = $state(item.title);
  let picked: PickerResult | null = $state(null);
  let busy = $state(false);
  let error: string | null = $state(null);

  const ext = $derived(item.video.original_name.match(/\.[^./]+$/)?.[0] ?? '');
  const target = $derived.by(() => {
    if (!picked) return null;
    const file = `${title.trim() || '…'}${ext}`;
    return picked.kind === 'existing'
      ? `library/${picked.artist.group}/${picked.artist.name}/${file}`
      : `library/<Gruppe wird beim Anlegen bestimmt>/${picked.name}/${file}`;
  });
  const canSubmit = $derived(!busy && !requested && picked !== null && title.trim() !== '');

  async function submit(): Promise<void> {
    if (!picked) return;
    busy = true;
    error = null;
    try {
      await onassign(item, picked, title.trim());
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    } finally {
      busy = false;
    }
  }
</script>

<li data-testid="unsorted-row" aria-label={item.video.original_name} class:requested>
  <div class="head">
    <strong>{item.video.original_name}</strong>
    {#if item.inbox_relpath}<span class="meta">{item.inbox_relpath}</span>{/if}
    {#if item.suggestion}
      <span class="meta">Vorschlag: {item.suggestion.artist.name}</span>
    {/if}
  </div>
  {#if requested}
    <p class="meta">Zuordnung angefordert …</p>
  {:else}
    <div class="form">
      <label>
        Titel
        <input type="text" bind:value={title} />
      </label>
      <ArtistPicker onselect={(r) => (picked = r)} />
      <button class="primary" onclick={() => void submit()} disabled={!canSubmit}>Zuordnen</button>
    </div>
    <p class="meta target">
      {#if target}Zielpfad: <code>{target}</code>{:else}Künstler wählen, um den Zielpfad zu sehen.{/if}
    </p>
    {#if error}<p class="error" role="alert">{error}</p>{/if}
  {/if}
</li>

<style>
  li {
    padding: 0.75rem 0;
    border-bottom: 1px solid var(--line);
    list-style: none;
  }
  li.requested {
    opacity: 0.6;
  }
  .head {
    display: flex;
    gap: 0.75rem;
    align-items: baseline;
    flex-wrap: wrap;
  }
  .form {
    display: grid;
    grid-template-columns: 1fr 1fr auto;
    gap: 0.75rem;
    align-items: end;
    margin-top: 0.5rem;
  }
  .form label {
    display: block;
  }
  .form input {
    display: block;
    width: 100%;
    box-sizing: border-box;
    margin-top: 0.25rem;
  }
  .meta {
    color: var(--muted);
    font-size: 0.85rem;
  }
  .target {
    margin: 0.4rem 0 0;
  }
  .error {
    color: var(--bad);
  }
</style>
