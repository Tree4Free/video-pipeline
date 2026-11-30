import { joinPointer } from '../merge';
import { resolveRef, type JsonObject, type JsonSchema } from '../schemas';
import type { Issue } from '../validate';

export type WidgetKind =
  'object' | 'boolean' | 'number' | 'integer' | 'select' | 'text' | 'list' | 'json';

const SCALARS = new Set(['string', 'number', 'integer']);

/** Types without `null`; `nullable` tells whether `null` is allowed. */
export function typesOf(schema: JsonSchema): { types: string[]; nullable: boolean } {
  const all = schema.type === undefined ? [] : [schema.type].flat();
  return { types: all.filter((t) => t !== 'null'), nullable: all.includes('null') };
}

/** Picks the widget for a schema node; anything not representable falls back to `json`. */
export function widgetKind(root: JsonSchema, raw: JsonSchema): WidgetKind {
  const schema = resolveRef(root, raw);
  if (schema.oneOf || schema.anyOf || schema.allOf) return 'json';
  const { types } = typesOf(schema);
  if (types.length !== 1) return 'json';
  switch (types[0]) {
    case 'boolean':
      return 'boolean';
    case 'integer':
    case 'number':
      return types[0];
    case 'string':
      return schema.enum ? 'select' : 'text';
    case 'array': {
      if (!schema.items) return 'json';
      const item = resolveRef(root, schema.items);
      const it = typesOf(item);
      const scalar =
        !item.oneOf &&
        !item.anyOf &&
        !item.enum &&
        it.types.length === 1 &&
        SCALARS.has(it.types[0] ?? '') &&
        !it.nullable;
      return scalar ? 'list' : 'json';
    }
    case 'object':
      return schema.properties && schema.additionalProperties === false ? 'object' : 'json';
    default:
      return 'json';
  }
}

/**
 * Pointers a field is rendered for; `jsonRoots` are pointers whose whole subtree is covered
 * by one JSON editor. Used to find validation errors without a matching field.
 */
export function collectFields(
  root: JsonSchema,
  schema: JsonSchema = root,
  pointer = ''
): { fields: Set<string>; jsonRoots: Set<string> } {
  const fields = new Set<string>();
  const jsonRoots = new Set<string>();
  const walk = (s: JsonSchema, p: string) => {
    const resolved = resolveRef(root, s);
    const kind = widgetKind(root, resolved);
    fields.add(p);
    if (kind === 'json') jsonRoots.add(p);
    if (kind === 'object') {
      for (const [k, child] of Object.entries(resolved.properties ?? {})) {
        walk(child, joinPointer(p, k));
      }
    }
  };
  walk(schema, pointer);
  return { fields, jsonRoots };
}

/** Issues that no rendered field would show. */
export function unclaimedIssues(
  issues: Issue[],
  cover: { fields: Set<string>; jsonRoots: Set<string> }
): Issue[] {
  return issues.filter((i) => {
    if (i.pointer !== '' && cover.fields.has(i.pointer)) return false;
    for (const r of cover.jsonRoots) {
      if (r !== '' && i.pointer.startsWith(`${r}/`)) return false;
    }
    return true;
  });
}

export interface FormCtx {
  root: JsonSchema;
  /** Effective value (defaults merged with the draft). */
  merged: JsonObject;
  /** The override that will be stored. */
  draft: JsonObject;
  issues: Issue[];
  set(pointer: string, value: unknown): void;
  reset(pointer: string): void;
}
