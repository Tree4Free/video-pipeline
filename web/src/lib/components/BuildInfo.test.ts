import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { render, screen, waitFor } from '@testing-library/svelte';
import { http, HttpResponse } from 'msw';
import { server } from '../../mocks/node';
import { makeBuildInfo } from '#lib/build-info';
import { resetBackendInfo } from '#lib/backend-info';
import BuildInfo from './BuildInfo.svelte';

vi.mock('$app/navigation', () => ({ goto: vi.fn() }));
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

const health = (commit: string) =>
  http.get('*/api/v1/health', () => HttpResponse.json({ status: 'ok', version: '0.1.0', commit }));

describe('BuildInfo', () => {
  beforeEach(() => {
    resetBackendInfo();
    server.listen({ onUnhandledRequest: 'error' });
  });
  afterEach(() => {
    server.resetHandlers();
    server.close();
  });

  it('shows_ui_and_backend_commit_linked_to_github', async () => {
    server.use(health('abc123def456'));
    render(BuildInfo, { info: makeBuildInfo('abc123def456') });
    const links = await screen.findAllByRole('link');
    await waitFor(() => expect(screen.getAllByRole('link')).toHaveLength(2));
    expect(links[0]).toHaveAttribute(
      'href',
      'https://github.com/Tree4Free/video-pipeline/commit/abc123def456'
    );
    expect(links[0]).toHaveAttribute('rel', 'noopener');
    expect(screen.getByText(/^Backend/)).toBeInTheDocument();
    expect(screen.queryByRole('img')).toBeNull();
  });

  it('warns_when_ui_and_backend_differ', async () => {
    server.use(health('111111111111'));
    render(BuildInfo, { info: makeBuildInfo('abc123def456') });
    expect(
      await screen.findByRole('img', { name: /unterschiedlichen Builds/ })
    ).toBeInTheDocument();
  });

  it('marks_dirty_builds', () => {
    server.use(health('abc123def456'));
    render(BuildInfo, { info: makeBuildInfo('abc123def456', true) });
    expect(screen.getByText('abc123def456-dirty')).toBeInTheDocument();
  });

  it('unknown_commit_has_no_link_and_no_warning', async () => {
    server.use(health('abc123def456-dirty'));
    render(BuildInfo, { info: makeBuildInfo('unknown') });
    expect(screen.getByText('unknown')).toBeInTheDocument();
    await screen.findByText('abc123def456-dirty');
    expect(screen.getAllByRole('link')).toHaveLength(1);
    expect(screen.queryByRole('img')).toBeNull();
  });

  it('health_failure_shows_only_ui_commit', async () => {
    server.use(http.get('*/api/v1/health', () => HttpResponse.error()));
    render(BuildInfo, { info: makeBuildInfo('abc123def456') });
    await new Promise((r) => setTimeout(r, 20));
    expect(screen.queryByText(/^Backend/)).toBeNull();
    expect(screen.getByText('abc123def456')).toBeInTheDocument();
  });
});
