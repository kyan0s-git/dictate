<script lang="ts">
  import { api, errText } from "../lib/api";
  import Icon from "./Icon.svelte";

  let { firstRun, onunlocked }: { firstRun: boolean; onunlocked: () => void } = $props();
  let pass = $state("");
  let confirm = $state("");
  let busy = $state(false);
  let error = $state<string | null>(null);

  const mismatch = $derived(firstRun && confirm.length > 0 && pass !== confirm);
  const canSubmit = $derived(pass.length >= 8 && (!firstRun || pass === confirm) && !busy);

  async function submit(e: SubmitEvent) {
    e.preventDefault();
    busy = true;
    error = null;
    try {
      await api.unlock(pass);
      pass = confirm = "";
      onunlocked();
    } catch (err) {
      error = errText(err);
    } finally {
      busy = false;
    }
  }
</script>

<main class="center">
  <form class="panel stack" onsubmit={submit}>
    <span class="mark"><Icon name="lock" size={20} /></span>
    <h1>{firstRun ? "Protect your library" : "Unlock your library"}</h1>
    {#if firstRun}
      <p class="secondary">
        This computer has no system keychain Dictate can use, so your recordings are encrypted with a passphrase.
        There is no way to recover it if you forget it.
      </p>
    {/if}
    <label>Passphrase
      <input type="password" autocomplete={firstRun ? "new-password" : "current-password"} bind:value={pass} minlength="8" required />
    </label>
    {#if firstRun}
      <label>Confirm passphrase
        <input type="password" autocomplete="new-password" bind:value={confirm} aria-invalid={mismatch} />
      </label>
      {#if mismatch}<p class="small" style="color: var(--danger)">The passphrases do not match.</p>{/if}
    {/if}
    {#if error}<p role="alert" style="color: var(--danger)">{error}</p>{/if}
    <button class="primary" type="submit" disabled={!canSubmit}>{busy ? "Unlocking" : firstRun ? "Create library" : "Unlock"}</button>
  </form>
</main>

<style>
  .center { display: grid; place-items: center; height: 100%; padding: 24px; }
  form { width: min(420px, 100%); padding: 32px; }
  .mark { display: grid; place-items: center; width: 40px; height: 40px; border-radius: var(--r-md); background: var(--raised); color: var(--text-2); }
  button[type="submit"] { height: 40px; margin-top: 8px; }
</style>
