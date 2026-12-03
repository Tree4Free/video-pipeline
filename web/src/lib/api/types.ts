import type { components } from './schema';

export type Schemas = components['schemas'];
export type SessionInfo = Schemas['SessionInfo'];
export type EventEnvelope = Schemas['EventEnvelope'];
export type ServiceInstance = Schemas['ServiceInstance'];
export type EncodeProgress = Schemas['EncodeProgress'];
export type LogEntry = Schemas['LogEntry'];
export type LogLevel = Schemas['LogLevel'];
export type Problem = Schemas['Problem'];
export type CommandAccepted = Schemas['CommandAccepted'];
export type EncodeStatus = Schemas['EncodeStatus'];
export type EncodeSelectionRequest = Schemas['EncodeSelectionRequest'];
export type EncodeSelectionResult = Schemas['EncodeSelectionResult'];
export type EncodeSelectionFilter = Schemas['EncodeSelectionFilter'];
