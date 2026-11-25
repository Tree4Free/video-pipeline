import type { components } from './schema';

export type Schemas = components['schemas'];
export type SessionInfo = Schemas['SessionInfo'];
export type EventEnvelope = Schemas['EventEnvelope'];
export type ServiceInstance = Schemas['ServiceInstance'];
export type EncodeProgress = Schemas['EncodeProgress'];
export type Problem = Schemas['Problem'];
export type CommandAccepted = Schemas['CommandAccepted'];
