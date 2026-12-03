import { fireEvent, render, screen, waitFor, within } from '@testing-library/svelte';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { server } from '../../mocks/node';
import { resetMockSession, resetMockSettings } from '../../mocks/handlers';

const pageState = vi.hoisted(() => ({ key: 'sorter' }));
vi.mock('$app/state', () => ({ page: { params: pageState } }));

const navCallbacks: ((nav: { cancel: () => void }) => void)[] = [];
vi.mock('$app/navigation', () => ({
  goto: vi.fn(),
  beforeNavigate: (cb: (nav: { cancel: () => void }) => void) => navCallbacks.push(cb)
}));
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

import SettingsEditor from '#lib/settings/SettingsEditor.svelte';
import KeyPage from './[key]/+page.svelte';

interface Seen {
  method: string;
  path: string;
  ifMatch: string | null;
  body: unknown;
}
const seen: Seen[] = [];
const writes = () => seen.filter((s) => s.method !== 'GET');

describe('settings editor', () => {
  beforeEach(() => {
    server.listen({ onUnhandledRequest: 'error' });
    resetMockSession(true);
    resetMockSettings();
    seen.length = 0;
    navCallbacks.length = 0;
    server.events.on('request:start', async ({ request }) => {
      const body =
        request.method === 'GET'
          ? null
          : await request
              .clone()
              .json()
              .catch(() => null);
      seen.push({
        method: request.method,
        path: new URL(request.url).pathname,
        ifMatch: request.headers.get('If-Match'),
        body
      });
    });
  });
  afterEach(() => {
    server.events.removeAllListeners();
    server.resetHandlers();
    server.close();
  });

  const save = () => screen.getByRole('button', { name: 'Speichern' });

  it('shows_defaults_when_nothing_is_stored_404', async () => {
    render(SettingsEditor, { key: 'encoder' });
    expect(await screen.findByTestId('settings-meta')).toHaveTextContent(
      'Standardwerte; noch nicht gespeichert'
    );
    expect(screen.getByLabelText('parallel_jobs')).toHaveValue(3);
    expect(save()).toBeDisabled();
  });

  it('loads_stored_revision', async () => {
    render(SettingsEditor, { key: 'sorter' });
    expect(await screen.findByTestId('settings-meta')).toHaveTextContent('Revision 3');
    expect(screen.getByLabelText('ignore_leading_articles')).toBeChecked();
  });

  it('save_sends_put_with_if_match_and_comment', async () => {
    const user = userEvent.setup();
    render(SettingsEditor, { key: 'sorter' });
    await screen.findByTestId('settings-meta');
    await user.clear(screen.getByLabelText('other_group'));
    await user.type(screen.getByLabelText('other_group'), 'zahlen');
    await user.type(screen.getByLabelText('Kommentar (optional)'), 'Test');
    await user.click(save());
    await screen.findByText('Gespeichert als Revision 4.');
    const put = writes()[0];
    expect(put?.method).toBe('PUT');
    expect(put?.path).toBe('/api/v1/settings/sorter');
    expect(put?.ifMatch).toBe('"3"');
    expect(put?.body).toEqual({
      value: {
        ignore_leading_articles: true,
        trash: { auto_purge_after_days: 30 },
        other_group: 'zahlen'
      },
      comment: 'Test'
    });
    expect(save()).toBeDisabled();
  });

  it('first_write_without_stored_value_sends_no_if_match', async () => {
    const user = userEvent.setup();
    render(SettingsEditor, { key: 'encoder' });
    await screen.findByTestId('settings-meta');
    await user.clear(screen.getByLabelText('parallel_jobs'));
    await user.type(screen.getByLabelText('parallel_jobs'), '5');
    await user.click(save());
    await screen.findByText('Gespeichert als Revision 1.');
    expect(writes()[0]?.ifMatch).toBeNull();
    expect(writes()[0]?.body).toEqual({ value: { parallel_jobs: 5 } });
  });

  it('client_validation_blocks_saving_and_marks_the_field', async () => {
    const user = userEvent.setup();
    render(SettingsEditor, { key: 'encoder' });
    await screen.findByTestId('settings-meta');
    const field = screen.getByLabelText('parallel_jobs');
    await user.clear(field);
    await user.type(field, '0');
    expect(field).toHaveAttribute('aria-invalid', 'true');
    expect(screen.getByText('Muss mindestens 1 sein')).toBeInTheDocument();
    expect(save()).toBeDisabled();
  });

  it('reset_to_default_removes_the_override_from_the_sent_value', async () => {
    const user = userEvent.setup();
    render(SettingsEditor, { key: 'sorter' });
    await screen.findByTestId('settings-meta');
    await user.type(screen.getByLabelText('Kommentar (optional)'), 'x');
    await user.click(
      screen.getByRole('button', { name: /zurücksetzen \(ignore_leading_articles\)/ })
    );
    await user.click(save());
    await screen.findByText(/Gespeichert als Revision/);
    expect(writes()[0]?.body).toEqual({
      value: { trash: { auto_purge_after_days: 30 } },
      comment: 'x'
    });
  });

  it('conflict_412_shows_dialog_with_diff_and_does_not_overwrite', async () => {
    const user = userEvent.setup();
    render(SettingsEditor, { key: 'sorter' });
    await screen.findByTestId('settings-meta');
    // Someone else saved in the meantime.
    await fetch(`${location.origin}/api/v1/settings/sorter`, {
      method: 'PUT',
      headers: { 'If-Match': '"3"', 'Content-Type': 'application/json' },
      body: JSON.stringify({ value: { other_group: 'fremd' } })
    });
    seen.length = 0;
    await user.clear(screen.getByLabelText('other_group'));
    await user.type(screen.getByLabelText('other_group'), 'meins');
    await user.click(save());
    const dialog = await screen.findByRole('dialog', {
      name: 'Die Einstellungen wurden inzwischen geändert'
    });
    expect(within(dialog).getByText('/other_group')).toBeInTheDocument();
    expect(writes().filter((w) => w.method === 'PUT')).toHaveLength(1);
    await user.click(
      within(dialog).getByRole('button', { name: 'Neu laden (eigene Änderungen verwerfen)' })
    );
    await waitFor(() => expect(screen.getByLabelText('other_group')).toHaveValue('fremd'));
    expect(writes().filter((w) => w.method === 'PUT')).toHaveLength(1);
  });

  it('server_422_errors_appear_at_the_field', async () => {
    const user = userEvent.setup();
    server.use(
      http.put('*/api/v1/settings/sorter', () =>
        HttpResponse.json(
          {
            title: 'Unprocessable Entity',
            status: 422,
            errors: [{ pointer: '/other_group', message: 'Server sagt nein' }]
          },
          { status: 422, headers: { 'Content-Type': 'application/problem+json' } }
        )
      )
    );
    render(SettingsEditor, { key: 'sorter' });
    await screen.findByTestId('settings-meta');
    await user.type(screen.getByLabelText('other_group'), 'x');
    await user.click(save());
    expect(await screen.findByText('Server sagt nein')).toBeInTheDocument();
    expect(screen.getByLabelText('other_group')).toHaveAttribute('aria-invalid', 'true');
  });

  it('history_shows_diff_and_restore_with_confirmation_sends_post', async () => {
    const user = userEvent.setup();
    render(SettingsEditor, { key: 'sorter' });
    await screen.findByTestId('settings-meta');
    await user.click(screen.getByRole('tab', { name: 'Verlauf' }));
    const rows = await screen.findAllByTestId('history-row');
    expect(rows).toHaveLength(3);
    expect(rows[0]).toHaveTextContent('3');
    expect(rows[2]).toHaveTextContent('Initial');
    await user.click(screen.getByRole('button', { name: 'Diff zu Revision 2' }));
    const diff = await screen.findByTestId('revision-diff');
    expect(diff).toHaveTextContent('/separators');
    expect(diff).toHaveTextContent('/trash');
    await user.click(within(diff).getByRole('button', { name: 'Wiederherstellen' }));
    const dialog = await screen.findByRole('dialog', { name: 'Revision wiederherstellen?' });
    expect(writes()).toHaveLength(0);
    await user.click(within(dialog).getByRole('button', { name: 'Wiederherstellen' }));
    await screen.findByText('Revision 2 wiederhergestellt als Revision 4.');
    expect(writes()[0]?.method).toBe('POST');
    expect(writes()[0]?.path).toBe('/api/v1/settings/sorter/history/2/restore');
    expect(writes()[0]?.ifMatch).toBe('"3"');
    expect(screen.getByTestId('settings-meta')).toHaveTextContent('Revision 4');
    expect(screen.getByLabelText('Kommentar (optional)')).toBeInTheDocument();
  });

  it('warns_on_navigation_with_unsaved_changes', async () => {
    const user = userEvent.setup();
    const confirm = vi.spyOn(window, 'confirm').mockReturnValue(false);
    render(SettingsEditor, { key: 'sorter' });
    await screen.findByTestId('settings-meta');
    const cancel = vi.fn();
    navCallbacks[0]?.({ cancel });
    expect(confirm).not.toHaveBeenCalled();
    await user.type(screen.getByLabelText('other_group'), 'x');
    navCallbacks[0]?.({ cancel });
    expect(confirm).toHaveBeenCalled();
    expect(cancel).toHaveBeenCalledTimes(1);
    confirm.mockRestore();
  });

  it('json_mode_edits_the_whole_override', async () => {
    const user = userEvent.setup();
    render(SettingsEditor, { key: 'encoder' });
    await screen.findByTestId('settings-meta');
    await user.click(screen.getByLabelText('Als JSON bearbeiten'));
    const area = document.getElementById('settings-json') as HTMLTextAreaElement;
    await fireEvent.input(area, { target: { value: '{"max_retries": -1}' } });
    expect(await screen.findByText(/\/max_retries: Muss mindestens 0 sein/)).toBeInTheDocument();
    expect(save()).toBeDisabled();
  });

  it('503_on_save_shows_friendly_message_and_keeps_the_draft', async () => {
    const user = userEvent.setup();
    server.use(
      http.put('*/api/v1/settings/sorter', () =>
        HttpResponse.json(
          { title: 'Service Unavailable', status: 503 },
          { status: 503, headers: { 'Content-Type': 'application/problem+json' } }
        )
      )
    );
    render(SettingsEditor, { key: 'sorter' });
    await screen.findByTestId('settings-meta');
    await user.type(screen.getByLabelText('other_group'), 'x');
    await user.click(save());
    expect(await screen.findByText(/nicht erreichbar \(503\)/)).toBeInTheDocument();
    expect(screen.getByLabelText('other_group')).toHaveValue('0-9x');
  });

  it('unknown_key_shows_message', () => {
    render(SettingsEditor, { key: 'nope' });
    expect(screen.getByRole('alert')).toHaveTextContent('Unbekannter Bereich');
  });

  it.each([
    ['sorter', 'sort-tester', 1],
    ['hash-service', 'recheck-panel', 1],
    ['analyzer', 'recheck-panel', 2],
    ['encoder', 'none', 0],
    ['catalog', 'none', 0]
  ])('tools_only_on_matching_pages_%s', async (key, testid, expected) => {
    pageState.key = key;
    render(KeyPage);
    await screen.findByTestId('settings-meta');
    expect(
      screen.queryAllByTestId(/^(sort-tester|recheck-panel|encode-rules-panel)$/)
    ).toHaveLength(expected);
    if (expected) expect(screen.getByTestId(testid)).toBeInTheDocument();
    expect(screen.queryByTestId('encode-rules-panel') !== null).toBe(key === 'analyzer');
  });

  it.each([
    ['analyzer', ['min_size_mb', 'skip_codecs']],
    ['encoder', ['min_saving_percent']],
    ['sorter', ['remux_to_mp4']]
  ])('encode_fields_are_in_generated_form_%s', async (key, labels) => {
    pageState.key = key;
    render(KeyPage);
    await screen.findByTestId('settings-meta');
    for (const l of labels) expect(screen.getAllByLabelText(l).length).toBeGreaterThan(0);
  });
});
