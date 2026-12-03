// Nachrichtenformat des Live-Streams, siehe docs/api/websocket.md.
import type {
  EncodeProgress,
  EncodeStatus,
  EventEnvelope,
  LogEntry,
  ServiceInstance
} from '../api/types';

export type Channel = 'events' | 'heartbeats' | 'progress' | 'logs';

/** Mindestschwere im Kanal `logs` (klein geschrieben, wie `GET /logs?level=`). */
export type LogLevelFilter = 'error' | 'warn' | 'info' | 'debug' | 'trace';

export interface Filter {
  event_types?: string[];
  video_ids?: number[];
  correlation_ids?: string[];
  services?: string[];
  /** Nur Kanal `logs`: genau `<service>@<host>`. */
  instance?: string;
  /** Nur Kanal `logs`: Mindestschwere. */
  level?: LogLevelFilter;
  /** Nur Kanal `logs`: Freitext in Nachricht und Feldern. */
  q?: string;
}

export interface Subscription {
  id: string;
  channels: Channel[];
  filter?: Filter;
  /** ULID des zuletzt gesehenen Events (Replay, nur Kanal `events`). */
  since?: string;
}

export type ClientMessage =
  | ({ type: 'subscribe' } & Subscription)
  | { type: 'unsubscribe'; id: string }
  | { type: 'ping'; nonce?: string };

export type ErrorCode =
  'invalid_message' | 'invalid_filter' | 'replay_truncated' | 'slow_consumer' | 'session_expired';

export type ServerMessage =
  | { type: 'hello'; server_time: string; api_version: string; last_event_id?: string | null }
  | { type: 'subscribed'; id: string; channels: Channel[] }
  | {
      type: 'event';
      subscription: string;
      replay?: boolean;
      event: EventEnvelope;
      video?: {
        id: number;
        status: string;
        status_changed?: boolean;
        encode_status?: EncodeStatus;
        encode_status_changed?: boolean;
      };
    }
  | { type: 'heartbeat'; subscription: string; instance: ServiceInstance }
  | { type: 'progress'; subscription: string; event_type: string; progress: EncodeProgress }
  | { type: 'log'; subscription: string; log: LogEntry }
  | { type: 'logs_dropped'; subscription: string; count: number }
  | { type: 'error'; code: ErrorCode | (string & {}); message: string; ref?: string }
  | { type: 'pong'; nonce?: string };

/** Nachrichten, die an Abo-Handler weitergereicht werden. */
export type DeliveredMessage = Extract<
  ServerMessage,
  { type: 'event' | 'heartbeat' | 'progress' | 'log' | 'logs_dropped' | 'error' }
>;

export type LiveStatus = 'connecting' | 'open' | 'reconnecting' | 'closed' | 'unauthorized';
