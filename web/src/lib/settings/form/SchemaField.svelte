<script lang="ts">
  import SchemaField from './SchemaField.svelte';
  import JsonField from './JsonField.svelte';
  import { getAt, hasAt, joinPointer } from '../merge';
  import { resolveRef, type JsonSchema } from '../schemas';
  import { typesOf, widgetKind, type FormCtx } from './widgets';

  interface Props {
    schema: JsonSchema;
    pointer: string;
    name: string;
    ctx: FormCtx;
  }

  let { schema: rawSchema, pointer, name, ctx }: Props = $props();

  const schema = $derived(resolveRef(ctx.root, rawSchema));
  const kind = $derived(widgetKind(ctx.root, rawSchema));
  // Titles such as "TrashConfig" are type names, not labels; only prose titles are used.
  const label = $derived(
    pointer !== '' && typeof schema.title === 'string' && schema.title.includes(' ')
      ? schema.title
      : name
  );
  const id = $derived(`f${pointer.replace(/[^A-Za-z0-9_-]/g, '_')}`);
  const value = $derived(getAt(ctx.merged, pointer));
  const overridden = $derived(hasAt(ctx.draft, pointer));
  const nullable = $derived(typesOf(schema).nullable);
  const errors = $derived(
    ctx.issues.filter(
      (i) => i.pointer === pointer || (kind === 'json' && i.pointer.startsWith(`${pointer}/`))
    )
  );
  const invalid = $derived(errors.length > 0);
  const hint = $derived(
    schema.default === undefined || kind === 'object'
      ? null
      : `Standard: ${JSON.stringify(schema.default)}`
  );
  const listItems = $derived(Array.isArray(value) ? (value as unknown[]) : []);
  const itemType = $derived(
    kind === 'list' && schema.items
      ? typesOf(resolveRef(ctx.root, schema.items)).types[0]
      : 'string'
  );

  function onNumber(raw: string): void {
    if (raw.trim() === '') {
      if (nullable) ctx.set(pointer, null);
      else ctx.reset(pointer);
      return;
    }
    ctx.set(pointer, Number(raw));
  }

  function setItem(i: number, raw: string): void {
    const next = [...listItems];
    next[i] = itemType === 'string' ? raw : Number(raw);
    ctx.set(pointer, next);
  }
  function addItem(): void {
    ctx.set(pointer, [...listItems, itemType === 'string' ? '' : 0]);
  }
  function removeItem(i: number): void {
    ctx.set(
      pointer,
      listItems.filter((_, idx) => idx !== i)
    );
  }
</script>

{#if kind === 'object'}
  <fieldset data-testid="field-object" data-pointer={pointer}>
    <legend>{label}</legend>
    {#if schema.description}<p class="help">{schema.description}</p>{/if}
    {#each Object.entries(schema.properties ?? {}) as [key, child] (key)}
      <SchemaField schema={child} pointer={joinPointer(pointer, key)} name={key} {ctx} />
    {/each}
  </fieldset>
{:else}
  <div class="field" class:overridden data-pointer={pointer}>
    {#if kind === 'boolean'}
      <label class="check">
        <input
          {id}
          type="checkbox"
          checked={value === true}
          aria-invalid={invalid}
          aria-describedby={invalid ? `${id}-err` : undefined}
          onchange={(e) => ctx.set(pointer, e.currentTarget.checked)}
        />
        {label}
      </label>
    {:else}
      <label for={id}>{label}</label>
      {#if kind === 'number' || kind === 'integer'}
        <input
          {id}
          type="number"
          step={kind === 'integer' ? 1 : (schema.multipleOf ?? 'any')}
          min={schema.minimum}
          max={schema.maximum}
          value={value === null || value === undefined ? '' : String(value)}
          aria-invalid={invalid}
          aria-describedby={invalid ? `${id}-err` : undefined}
          oninput={(e) => onNumber(e.currentTarget.value)}
        />
      {:else if kind === 'select'}
        <select
          {id}
          value={String(value ?? '')}
          aria-invalid={invalid}
          aria-describedby={invalid ? `${id}-err` : undefined}
          onchange={(e) => ctx.set(pointer, e.currentTarget.value)}
        >
          {#each schema.enum ?? [] as opt (String(opt))}
            <option value={String(opt)}>{String(opt)}</option>
          {/each}
        </select>
      {:else if kind === 'text'}
        <input
          {id}
          type="text"
          value={typeof value === 'string' ? value : ''}
          minlength={schema.minLength}
          aria-invalid={invalid}
          aria-describedby={invalid ? `${id}-err` : undefined}
          oninput={(e) => ctx.set(pointer, e.currentTarget.value)}
        />
      {:else if kind === 'list'}
        <ul class="list" {id} aria-label={label}>
          {#each listItems as item, i (i)}
            <li>
              <input
                type={itemType === 'string' ? 'text' : 'number'}
                value={String(item ?? '')}
                aria-label={`${label} ${i + 1}`}
                oninput={(e) => setItem(i, e.currentTarget.value)}
              />
              <button
                type="button"
                aria-label={`${label} ${i + 1} entfernen`}
                onclick={() => removeItem(i)}
              >
                Entfernen
              </button>
            </li>
          {/each}
        </ul>
        <button type="button" onclick={addItem}>Hinzufügen</button>
      {:else}
        <JsonField {id} {value} {invalid} onchange={(v) => ctx.set(pointer, v)} />
      {/if}
    {/if}
    {#if schema.description}<p class="help">{schema.description}</p>{/if}
    {#if hint}<p class="help hint">{hint}</p>{/if}
    {#if invalid}
      <ul class="errors" id={`${id}-err`} role="alert">
        {#each errors as e (e.pointer + e.message)}
          <li>{e.pointer !== pointer ? `${e.pointer}: ` : ''}{e.message}</li>
        {/each}
      </ul>
    {/if}
    {#if overridden}
      <button
        type="button"
        class="reset"
        aria-label={`Auf Standard zurücksetzen (${label})`}
        onclick={() => ctx.reset(pointer)}
      >
        Auf Standard zurücksetzen
      </button>
    {/if}
  </div>
{/if}

<style>
  fieldset {
    border: 1px solid var(--line);
    border-radius: 6px;
    margin: 0.75rem 0;
    padding: 0.5rem 0.75rem;
  }
  .field {
    margin: 0.6rem 0;
  }
  .field > label:not(.check) {
    display: block;
    font-weight: 600;
  }
  .field.overridden > label:not(.check)::after {
    content: ' •';
    color: var(--accent, currentColor);
  }
  input[type='text'],
  input[type='number'],
  select {
    min-width: 16rem;
  }
  .help {
    margin: 0.15rem 0 0;
    font-size: 0.85rem;
    opacity: 0.75;
  }
  .errors {
    margin: 0.25rem 0 0;
    padding-left: 1.1rem;
    color: var(--bad);
    font-size: 0.9rem;
  }
  .list {
    list-style: none;
    padding: 0;
    margin: 0.25rem 0;
  }
  .list li {
    display: flex;
    gap: 0.4rem;
    margin-bottom: 0.25rem;
  }
  .reset {
    margin-top: 0.3rem;
    font-size: 0.8rem;
  }
  [aria-invalid='true'] {
    border-color: var(--bad);
  }
</style>
