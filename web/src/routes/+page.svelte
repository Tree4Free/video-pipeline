<script lang="ts">
  import { api, unwrap } from '$lib/api';

  const dashboard = api.GET('/dashboard').then((res) => unwrap(res));
</script>

<h1>Dashboard</h1>
<p>Platzhalter – Umsetzung in Issue #42. Rohdaten von <code>GET /dashboard</code>:</p>
{#await dashboard}
  <p>Lade …</p>
{:then data}
  <pre>{JSON.stringify(data, null, 2)}</pre>
{:catch err}
  <p class="error" role="alert">{err instanceof Error ? err.message : String(err)}</p>
{/await}
