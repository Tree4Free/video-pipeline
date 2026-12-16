<script lang="ts">
  import ArtistPicker, { type PickerResult } from '#lib/components/ArtistPicker.svelte';
  import type { AssignTarget, UnsortedItem } from '#lib/artists/api';
  import { checkFileStem, nfc, splitFileName } from '#lib/naming';
  import { errorMessage } from '#lib/videos/rename';

  interface Props {
    item: UnsortedItem;
    requested: boolean;
    /** Message of a failed assignment (`sort.failed`). */
    failure?: string | null;
    onassign: (item: UnsortedItem, target: AssignTarget, title: string) => Promise<void>;
  }

  let { item, requested, failure = null, onassign }: Props = $props();

  const stored = $derived(item.video.stored_path ? splitFileName(item.video.stored_path) : null);
  // svelte-ignore state_referenced_locally
  let title = $state(stored?.stem ?? item.title);
  let picked: PickerResult | null = $state(null);
  let busy = $state(false);
  let error: string | null = $state(null);

  const ext = $derived(stored?.ext ?? item.video.original_name.match(/\.([^./]+)$/)?.[1] ?? '');
  const problem = $derived(checkFileStem(title, ext));
  const errorId = $derived(`name-error-${item.video.id}`);
  const target = $derived.by(() => {
    if (!picked) return null;
    const file = `${title || '…'}${ext ? `.${ext}` : ''}`;
    return picked.kind === 'existing'
      ? `library/${picked.artist.group}/${picked.artist.name}/${file}`
      : `library/<Gruppe wird beim Anlegen bestimmt>/${picked.name}/${file}`;
  });
  const canSubmit = $derived(!busy && !requested && picked !== null && problem === null);
  const canSubmitWithoutArtist = $derived(!busy && !requested && problem === null);

  function targetOf(p: PickerResult | null): AssignTarget | null {
    if (!p) return null;
    return p.kind === 'existing' ? { artistId: p.artist.id } : { artistName: p.name };
  }

  /** `target` `{ noArtist: true }` files the video without an artist. */
  async function submit(target: AssignTarget | null): Promise<void> {
    if (!target) return;
    busy = true;
    error = null;
    try {
      await onassign(item, target, nfc(title));
    } catch (e) {
      error = errorMessage(e);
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
        Dateiname
        <span class="field">
          <input
            type="text"
            bind:value={title}
            aria-invalid={problem !== null}
            aria-describedby={problem ? errorId : undefined}
          />
          {#if ext}<span class="meta">.{ext}</span>{/if}
        </span>
      </label>
      <ArtistPicker onselect={(r) => (picked = r)} />
      <div class="actions">
        <button class="primary" onclick={() => void submit(targetOf(picked))} disabled={!canSubmit}>
          Zuordnen
        </button>
        <button
          onclick={() => void submit({ noArtist: true })}
          disabled={!canSubmitWithoutArtist}
          title="Ohne Künstler in den Ordner für Videos ohne Künstler ablegen (Standard: _Ohne Künstler)"
        >
          Ohne Künstler
        </button>
      </div>
    </div>
    <p class="meta target">
      {#if target}Zielpfad: <code>{target}</code>{:else}Künstler wählen, um den Zielpfad zu sehen.{/if}
    </p>
    {#if problem}<p id={errorId} class="error">{problem}</p>{/if}
    {#if error ?? failure}<p class="error" role="alert">{error ?? failure}</p>{/if}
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
  .actions {
    display: flex;
    gap: 0.5rem;
  }
  .form label {
    display: block;
  }
  .field {
    display: flex;
    gap: 0.3rem;
    align-items: center;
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
