import { render, screen } from '@testing-library/svelte';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';

vi.mock('$app/navigation', () => ({ goto: vi.fn() }));
vi.mock('$app/state', () => ({ page: { url: new URL('http://localhost/login') } }));
vi.mock('$lib/session.svelte', async () => {
  const { ApiError } = await import('$lib/api/errors');
  const { safeNext } = await import('$lib/session-events');
  return {
    safeNext,
    login: vi
      .fn()
      .mockRejectedValue(
        new ApiError(401, { type: 'about:blank', title: 'Unauthorized', status: 401 })
      )
  };
});

import Login from './+page.svelte';

describe('login page', () => {
  it('shows_error_for_wrong_password', async () => {
    const user = userEvent.setup();
    render(Login);
    await user.type(screen.getByLabelText(/Benutzer/), 'admin');
    await user.type(screen.getByLabelText(/Passwort/), 'falsch');
    await user.click(screen.getByRole('button', { name: 'Anmelden' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('Benutzername oder Passwort falsch');
  });
});
