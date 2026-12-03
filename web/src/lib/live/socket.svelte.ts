import type {
  Channel,
  ClientMessage,
  DeliveredMessage,
  LiveStatus,
  ServerMessage,
  Subscription
} from './types';

export interface Backoff {
  initialMs: number;
  maxMs: number;
}

export interface LiveSocketOptions {
  url?: string;
  WebSocketImpl?: typeof WebSocket;
  backoff?: Backoff;
  /** Liefert Werte in [0, 1); für Tests austauschbar. */
  random?: () => number;
  /** Wird aufgerufen, wenn die Sitzung abgelaufen ist (Close-Code 4401 / `session_expired`). */
  onUnauthorized?: () => void;
}

const DEFAULT_BACKOFF: Backoff = { initialMs: 1000, maxMs: 30_000 };
const PING_INTERVAL_MS = 25_000;
const SEEN_LIMIT = 5000;

/** Verzögerung vor Reconnect-Versuch `attempt` (0-basiert): Faktor 2, gedeckelt, ±20 % Jitter. */
export function backoffDelay(attempt: number, backoff: Backoff, random: () => number): number {
  const base = Math.min(backoff.maxMs, backoff.initialMs * 2 ** attempt);
  return Math.round(base * (0.8 + random() * 0.4));
}

function defaultUrl(): string {
  const proto = location.protocol === 'https:' ? 'wss' : 'ws';
  return `${proto}://${location.host}/api/v1/ws`;
}

type Handler = (msg: DeliveredMessage) => void;

export class LiveSocket {
  status: LiveStatus = $state('closed');
  lastEventId: string | null = $state(null);

  readonly #opts: LiveSocketOptions;
  readonly #backoff: Backoff;
  readonly #random: () => number;
  // Interne Verwaltung, nicht reaktiv
  /* eslint-disable svelte/prefer-svelte-reactivity */
  readonly #subs = new Map<string, { sub: Subscription; handler: Handler }>();
  readonly #seen = new Set<string>();
  /* eslint-enable svelte/prefer-svelte-reactivity */
  readonly #seenOrder: string[] = [];
  #ws: WebSocket | null = null;
  #attempt = 0;
  #everOpened = false;
  #stopped = true;
  #reconnectTimer: ReturnType<typeof setTimeout> | undefined;
  #pingTimer: ReturnType<typeof setInterval> | undefined;

  constructor(opts: LiveSocketOptions = {}) {
    this.#opts = opts;
    this.#backoff = opts.backoff ?? DEFAULT_BACKOFF;
    this.#random = opts.random ?? Math.random;
  }

  connect(): void {
    if (this.#ws) return;
    this.#stopped = false;
    clearTimeout(this.#reconnectTimer);
    this.status = this.#attempt > 0 || this.#everOpened ? 'reconnecting' : 'connecting';
    const Impl = this.#opts.WebSocketImpl ?? WebSocket;
    const ws = new Impl(this.#opts.url ?? defaultUrl());
    this.#ws = ws;
    ws.onopen = () => this.#onOpen(ws);
    ws.onmessage = (ev) => this.#onMessage(ev.data);
    ws.onclose = (ev) => this.#onClose(ws, ev.code);
    ws.onerror = () => {
      /* onclose folgt immer */
    };
  }

  close(): void {
    this.#stopped = true;
    clearTimeout(this.#reconnectTimer);
    clearInterval(this.#pingTimer);
    const ws = this.#ws;
    this.#ws = null;
    if (ws) {
      ws.onclose = null;
      ws.close(1000);
    }
    this.status = 'closed';
  }

  subscribe(sub: Subscription, handler: Handler): () => void {
    this.#subs.set(sub.id, { sub, handler });
    this.#send({ type: 'subscribe', ...sub });
    return () => {
      if (this.#subs.get(sub.id)?.handler !== handler) return;
      this.#subs.delete(sub.id);
      this.#send({ type: 'unsubscribe', id: sub.id });
    };
  }

  #send(msg: ClientMessage): void {
    if (this.#ws && this.#ws.readyState === 1) this.#ws.send(JSON.stringify(msg));
  }

  #onOpen(ws: WebSocket): void {
    if (ws !== this.#ws) return;
    const reconnect = this.#everOpened;
    this.#everOpened = true;
    this.#attempt = 0;
    this.status = 'open';
    for (const { sub } of this.#subs.values()) {
      const wantsEvents = sub.channels.includes('events' as Channel);
      const since = wantsEvents ? ((reconnect ? this.lastEventId : null) ?? sub.since) : undefined;
      const { since: _drop, ...rest } = sub;
      void _drop;
      this.#send({ type: 'subscribe', ...rest, ...(since ? { since } : {}) });
    }
    clearInterval(this.#pingTimer);
    this.#pingTimer = setInterval(() => this.#send({ type: 'ping' }), PING_INTERVAL_MS);
  }

  #onMessage(data: unknown): void {
    let msg: ServerMessage;
    try {
      msg = JSON.parse(String(data)) as ServerMessage;
    } catch {
      return;
    }
    switch (msg.type) {
      case 'hello':
        this.lastEventId ??= msg.last_event_id ?? null;
        return;
      case 'event': {
        if (this.#isDuplicate(msg.event.id)) return;
        if (!this.lastEventId || msg.event.id > this.lastEventId) this.lastEventId = msg.event.id;
        this.#subs.get(msg.subscription)?.handler(msg);
        return;
      }
      // `log` ids are numbers, not replay cursors: no dedup / lastEventId handling.
      case 'heartbeat':
      case 'progress':
      case 'log':
      case 'logs_dropped':
        this.#subs.get(msg.subscription)?.handler(msg);
        return;
      case 'error':
        if (msg.code === 'session_expired') {
          this.#expire();
          return;
        }
        if (msg.ref) this.#subs.get(msg.ref)?.handler(msg);
        else for (const { handler } of this.#subs.values()) handler(msg);
        return;
      default:
        return;
    }
  }

  #isDuplicate(id: string): boolean {
    if (this.#seen.has(id)) return true;
    this.#seen.add(id);
    this.#seenOrder.push(id);
    if (this.#seenOrder.length > SEEN_LIMIT) this.#seen.delete(this.#seenOrder.shift()!);
    return false;
  }

  #expire(): void {
    this.#stopped = true;
    clearTimeout(this.#reconnectTimer);
    clearInterval(this.#pingTimer);
    this.status = 'unauthorized';
    const ws = this.#ws;
    this.#ws = null;
    if (ws) {
      ws.onclose = null;
      ws.close(1000);
    }
    this.#opts.onUnauthorized?.();
  }

  #onClose(ws: WebSocket, code: number): void {
    if (ws !== this.#ws) return;
    this.#ws = null;
    clearInterval(this.#pingTimer);
    if (code === 4401) {
      this.#expire();
      return;
    }
    if (this.#stopped) return;
    this.status = 'reconnecting';
    const delay = backoffDelay(this.#attempt, this.#backoff, this.#random);
    this.#attempt += 1;
    this.#reconnectTimer = setTimeout(() => this.connect(), delay);
  }
}
