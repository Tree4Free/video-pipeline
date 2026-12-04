<script lang="ts">
  import type { Schemas } from '#lib/api';
  import { checkFileStem, splitFileName } from '#lib/naming';

  interface Props {
    /** The dialog is open while this is not `null`. */
    video: Schemas['VideoSummary'] | null;
    busy: boolean;
    /** Error of the last API call (shown as alert). */
    error: string | null;
    onsubmit: (title: string) => void;
    oncancel: () => void;
  }

  let { video, busy, error, onsubmit, oncancel }: Props = $props();

  const uid = $props.id();
  const titleId = `rename-title-${uid}`;
  const hintId = `rename-hint-${uid}`;
  let dialog: HTMLDialogElement | undefined = $state();
  let input: HTMLInputElement | undefined = $state();
  let value = $state('');
  let touched = $state(false);

  const parts = $derived(video?.stored_path ? splitFileName(video.stored_path) : null);
  const ext = $derived(parts?.ext ?? '');
  const current = $derived(parts?.stem ?? '');
  const problem = $derived(touched ? checkFileStem(value, ext, current) : null);
  const valid = $derived(checkFileStem(value, ext, current) === null);
  const preview = $derived(parts ? `${parts.dir}/${value || '…'}.${ext}` : '');

  $effect(() => {
    if (!dialog) return;
    if (video && !dialog.open) {
      value = parts?.stem ?? '';
      touched = false;
      dialog.showModal();
      input?.focus();
      input?.select();
    } else if (!video && dialog.open) {
      dialog.close();
    }
  });

  function cancel(e: Event): void {
    // Esc fires `cancel`; the parent owns the open state.
    e.preventDefault();
    if (!busy) oncancel();
  }

  function submit(e: Event): void {
    e.preventDefault();
    if (valid && !busy) onsubmit(value);
  }
</script>

<dialog bind:this={dialog} aria-labelledby={titleId} oncancel={cancel}>
  <h2 id={titleId}>Video umbenennen</h2>
  {#if video && parts}
    <p>Aktuell: <code>{current}.{ext}</code></p>
    <form onsubmit={submit}>
      <label>
        Dateiname
        <span class="field">
          <input
            type="text"
            bind:this={input}
            bind:value
            oninput={() => (touched = true)}
            autocomplete="off"
            aria-invalid={problem !== null}
            aria-describedby={problem ? hintId : undefined}
          />
          <span class="ext">.{ext}</span>
        </span>
      </label>
      <p id={hintId} class="error" aria-live="polite">{problem ?? ''}</p>
      <p class="meta">Neuer Pfad: <code>{preview}</code></p>
      {#if error}<p class="error" role="alert">{error}</p>{/if}
      <div class="actions">
        <button type="button" onclick={() => oncancel()} disabled={busy}>Abbrechen</button>
        <button type="submit" class="primary" disabled={!valid || busy}>
          {busy ? 'Wird angefordert …' : 'Umbenennen'}
        </button>
      </div>
    </form>
  {/if}
</dialog>

<style>
  dialog {
    width: min(36rem, 92vw);
    padding: 1rem 1.25rem;
    border: 1px solid var(--line);
    border-radius: 8px;
    background: var(--panel);
    color: var(--fg);
  }
  dialog::backdrop {
    background: rgb(0 0 0 / 0.45);
  }
  h2 {
    margin-top: 0;
    font-size: 1.1rem;
  }
  .field {
    display: flex;
    gap: 0.3rem;
    align-items: center;
    margin-top: 0.25rem;
  }
  .field input {
    flex: 1;
  }
  .ext {
    color: var(--muted);
  }
  .error {
    color: var(--bad);
    min-height: 1.2em;
    margin: 0.3rem 0;
  }
  .meta {
    color: var(--muted);
    font-size: 0.85rem;
  }
  .actions {
    display: flex;
    justify-content: flex-end;
    gap: 0.5rem;
    margin-top: 1rem;
  }
</style>
