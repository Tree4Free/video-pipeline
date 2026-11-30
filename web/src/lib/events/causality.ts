import type { EventEnvelope } from '#lib/api';

export interface CausalNode {
  event: EventEnvelope;
  /** 0 for roots (no cause in the list). */
  depth: number;
  children: CausalNode[];
}

/** Chronological, ties broken by id (ULID). */
export function byTime(a: EventEnvelope, b: EventEnvelope): number {
  return Date.parse(a.time) - Date.parse(b.time) || (a.id < b.id ? -1 : a.id > b.id ? 1 : 0);
}

/**
 * Builds the cause→effect forest via `causation_id` → `id`.
 * Events whose cause is not in the list (or that point at themselves) become roots.
 * Cycles (should never occur) are broken at their earliest event. Duplicate ids: first wins.
 */
export function buildTree(events: EventEnvelope[]): CausalNode[] {
  const sorted = [...events].sort(byTime);
  const nodes = new Map<string, CausalNode>();
  for (const event of sorted) {
    if (!nodes.has(event.id)) nodes.set(event.id, { event, depth: 0, children: [] });
  }
  const roots: CausalNode[] = [];
  const attached = new Set<string>();
  const attach = (node: CausalNode, parent: CausalNode | null) => {
    attached.add(node.event.id);
    if (parent) parent.children.push(node);
    else roots.push(node);
  };
  const isRoot = (n: CausalNode) => {
    const c = n.event.causation_id;
    return !c || c === n.event.id || !nodes.has(c);
  };
  const walk = (node: CausalNode, depth: number) => {
    node.depth = depth;
    for (const child of childrenOf.get(node.event.id) ?? []) {
      if (attached.has(child.event.id)) continue;
      attach(child, node);
      walk(child, depth + 1);
    }
  };
  const childrenOf = new Map<string, CausalNode[]>();
  for (const n of nodes.values()) {
    if (isRoot(n)) continue;
    const key = n.event.causation_id!;
    childrenOf.set(key, [...(childrenOf.get(key) ?? []), n]);
  }
  for (const n of nodes.values()) {
    if (isRoot(n)) {
      attach(n, null);
      walk(n, 0);
    }
  }
  // Whatever is still unattached sits in a cycle: break it at the earliest event.
  for (const n of nodes.values()) {
    if (!attached.has(n.event.id)) {
      attach(n, null);
      walk(n, 0);
    }
  }
  return roots.sort((a, b) => byTime(a.event, b.event));
}

/** Depth-first order: every cause is directly followed by its effects. */
export function flatten(roots: CausalNode[]): CausalNode[] {
  const out: CausalNode[] = [];
  const visit = (n: CausalNode) => {
    out.push(n);
    n.children.forEach(visit);
  };
  roots.forEach(visit);
  return out;
}

/** Ids of all causes of `id` (transitively), without `id` itself. */
export function ancestors(events: EventEnvelope[], id: string): Set<string> {
  const byId = new Map(events.map((e) => [e.id, e]));
  const out = new Set<string>();
  let cur = byId.get(id)?.causation_id;
  while (cur && cur !== id && !out.has(cur) && byId.has(cur)) {
    out.add(cur);
    cur = byId.get(cur)?.causation_id;
  }
  return out;
}

/** Ids of all effects of `id` (transitively), without `id` itself. */
export function descendants(events: EventEnvelope[], id: string): Set<string> {
  const out = new Set<string>();
  const queue = [id];
  while (queue.length) {
    const cur = queue.pop()!;
    for (const e of events) {
      if (e.causation_id === cur && e.id !== id && !out.has(e.id)) {
        out.add(e.id);
        queue.push(e.id);
      }
    }
  }
  return out;
}

/** Short `k=v` summary of the scalar payload fields, e.g. for a timeline row. */
export function summarizeData(data: Record<string, unknown>, max = 3): string {
  const parts: string[] = [];
  for (const [k, v] of Object.entries(data)) {
    if (k === 'video_id') continue;
    if (v === null || ['string', 'number', 'boolean'].includes(typeof v)) {
      parts.push(`${k}=${String(v)}`);
      if (parts.length >= max) break;
    }
  }
  return parts.join(' · ');
}
