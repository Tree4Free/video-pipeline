import { render, screen } from '@testing-library/svelte';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { server } from '../../mocks/node';
import { resetMockArtists } from '../../mocks/artists';
import { resetMockSession } from '../../mocks/handlers';

vi.mock('#lib/api/client', async (orig) => {
  const m = await orig<typeof import('#lib/api/client')>();
  return {
    ...m,
    api: m.createApi({
      baseUrl: `${location.origin}/api/v1`,
      fetch: (input, init) => globalThis.fetch(input, init)
    })
  };
});

import ArtistPicker from './ArtistPicker.svelte';

describe('ArtistPicker', () => {
  beforeEach(() => {
    server.listen({ onUnhandledRequest: 'error' });
    resetMockSession(true);
    resetMockArtists();
  });
  afterEach(() => {
    server.resetHandlers();
    server.close();
  });

  it('searches_and_selects_with_click', async () => {
    const onselect = vi.fn();
    const user = userEvent.setup();
    render(ArtistPicker, { debounceMs: 0, onselect });
    await user.type(screen.getByRole('combobox'), 'lena');
    const option = await screen.findByRole('option', { name: /Lena Muster/ });
    expect(option).toHaveTextContent('Gruppe jkl');
    await user.click(option);
    expect(onselect).toHaveBeenLastCalledWith({
      kind: 'existing',
      artist: expect.objectContaining({ id: 1, name: 'Lena Muster' })
    });
    expect(screen.getByRole('combobox')).toHaveValue('Lena Muster');
  });

  it('shows_which_alias_matched', async () => {
    const user = userEvent.setup();
    render(ArtistPicker, { debounceMs: 0 });
    await user.type(screen.getByRole('combobox'), 'Three');
    const option = await screen.findByRole('option', { name: /3 Doors Up/ });
    expect(option).toHaveTextContent('gefunden über Alias „Three Doors Up“');
  });

  it('is_operable_by_keyboard', async () => {
    const onselect = vi.fn();
    const user = userEvent.setup();
    render(ArtistPicker, { debounceMs: 0, onselect });
    const input = screen.getByRole('combobox');
    await user.type(input, 'm');
    await screen.findAllByRole('option');
    expect(input).toHaveAttribute('aria-expanded', 'true');
    const first = screen.getAllByRole('option')[0]!;
    expect(input).toHaveAttribute('aria-activedescendant', first.id);
    await user.keyboard('{ArrowDown}');
    const second = screen.getAllByRole('option')[1]!;
    expect(input).toHaveAttribute('aria-activedescendant', second.id);
    expect(second).toHaveAttribute('aria-selected', 'true');
    await user.keyboard('{ArrowUp}{Enter}');
    expect(onselect).toHaveBeenCalledTimes(1);
    expect(onselect.mock.calls[0]![0]).toMatchObject({ kind: 'existing' });
    expect(input).toHaveAttribute('aria-expanded', 'false');
  });

  it('escape_closes_the_list', async () => {
    const user = userEvent.setup();
    render(ArtistPicker, { debounceMs: 0 });
    const input = screen.getByRole('combobox');
    await user.type(input, 'lena');
    await screen.findByRole('option', { name: /Lena Muster/ });
    await user.keyboard('{Escape}');
    expect(input).toHaveAttribute('aria-expanded', 'false');
  });

  it('offers_new_artist_as_last_entry', async () => {
    const onselect = vi.fn();
    const user = userEvent.setup();
    render(ArtistPicker, { debounceMs: 0, onselect });
    await user.type(screen.getByRole('combobox'), 'Brandneu');
    const option = await screen.findByRole('option', { name: 'Neuer Künstler „Brandneu“ anlegen' });
    expect(screen.getAllByRole('option').at(-1)).toBe(option);
    await user.keyboard('{Enter}');
    expect(onselect).toHaveBeenCalledWith({ kind: 'new', name: 'Brandneu' });
  });

  it('hides_new_entry_when_name_exists_or_not_allowed', async () => {
    const user = userEvent.setup();
    const { unmount } = render(ArtistPicker, { debounceMs: 0 });
    await user.type(screen.getByRole('combobox'), 'lena muster');
    await screen.findByRole('option', { name: /Lena Muster/ });
    expect(screen.queryByText(/Neuer Künstler/)).toBeNull();
    unmount();

    render(ArtistPicker, { debounceMs: 0, allowNew: false });
    await user.type(screen.getByRole('combobox'), 'xyz');
    await vi.waitFor(() => expect(screen.getByRole('combobox')).toHaveValue('xyz'));
    expect(screen.queryByRole('option')).toBeNull();
  });

  it('excludes_given_artist', async () => {
    const user = userEvent.setup();
    render(ArtistPicker, { debounceMs: 0, allowNew: false, excludeId: 1 });
    await user.type(screen.getByRole('combobox'), 'lena');
    await vi.waitFor(() => expect(screen.getByRole('combobox')).toHaveValue('lena'));
    expect(screen.queryByRole('option', { name: /Lena Muster/ })).toBeNull();
  });

  it('clears_selection_when_text_is_edited', async () => {
    const onselect = vi.fn();
    const user = userEvent.setup();
    render(ArtistPicker, { debounceMs: 0, onselect });
    await user.type(screen.getByRole('combobox'), 'lena');
    await user.click(await screen.findByRole('option', { name: /Lena Muster/ }));
    await user.type(screen.getByRole('combobox'), 'x');
    expect(onselect).toHaveBeenLastCalledWith(null);
  });
});
