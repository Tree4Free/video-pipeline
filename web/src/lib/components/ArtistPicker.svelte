<script lang="ts" module>
  import type { Schemas } from '#lib/api';

  export type PickerResult =
    { kind: 'existing'; artist: Schemas['Artist'] } | { kind: 'new'; name: string };
</script>

<script lang="ts">
  import { onDestroy } from 'svelte';
  import { searchArtists } from '#lib/artists/api';

  interface Props {
    label?: string;
    /** Offer "create new artist" as last entry. */
    allowNew?: boolean;
    /** Artist that must not be offered (e.g. the merge source). */
    excludeId?: number;
    debounceMs?: number;
    /** Called with the chosen artist, or `null` as soon as the text is edited again. */
    onselect?: (r: PickerResult | null) => void;
  }

  let {
    label = 'Künstler',
    allowNew = true,
    excludeId,
    debounceMs = 200,
    onselect
  }: Props = $props();

  const uid = $props.id();
  const listId = `artist-list-${uid}`;

  let text = $state('');
  let results: Schemas['Artist'][] = $state([]);
  let open = $state(false);
  let active = $state(0);
  let error: string | null = $state(null);
  let selected = false;
  let timer: ReturnType<typeof setTimeout> | undefined;
  let seq = 0;

  const query = $derived(text.trim());
  const hasExact = $derived(results.some((a) => a.name.toLowerCase() === query.toLowerCase()));
  const offerNew = $derived(allowNew && query !== '' && !hasExact);
  const optionCount = $derived(results.length + (offerNew ? 1 : 0));

  /** Alias that caused the hit, if the name itself does not contain the query. */
  function matchedAlias(a: Schemas['Artist']): string | null {
    const q = query.toLowerCase();
    if (a.name.toLowerCase().includes(q)) return null;
    return a.aliases.find((x) => x.alias.toLowerCase().includes(q))?.alias ?? null;
  }

  async function search(q: string): Promise<void> {
    const mine = ++seq;
    try {
      const found = (await searchArtists(q)).filter((a) => a.id !== excludeId);
      if (mine !== seq) return;
      results = found;
      error = null;
    } catch (e) {
      if (mine !== seq) return;
      results = [];
      error = e instanceof Error ? e.message : String(e);
    }
    active = 0;
  }

  function oninput(): void {
    if (selected) {
      selected = false;
      onselect?.(null);
    }
    open = true;
    clearTimeout(timer);
    if (query === '') {
      seq++;
      results = [];
      return;
    }
    timer = setTimeout(() => void search(query), debounceMs);
  }

  function choose(i: number): void {
    const artist = results[i];
    if (artist) {
      text = artist.name;
      onselect?.({ kind: 'existing', artist });
    } else if (offerNew) {
      onselect?.({ kind: 'new', name: query });
    } else return;
    selected = true;
    open = false;
  }

  function onkeydown(e: KeyboardEvent): void {
    if (e.key === 'ArrowDown') {
      e.preventDefault();
      open = true;
      if (optionCount > 0) active = (active + 1) % optionCount;
    } else if (e.key === 'ArrowUp') {
      e.preventDefault();
      if (optionCount > 0) active = (active - 1 + optionCount) % optionCount;
    } else if (e.key === 'Enter' && open && optionCount > 0) {
      e.preventDefault();
      choose(active);
    } else if (e.key === 'Escape' && open) {
      e.preventDefault();
      e.stopPropagation();
      open = false;
    }
  }

  onDestroy(() => clearTimeout(timer));
</script>

<div class="picker">
  <label>
    {label}
    <input
      type="text"
      role="combobox"
      aria-expanded={open && optionCount > 0}
      aria-controls={listId}
      aria-autocomplete="list"
      aria-activedescendant={open && optionCount > 0 ? `${listId}-${active}` : undefined}
      autocomplete="off"
      bind:value={text}
      {oninput}
      {onkeydown}
      onblur={() => (open = false)}
    />
  </label>
  {#if error}<p class="error" role="alert">{error}</p>{/if}
  <ul id={listId} role="listbox" hidden={!(open && optionCount > 0)}>
    {#each results as a, i (a.id)}
      {@const alias = matchedAlias(a)}
      <li
        id={`${listId}-${i}`}
        role="option"
        aria-selected={i === active}
        class:active={i === active}
        onmousedown={(e) => {
          e.preventDefault();
          choose(i);
        }}
      >
        <strong>{a.name}</strong>
        <span class="meta">Gruppe {a.group}</span>
        {#if alias}<span class="meta">gefunden über Alias „{alias}“</span>{/if}
        {#if !alias && a.aliases.length > 0}
          <span class="meta">Aliasse: {a.aliases.map((x) => x.alias).join(', ')}</span>
        {/if}
      </li>
    {/each}
    {#if offerNew}
      {@const i = results.length}
      <li
        id={`${listId}-${i}`}
        role="option"
        aria-selected={i === active}
        class:active={i === active}
        onmousedown={(e) => {
          e.preventDefault();
          choose(i);
        }}
      >
        Neuer Künstler „{query}“ anlegen
      </li>
    {/if}
  </ul>
</div>

<style>
  .picker {
    position: relative;
  }
  label {
    display: block;
  }
  input {
    display: block;
    width: 100%;
    box-sizing: border-box;
    margin-top: 0.25rem;
  }
  ul {
    position: absolute;
    z-index: 10;
    left: 0;
    right: 0;
    margin: 0.2rem 0 0;
    padding: 0;
    list-style: none;
    border: 1px solid var(--line);
    border-radius: 6px;
    background: var(--panel);
    max-height: 16rem;
    overflow: auto;
  }
  ul[hidden] {
    display: none;
  }
  li {
    padding: 0.4rem 0.6rem;
    cursor: pointer;
  }
  li.active {
    background: var(--line);
  }
  .meta {
    margin-left: 0.5rem;
    color: var(--muted);
    font-size: 0.85rem;
  }
  .error {
    color: var(--bad);
    margin: 0.25rem 0 0;
  }
</style>
