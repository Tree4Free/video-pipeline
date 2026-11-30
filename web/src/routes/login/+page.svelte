<script lang="ts">
  import { goto } from '$app/navigation';
  import { page } from '$app/state';
  import { ApiError } from '#lib/api';
  import { login, safeNext } from '#lib/session.svelte';

  let username = $state('');
  let password = $state('');
  let error = $state('');
  let busy = $state(false);

  async function submit(event: SubmitEvent) {
    event.preventDefault();
    busy = true;
    error = '';
    try {
      await login(username, password);
      await goto(safeNext(page.url.searchParams.get('next')));
    } catch (e) {
      if (e instanceof ApiError && e.status === 429) {
        error = 'Zu viele Fehlversuche. Bitte später erneut versuchen.';
      } else if (e instanceof ApiError && e.status === 401) {
        error = 'Benutzername oder Passwort falsch.';
      } else {
        error = e instanceof Error ? e.message : 'Anmeldung fehlgeschlagen.';
      }
    } finally {
      busy = false;
    }
  }
</script>

<h1>Anmelden</h1>
<form onsubmit={submit}>
  <label>
    Benutzer <input name="username" autocomplete="username" bind:value={username} required />
  </label>
  <label>
    Passwort
    <input
      name="password"
      type="password"
      autocomplete="current-password"
      bind:value={password}
      required
    />
  </label>
  {#if error}<p class="error" role="alert">{error}</p>{/if}
  <button class="primary" disabled={busy}>Anmelden</button>
</form>

<style>
  form {
    display: grid;
    gap: 0.8rem;
  }
  label {
    display: grid;
    gap: 0.25rem;
  }
</style>
