import type { Schemas } from '../api/types';
import analyzerSchema from '../../../../schemas/config/analyzer.schema.json';
import catalogSchema from '../../../../schemas/config/catalog.schema.json';
import encoderSchema from '../../../../schemas/config/encoder.schema.json';
import hashServiceSchema from '../../../../schemas/config/hash-service.schema.json';
import sorterSchema from '../../../../schemas/config/sorter.schema.json';
import analyzerDefaults from '../../../../schemas/examples/config/analyzer.json';
import catalogDefaults from '../../../../schemas/examples/config/catalog.json';
import encoderDefaults from '../../../../schemas/examples/config/encoder.json';
import hashServiceDefaults from '../../../../schemas/examples/config/hash-service.json';
import sorterDefaults from '../../../../schemas/examples/config/sorter.json';

export type ConfigKey = Schemas['ConfigKey'];
export type JsonValue = unknown;
export type JsonObject = Record<string, unknown>;

/** Minimal JSON Schema view used by the form generator. */
export interface JsonSchema {
  $ref?: string;
  $defs?: Record<string, JsonSchema>;
  title?: string;
  description?: string;
  type?: string | string[];
  properties?: Record<string, JsonSchema>;
  additionalProperties?: boolean | JsonSchema;
  items?: JsonSchema;
  enum?: unknown[];
  const?: unknown;
  default?: unknown;
  minimum?: number;
  maximum?: number;
  exclusiveMinimum?: number;
  exclusiveMaximum?: number;
  multipleOf?: number;
  minLength?: number;
  maxLength?: number;
  pattern?: string;
  oneOf?: JsonSchema[];
  anyOf?: JsonSchema[];
  allOf?: JsonSchema[];
  [k: string]: unknown;
}

export interface ConfigDef {
  key: ConfigKey;
  /** German label of the service. */
  title: string;
  schema: JsonSchema;
  /** Defaults, as in `ServiceConfig::DEFAULTS` of `vp_common::config`. */
  defaults: JsonObject;
}

export const CONFIG_DEFS: ConfigDef[] = [
  { key: 'analyzer', title: 'Analyzer', schema: analyzerSchema, defaults: analyzerDefaults },
  {
    key: 'hash-service',
    title: 'Hash-Service',
    schema: hashServiceSchema,
    defaults: hashServiceDefaults
  },
  { key: 'encoder', title: 'Encoder', schema: encoderSchema, defaults: encoderDefaults },
  { key: 'sorter', title: 'Sorter', schema: sorterSchema, defaults: sorterDefaults },
  { key: 'catalog', title: 'Catalog', schema: catalogSchema, defaults: catalogDefaults }
] as ConfigDef[];

export const CONFIG_KEYS: ConfigKey[] = CONFIG_DEFS.map((d) => d.key);

export function configDef(key: string): ConfigDef | undefined {
  return CONFIG_DEFS.find((d) => d.key === key);
}

/** Resolve a local `#/...` reference against the root schema. */
export function resolveRef(root: JsonSchema, schema: JsonSchema): JsonSchema {
  let cur = schema;
  for (let i = 0; i < 10 && cur.$ref; i++) {
    const path = cur.$ref;
    if (!path.startsWith('#/')) return cur;
    let node: unknown = root;
    for (const part of path.slice(2).split('/')) {
      node = (node as Record<string, unknown> | undefined)?.[
        part.replace(/~1/g, '/').replace(/~0/g, '~')
      ];
    }
    if (!node || typeof node !== 'object') return cur;
    const rest = { ...cur };
    delete rest.$ref;
    cur = { ...(node as JsonSchema), ...rest };
  }
  return cur;
}
