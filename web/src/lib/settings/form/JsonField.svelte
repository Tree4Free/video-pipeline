<script lang="ts">
  interface Props {
    id: string;
    value: unknown;
    invalid?: boolean;
    onchange: (value: unknown) => void;
    rows?: number;
  }

  let { id, value, invalid = false, onchange, rows = 8 }: Props = $props();

  const pretty = (v: unknown) => JSON.stringify(v ?? null, null, 2);

  let text = $state('');
  let parseError: string | null = $state(null);
  /** Last value this editor emitted; external changes of `value` re-sync the text. */
  let emitted: string | null = null;

  $effect(() => {
    const external = pretty(value);
    if (external !== emitted) {
      emitted = external;
      text = external;
      parseError = null;
    }
  });

  function oninput(raw: string): void {
    text = raw;
    try {
      const parsed: unknown = JSON.parse(raw);
      parseError = null;
      emitted = pretty(parsed);
      onchange(parsed);
    } catch (e) {
      parseError = `Kein gültiges JSON: ${e instanceof Error ? e.message : String(e)}`;
    }
  }
</script>

<textarea
  {id}
  {rows}
  spellcheck="false"
  value={text}
  aria-invalid={invalid || parseError !== null}
  oninput={(e) => oninput(e.currentTarget.value)}></textarea>
{#if parseError}<p class="err" role="alert" data-testid="json-parse-error">{parseError}</p>{/if}

<style>
  textarea {
    display: block;
    width: 100%;
    font-family: ui-monospace, monospace;
    font-size: 0.85rem;
  }
  .err {
    color: var(--bad);
    margin: 0.2rem 0 0;
    font-size: 0.9rem;
  }
</style>
