import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { backoffDelay, LiveSocket } from './socket.svelte';

class FakeWebSocket {
  static instances: FakeWebSocket[] = [];
  readyState = 0;
  sent: Record<string, unknown>[] = [];
  onopen: (() => void) | null = null;
  onclose: ((ev: { code: number }) => void) | null = null;
  onmessage: ((ev: { data: string }) => void) | null = null;
  onerror: (() => void) | null = null;
  constructor(public url: string) {
    FakeWebSocket.instances.push(this);
  }
  send(data: string) {
    this.sent.push(JSON.parse(data));
  }
  close() {
    this.readyState = 3;
  }
  // Test-Helfer
  open() {
    this.readyState = 1;
    this.onopen?.();
  }
  serverClose(code = 1006) {
    this.readyState = 3;
    this.onclose?.({ code });
  }
  receive(msg: object) {
    this.onmessage?.({ data: JSON.stringify(msg) });
  }
}

const ID_A = '01JD7X3K9V5T2M8Q4R6W0YBNCA';
const ID_B = '01JD7X3K9V5T2M8Q4R6W0YBNCB';
const eventMsg = (id: string, subscription = 'sub-1') => ({
  type: 'event',
  subscription,
  event: {
    id,
    type: 'video.hashed',
    version: 1,
    source: 'x@y',
    time: '2026-01-01T00:00:00Z',
    data: {}
  }
});

function make() {
  const onUnauthorized = vi.fn();
  const sock = new LiveSocket({
    url: 'ws://test/api/v1/ws',
    WebSocketImpl: FakeWebSocket as unknown as typeof WebSocket,
    backoff: { initialMs: 1000, maxMs: 8000 },
    random: () => 0.5, // Jitter = 0
    onUnauthorized
  });
  return { sock, onUnauthorized };
}
const last = () => FakeWebSocket.instances[FakeWebSocket.instances.length - 1]!;

beforeEach(() => {
  FakeWebSocket.instances = [];
  vi.useFakeTimers();
});
afterEach(() => vi.useRealTimers());

describe('LiveSocket', () => {
  it('resubscribes_after_reconnect', () => {
    const { sock } = make();
    sock.subscribe({ id: 'sub-1', channels: ['heartbeats'] }, () => {});
    sock.connect();
    last().open();
    expect(last().sent).toEqual([{ type: 'subscribe', id: 'sub-1', channels: ['heartbeats'] }]);
    last().serverClose();
    expect(sock.status).toBe('reconnecting');
    vi.advanceTimersByTime(1000);
    expect(FakeWebSocket.instances).toHaveLength(2);
    last().open();
    expect(sock.status).toBe('open');
    expect(last().sent).toEqual([{ type: 'subscribe', id: 'sub-1', channels: ['heartbeats'] }]);
  });

  it('sends_since_last_event_id_on_reconnect', () => {
    const { sock } = make();
    sock.subscribe({ id: 'sub-1', channels: ['events', 'progress'] }, () => {});
    sock.subscribe({ id: 'sub-2', channels: ['heartbeats'] }, () => {});
    sock.connect();
    last().open();
    last().receive(eventMsg(ID_A));
    expect(sock.lastEventId).toBe(ID_A);
    last().serverClose();
    vi.advanceTimersByTime(1000);
    last().open();
    const subs = last().sent.filter((m) => m.type === 'subscribe');
    expect(subs.find((m) => m.id === 'sub-1')?.since).toBe(ID_A);
    expect(subs.find((m) => m.id === 'sub-2')).not.toHaveProperty('since');
  });

  it('routes_log_messages_to_their_subscription_only', () => {
    const { sock } = make();
    const a = vi.fn();
    const b = vi.fn();
    sock.subscribe({ id: 'logs', channels: ['logs'] }, a);
    sock.subscribe({ id: 'other', channels: ['logs'] }, b);
    sock.connect();
    last().open();
    last().receive({ type: 'logs_dropped', subscription: 'logs', count: 7 });
    last().receive({ type: 'log', subscription: 'other', log: { id: 1 } });
    expect(a).toHaveBeenCalledTimes(1);
    expect(a.mock.calls[0]![0]).toMatchObject({ type: 'logs_dropped', count: 7 });
    expect(b).toHaveBeenCalledTimes(1);
    expect(b.mock.calls[0]![0]).toMatchObject({ type: 'log' });
    expect(sock.lastEventId).toBeNull();
  });

  it('drops_duplicate_event_ids', () => {
    const { sock } = make();
    const handler = vi.fn();
    sock.subscribe({ id: 'sub-1', channels: ['events'] }, handler);
    sock.connect();
    last().open();
    last().receive(eventMsg(ID_A));
    last().receive(eventMsg(ID_A));
    last().receive(eventMsg(ID_B));
    expect(handler).toHaveBeenCalledTimes(2);
  });

  it('backoff_grows_and_caps_at_max', () => {
    const b = { initialMs: 1000, maxMs: 8000 };
    const delays = [0, 1, 2, 3, 4, 5].map((n) => backoffDelay(n, b, () => 0.5));
    expect(delays).toEqual([1000, 2000, 4000, 8000, 8000, 8000]);
    expect(backoffDelay(0, b, () => 0)).toBe(800);
    expect(backoffDelay(0, b, () => 0.999)).toBeLessThanOrEqual(1200);

    const { sock } = make();
    sock.connect();
    for (const expected of [1000, 2000, 4000]) {
      const count = FakeWebSocket.instances.length;
      last().serverClose();
      vi.advanceTimersByTime(expected - 1);
      expect(FakeWebSocket.instances).toHaveLength(count);
      vi.advanceTimersByTime(1);
      expect(FakeWebSocket.instances).toHaveLength(count + 1);
    }
  });

  it('no_reconnect_after_4401_and_status_unauthorized', () => {
    const { sock, onUnauthorized } = make();
    sock.connect();
    last().open();
    last().serverClose(4401);
    vi.advanceTimersByTime(60_000);
    expect(FakeWebSocket.instances).toHaveLength(1);
    expect(sock.status).toBe('unauthorized');
    expect(onUnauthorized).toHaveBeenCalledOnce();
  });

  it('session_expired_error_stops_reconnect', () => {
    const { sock, onUnauthorized } = make();
    sock.connect();
    last().open();
    last().receive({ type: 'error', code: 'session_expired', message: 'abgelaufen' });
    last().serverClose(4401);
    vi.advanceTimersByTime(60_000);
    expect(FakeWebSocket.instances).toHaveLength(1);
    expect(sock.status).toBe('unauthorized');
    expect(onUnauthorized).toHaveBeenCalledOnce();
  });

  it('unsubscribe_sends_message_and_stops_delivery', () => {
    const { sock } = make();
    const handler = vi.fn();
    sock.connect();
    last().open();
    const off = sock.subscribe({ id: 'sub-1', channels: ['events'] }, handler);
    off();
    expect(last().sent.at(-1)).toEqual({ type: 'unsubscribe', id: 'sub-1' });
    last().receive(eventMsg(ID_A));
    expect(handler).not.toHaveBeenCalled();
  });

  it('routes_messages_to_handler_by_subscription_id', () => {
    const { sock } = make();
    const h1 = vi.fn();
    const h2 = vi.fn();
    sock.subscribe({ id: 'sub-1', channels: ['events'] }, h1);
    sock.subscribe({ id: 'sub-2', channels: ['events'] }, h2);
    sock.connect();
    last().open();
    last().receive(eventMsg(ID_A, 'sub-2'));
    expect(h1).not.toHaveBeenCalled();
    expect(h2).toHaveBeenCalledOnce();
  });

  it('passes_replay_truncated_to_handler_and_pings_every_25s', () => {
    const { sock } = make();
    const handler = vi.fn();
    sock.subscribe({ id: 'sub-1', channels: ['events'] }, handler);
    sock.connect();
    last().open();
    last().receive({ type: 'error', code: 'replay_truncated', message: 'x', ref: 'sub-1' });
    expect(handler).toHaveBeenCalledWith(expect.objectContaining({ code: 'replay_truncated' }));
    vi.advanceTimersByTime(25_000);
    expect(last().sent.filter((m) => m.type === 'ping')).toHaveLength(1);
  });
});
