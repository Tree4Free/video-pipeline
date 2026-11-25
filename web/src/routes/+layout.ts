import { redirect } from '@sveltejs/kit';
import { loadSession } from '$lib/session.svelte';
import type { LayoutLoad } from './$types';

// Reine SPA: statischer Export, Auslieferung durch den Catalog.
export const ssr = false;
export const prerender = false;

export const load: LayoutLoad = async ({ url }) => {
  const user = await loadSession();
  if (!user && url.pathname !== '/login') {
    const next = url.pathname + url.search;
    redirect(307, next === '/' ? '/login' : `/login?next=${encodeURIComponent(next)}`);
  }
  return {};
};
