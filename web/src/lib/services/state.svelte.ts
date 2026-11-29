import { SvelteSet } from 'svelte/reactivity';
import { api, idempotencyHeaders, unwrap } from '$lib/api';
import type { ServiceInstance } from '$lib/api';

export function sortInstances(list: ServiceInstance[]): ServiceInstance[] {
  return [...list].sort(
    (a, b) => a.service.localeCompare(b.service) || a.instance.localeCompare(b.instance)
  );
}

/** Replaces the entry with the same `instance`, or adds it. Result is sorted. */
export function upsertInstance(list: ServiceInstance[], i: ServiceInstance): ServiceInstance[] {
  const rest = list.filter((x) => x.instance !== i.instance);
  return sortInstances([...rest, i]);
}

export class ServicesState {
  items: ServiceInstance[] = $state([]);
  loaded = $state(false);
  error: string | null = $state(null);
  /** Instances with an accepted pause/resume command awaiting the next heartbeat. */
  pending = new SvelteSet<string>();

  async load(): Promise<void> {
    try {
      const res = unwrap(await api.GET('/services'));
      this.items = sortInstances(res.items);
      this.error = null;
    } catch (e) {
      this.error = e instanceof Error ? e.message : String(e);
    } finally {
      this.loaded = true;
    }
  }

  /** Also covers the single `status: "offline"` message of the server. */
  applyHeartbeat(i: ServiceInstance): void {
    const prev = this.items.find((x) => x.instance === i.instance);
    if (prev && prev.paused !== i.paused) this.pending.delete(i.instance);
    this.items = upsertInstance(this.items, i);
  }

  pause(instance: string): Promise<void> {
    return this.#command(instance, 'pause');
  }

  resume(instance: string): Promise<void> {
    return this.#command(instance, 'resume');
  }

  async #command(instance: string, action: 'pause' | 'resume'): Promise<void> {
    this.error = null;
    try {
      const path =
        action === 'pause' ? '/services/{instance}/pause' : '/services/{instance}/resume';
      unwrap(
        await api.POST(path, { params: { path: { instance } }, headers: idempotencyHeaders() })
      );
      this.pending.add(instance);
    } catch (e) {
      this.error = e instanceof Error ? e.message : String(e);
    }
  }
}
