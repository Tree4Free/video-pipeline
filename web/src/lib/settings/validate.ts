import Ajv2020, { type ErrorObject, type ValidateFunction } from 'ajv/dist/2020';
import addFormats from 'ajv-formats';
import { mergeDefaults } from './merge';
import { configDef, type ConfigKey, type JsonValue } from './schemas';

export interface Issue {
  /** JSON Pointer to the offending field (`''` = whole value). */
  pointer: string;
  message: string;
}

// `strict: false`: the schemas may contain annotations such as `examples` or `x-*`.
const ajv = new Ajv2020({ allErrors: true, strict: false });
addFormats(ajv);
const compiled = new Map<ConfigKey, ValidateFunction>();

function validator(key: ConfigKey): ValidateFunction {
  let fn = compiled.get(key);
  if (!fn) {
    const def = configDef(key);
    if (!def) throw new Error(`unknown config key: ${key}`);
    fn = ajv.compile(def.schema);
    compiled.set(key, fn);
  }
  return fn;
}

const fmt = (v: unknown) => (typeof v === 'string' ? `„${v}“` : JSON.stringify(v));

/** German message for the common keywords, otherwise the ajv message. */
export function messageFor(e: ErrorObject): string {
  const p = e.params as Record<string, unknown>;
  switch (e.keyword) {
    case 'required':
      return `Pflichtfeld „${String(p.missingProperty)}“ fehlt`;
    case 'minimum':
      return `Muss mindestens ${String(p.limit)} sein`;
    case 'maximum':
      return `Darf höchstens ${String(p.limit)} sein`;
    case 'exclusiveMinimum':
      return `Muss größer als ${String(p.limit)} sein`;
    case 'exclusiveMaximum':
      return `Muss kleiner als ${String(p.limit)} sein`;
    case 'enum':
      return `Muss einer von ${(p.allowedValues as unknown[]).map(fmt).join(', ')} sein`;
    case 'const':
      return `Muss ${fmt(p.allowedValue)} sein`;
    case 'type':
      return `Falscher Typ, erwartet: ${[p.type].flat().join(' oder ')}`;
    case 'pattern':
      return `Entspricht nicht dem Muster ${String(p.pattern)}`;
    case 'minLength':
      return `Muss mindestens ${String(p.limit)} Zeichen lang sein`;
    case 'maxLength':
      return `Darf höchstens ${String(p.limit)} Zeichen lang sein`;
    case 'minItems':
      return `Mindestens ${String(p.limit)} Einträge nötig`;
    case 'maxItems':
      return `Höchstens ${String(p.limit)} Einträge erlaubt`;
    case 'uniqueItems':
      return 'Einträge müssen eindeutig sein';
    case 'multipleOf':
      return `Muss ein Vielfaches von ${String(p.multipleOf)} sein`;
    case 'additionalProperties':
      return `Unbekanntes Feld „${String(p.additionalProperty)}“`;
    case 'propertyNames':
      return `Ungültiger Schlüssel „${String(p.propertyName)}“`;
    default:
      return e.message ?? 'Ungültiger Wert';
  }
}

/** Pointer of the field an error belongs to (for `required` / `additionalProperties`: the child). */
function pointerFor(e: ErrorObject): string {
  const p = e.params as Record<string, unknown>;
  const child =
    e.keyword === 'required'
      ? (p.missingProperty as string)
      : e.keyword === 'additionalProperties'
        ? (p.additionalProperty as string)
        : undefined;
  return child === undefined
    ? e.instancePath
    : `${e.instancePath}/${child.replace(/~/g, '~0').replace(/\//g, '~1')}`;
}

/**
 * Validates an override value like the backend does: merged with the defaults of the
 * schema (`vp_common::config::merge_defaults`), then checked against the JSON schema.
 */
export function validateConfig(key: ConfigKey, overrides: JsonValue): Issue[] {
  const def = configDef(key);
  if (!def) return [{ pointer: '', message: `Unbekannter Schlüssel „${key}“` }];
  if (typeof overrides !== 'object' || overrides === null || Array.isArray(overrides)) {
    return [{ pointer: '', message: 'Die Konfiguration muss ein JSON-Objekt sein' }];
  }
  const fn = validator(key);
  const merged = mergeDefaults(def.defaults, overrides);
  if (fn(merged)) return [];
  const seen = new Set<string>();
  const out: Issue[] = [];
  for (const e of fn.errors ?? []) {
    // `oneOf`/`anyOf` produce one extra summary error per branch; keep the actionable ones.
    if (e.keyword === 'oneOf' || e.keyword === 'anyOf') continue;
    const issue = { pointer: pointerFor(e), message: messageFor(e) };
    const id = `${issue.pointer}\u0000${issue.message}`;
    if (!seen.has(id)) {
      seen.add(id);
      out.push(issue);
    }
  }
  return out.length > 0 ? out : [{ pointer: '', message: 'Ungültiger Wert' }];
}
