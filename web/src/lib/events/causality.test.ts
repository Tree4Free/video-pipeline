import { describe, expect, it } from 'vitest';
import type { EventEnvelope } from '#lib/api';
import { ancestors, buildTree, descendants, flatten, summarizeData } from './causality';

let t = 0;
const ev = (id: string, cause: string | null, time?: string): EventEnvelope => ({
  id,
  type: `t.${id}`,
  version: 1,
  source: 's@h',
  time: time ?? new Date(Date.UTC(2026, 0, 1, 0, 0, t++)).toISOString(),
  causation_id: cause,
  data: {} as never
});
const order = (events: EventEnvelope[]) =>
  flatten(buildTree(events)).map((n) => `${n.event.id}:${n.depth}`);

describe('causality', () => {
  it('linear_chain_has_increasing_depth', () => {
    expect(order([ev('A', null), ev('B', 'A'), ev('C', 'B')])).toEqual(['A:0', 'B:1', 'C:2']);
  });

  it('branch_children_follow_their_cause', () => {
    const events = [ev('A', null), ev('B', 'A'), ev('C', 'A'), ev('D', 'B')];
    expect(order(events)).toEqual(['A:0', 'B:1', 'D:2', 'C:1']);
  });

  it('missing_cause_becomes_root', () => {
    expect(order([ev('A', null), ev('B', 'GONE')])).toEqual(['A:0', 'B:0']);
  });

  it('cycle_is_broken_at_earliest_event', () => {
    expect(order([ev('A', 'B'), ev('B', 'A')])).toEqual(['A:0', 'B:1']);
    expect(order([ev('S', 'S')])).toEqual(['S:0']);
  });

  it('ties_on_time_are_ordered_by_id', () => {
    const same = '2026-01-01T00:00:00Z';
    expect(order([ev('B', null, same), ev('A', null, same)])).toEqual(['A:0', 'B:0']);
  });

  it('ancestors_and_descendants', () => {
    const events = [ev('A', null), ev('B', 'A'), ev('C', 'B'), ev('D', 'A'), ev('X', null)];
    expect([...ancestors(events, 'C')].sort()).toEqual(['A', 'B']);
    expect([...descendants(events, 'A')].sort()).toEqual(['B', 'C', 'D']);
    expect(ancestors(events, 'X').size).toBe(0);
    expect(descendants([ev('A', 'B'), ev('B', 'A')], 'A').has('A')).toBe(false);
    expect(ancestors([ev('A', 'B'), ev('B', 'A')], 'A').size).toBe(1);
  });

  it('summarizes_scalar_payload_fields', () => {
    expect(summarizeData({ video_id: 1, profile: 'p', n: 2, nested: {}, ok: true, x: 'y' })).toBe(
      'profile=p · n=2 · ok=true'
    );
  });
});
