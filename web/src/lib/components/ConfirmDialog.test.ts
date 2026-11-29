import { render, screen } from '@testing-library/svelte';
import userEvent from '@testing-library/user-event';
import { createRawSnippet } from 'svelte';
import { describe, expect, it, vi } from 'vitest';
import ConfirmDialog from './ConfirmDialog.svelte';

const children = createRawSnippet(() => ({ render: () => '<p>Inhalt</p>' }));

function setup(props: Record<string, unknown> = {}) {
  const onconfirm = vi.fn();
  const oncancel = vi.fn();
  render(ConfirmDialog, {
    open: true,
    title: 'Titel',
    confirmLabel: 'Los',
    children,
    onconfirm,
    oncancel,
    ...props
  });
  return { onconfirm, oncancel };
}

describe('ConfirmDialog', () => {
  it('is_labelled_and_focuses_cancel', () => {
    setup();
    const dialog = screen.getByRole('dialog', { name: 'Titel' });
    expect(dialog).toHaveTextContent('Inhalt');
    expect(screen.getByRole('button', { name: 'Abbrechen' })).toHaveFocus();
  });

  it('confirm_and_cancel_buttons_call_handlers', async () => {
    const { onconfirm, oncancel } = setup();
    const user = userEvent.setup();
    await user.click(screen.getByRole('button', { name: 'Los' }));
    expect(onconfirm).toHaveBeenCalledTimes(1);
    await user.click(screen.getByRole('button', { name: 'Abbrechen' }));
    expect(oncancel).toHaveBeenCalledTimes(1);
  });

  it('escape_cancels', () => {
    const { oncancel, onconfirm } = setup();
    screen
      .getByRole('dialog', { name: 'Titel' })
      .dispatchEvent(new Event('cancel', { cancelable: true }));
    expect(oncancel).toHaveBeenCalledTimes(1);
    expect(onconfirm).not.toHaveBeenCalled();
  });

  it('require_text_blocks_confirm_until_typed', async () => {
    const { onconfirm } = setup({ requireText: 'LÖSCHEN', danger: true });
    const user = userEvent.setup();
    const confirm = screen.getByRole('button', { name: 'Los' });
    expect(confirm).toBeDisabled();
    await user.type(screen.getByRole('textbox'), 'LÖSCH');
    expect(confirm).toBeDisabled();
    await user.type(screen.getByRole('textbox'), 'EN');
    expect(confirm).toBeEnabled();
    await user.click(confirm);
    expect(onconfirm).toHaveBeenCalledTimes(1);
  });

  it('busy_disables_buttons', () => {
    setup({ busy: true });
    expect(screen.getByRole('button', { name: 'Los' })).toBeDisabled();
    expect(screen.getByRole('button', { name: 'Abbrechen' })).toBeDisabled();
  });

  it('closed_dialog_is_not_shown', () => {
    setup({ open: false });
    expect(screen.queryByRole('dialog', { name: 'Titel' })).toBeNull();
  });
});
