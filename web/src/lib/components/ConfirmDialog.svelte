<script lang="ts">
  import type { Snippet } from 'svelte';

  // Shared confirmation dialog (#44, #45, #46). Keep this interface stable.
  interface Props {
    open: boolean;
    title: string;
    confirmLabel: string;
    danger?: boolean;
    /** The user must type exactly this text before "confirm" is enabled. */
    requireText?: string;
    busy?: boolean;
    children?: Snippet;
    onconfirm?: () => void;
    oncancel?: () => void;
  }

  let {
    open,
    title,
    confirmLabel,
    danger = false,
    requireText,
    busy = false,
    children,
    onconfirm,
    oncancel
  }: Props = $props();

  const uid = $props.id();
  const titleId = `confirm-title-${uid}`;
  let dialog: HTMLDialogElement | undefined = $state();
  let cancelButton: HTMLButtonElement | undefined = $state();
  let typed = $state('');

  const confirmDisabled = $derived(busy || (requireText !== undefined && typed !== requireText));

  $effect(() => {
    if (!dialog) return;
    if (open && !dialog.open) {
      typed = '';
      dialog.showModal();
      cancelButton?.focus();
    } else if (!open && dialog.open) {
      dialog.close();
    }
  });

  function cancel(e: Event): void {
    // Esc fires `cancel`; the parent owns the `open` state.
    e.preventDefault();
    if (!busy) oncancel?.();
  }
</script>

<dialog bind:this={dialog} aria-labelledby={titleId} class:danger oncancel={cancel}>
  <h2 id={titleId}>{title}</h2>
  <div class="body">{@render children?.()}</div>
  {#if requireText !== undefined}
    <label class="require">
      Zum Bestätigen „{requireText}“ eingeben
      <input type="text" bind:value={typed} autocomplete="off" />
    </label>
  {/if}
  <div class="actions">
    <button type="button" bind:this={cancelButton} onclick={() => oncancel?.()} disabled={busy}>
      Abbrechen
    </button>
    <button
      type="button"
      class="confirm"
      class:danger
      disabled={confirmDisabled}
      onclick={() => onconfirm?.()}
    >
      {confirmLabel}
    </button>
  </div>
</dialog>

<style>
  dialog {
    max-width: 32rem;
    padding: 1rem 1.25rem;
    border: 1px solid var(--line);
    border-radius: 8px;
    background: var(--panel);
    color: var(--fg);
  }
  dialog.danger {
    border-color: var(--bad);
  }
  dialog::backdrop {
    background: rgb(0 0 0 / 0.45);
  }
  h2 {
    margin-top: 0;
    font-size: 1.1rem;
  }
  .require {
    display: block;
    margin-top: 0.75rem;
  }
  .require input {
    display: block;
    width: 100%;
    margin-top: 0.25rem;
  }
  .actions {
    display: flex;
    justify-content: flex-end;
    gap: 0.5rem;
    margin-top: 1rem;
  }
  .confirm.danger {
    background: var(--bad);
    border-color: var(--bad);
    color: #fff;
  }
</style>
