import { fireEvent, render, screen } from '@testing-library/svelte';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';
import SchemaField from './SchemaField.svelte';
import { collectFields, unclaimedIssues, widgetKind, type FormCtx } from './widgets';
import { CONFIG_DEFS, type JsonSchema } from '../schemas';

const schema: JsonSchema = {
  type: 'object',
  additionalProperties: false,
  properties: {
    flag: { type: 'boolean', default: false },
    count: { type: 'integer', minimum: 1, default: 2 },
    days: { type: ['integer', 'null'], minimum: 1, default: null },
    mode: { type: 'string', enum: ['a', 'b'], default: 'a' },
    name: { type: 'string', default: 'x' },
    tags: { type: 'array', items: { type: 'string' }, default: ['t1'] },
    profiles: { type: 'object', additionalProperties: { $ref: '#/$defs/P' } },
    rules: { type: 'array', items: { type: 'object' } },
    either: { oneOf: [{ type: 'string' }, { type: 'integer' }] },
    nested: {
      type: 'object',
      additionalProperties: false,
      properties: { inner: { type: 'number' } }
    }
  },
  $defs: { P: { type: 'object' } }
};

function ctxFor(over: Partial<FormCtx> = {}): FormCtx {
  return {
    root: schema,
    merged: { flag: false, count: 2, days: null, mode: 'a', name: 'x', tags: ['t1'], nested: {} },
    draft: {},
    issues: [],
    set: vi.fn(),
    reset: vi.fn(),
    ...over
  };
}

const field = (ctx: FormCtx) => render(SchemaField, { schema, pointer: '', name: 'Test', ctx });

describe('widgetKind', () => {
  it.each([
    ['flag', 'boolean'],
    ['count', 'integer'],
    ['days', 'integer'],
    ['mode', 'select'],
    ['name', 'text'],
    ['tags', 'list'],
    ['profiles', 'json'],
    ['rules', 'json'],
    ['either', 'json'],
    ['nested', 'object']
  ])('%s_is_%s', (name, kind) => {
    expect(widgetKind(schema, schema.properties![name]!)).toBe(kind);
  });

  it('real_schemas_have_json_fallbacks_only_for_maps_and_object_arrays', () => {
    const enc = CONFIG_DEFS.find((d) => d.key === 'encoder')!;
    expect(widgetKind(enc.schema, enc.schema.properties!.profiles!)).toBe('json');
    expect(widgetKind(enc.schema, enc.schema.properties!.container!)).toBe('select');
  });
});

describe('SchemaField', () => {
  it('renders_one_widget_per_type', () => {
    field(ctxFor());
    expect(screen.getByLabelText('flag')).toHaveAttribute('type', 'checkbox');
    expect(screen.getByLabelText('count')).toHaveAttribute('type', 'number');
    expect(screen.getByLabelText('mode').tagName).toBe('SELECT');
    expect(screen.getByLabelText('name')).toHaveAttribute('type', 'text');
    expect(screen.getByLabelText('tags 1')).toHaveValue('t1');
    expect(screen.getByLabelText('profiles').tagName).toBe('TEXTAREA');
    expect(screen.getByRole('group', { name: 'nested' })).toBeInTheDocument();
  });

  it('number_input_sets_value_and_empty_nullable_sets_null', async () => {
    const ctx = ctxFor();
    field(ctx);
    await fireEvent.input(screen.getByLabelText('count'), { target: { value: '5' } });
    expect(ctx.set).toHaveBeenCalledWith('/count', 5);
    await fireEvent.input(screen.getByLabelText('days'), { target: { value: '' } });
    expect(ctx.set).toHaveBeenCalledWith('/days', null);
    await fireEvent.input(screen.getByLabelText('count'), { target: { value: '' } });
    expect(ctx.reset).toHaveBeenCalledWith('/count');
  });

  it('list_add_and_remove', async () => {
    const user = userEvent.setup();
    const ctx = ctxFor();
    field(ctx);
    await user.click(screen.getByRole('button', { name: 'Hinzufügen' }));
    expect(ctx.set).toHaveBeenCalledWith('/tags', ['t1', '']);
    await user.click(screen.getByRole('button', { name: 'tags 1 entfernen' }));
    expect(ctx.set).toHaveBeenCalledWith('/tags', []);
  });

  it('json_fallback_reports_parse_errors_without_emitting', async () => {
    const ctx = ctxFor();
    field(ctx);
    const area = screen.getByLabelText('profiles');
    await fireEvent.input(area, { target: { value: '{oops' } });
    expect(screen.getByTestId('json-parse-error')).toHaveTextContent('Kein gültiges JSON');
    expect(ctx.set).not.toHaveBeenCalledWith('/profiles', expect.anything());
    await fireEvent.input(area, { target: { value: '{"a": {}}' } });
    expect(ctx.set).toHaveBeenCalledWith('/profiles', { a: {} });
    expect(screen.queryByTestId('json-parse-error')).toBeNull();
  });

  it('shows_errors_at_the_field_by_pointer_and_nested_ones_at_the_json_editor', () => {
    field(
      ctxFor({
        issues: [
          { pointer: '/count', message: 'Muss mindestens 1 sein' },
          { pointer: '/profiles/a/tool', message: 'Pflichtfeld fehlt' }
        ]
      })
    );
    const count = screen.getByLabelText('count');
    expect(count).toHaveAttribute('aria-invalid', 'true');
    expect(count.getAttribute('aria-describedby')).toBeTruthy();
    expect(screen.getByText('Muss mindestens 1 sein')).toBeInTheDocument();
    expect(screen.getByText('/profiles/a/tool: Pflichtfeld fehlt')).toBeInTheDocument();
  });

  it('reset_button_only_for_overridden_fields', async () => {
    const user = userEvent.setup();
    const ctx = ctxFor({ draft: { count: 5 } });
    field(ctx);
    const buttons = screen.getAllByRole('button', { name: /Auf Standard zurücksetzen/ });
    expect(buttons).toHaveLength(1);
    await user.click(buttons[0]!);
    expect(ctx.reset).toHaveBeenCalledWith('/count');
  });
});

describe('unclaimedIssues', () => {
  it('keeps_issues_without_a_field', () => {
    const cover = collectFields(schema);
    const issues = [
      { pointer: '/count', message: 'a' },
      { pointer: '/profiles/x', message: 'b' },
      { pointer: '/bogus', message: 'c' },
      { pointer: '', message: 'd' }
    ];
    expect(unclaimedIssues(issues, cover).map((i) => i.message)).toEqual(['c', 'd']);
  });
});
