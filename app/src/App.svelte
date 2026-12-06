<script lang="ts">
  import { onMount } from "svelte";
  import { app } from "./lib/app.svelte";
  import { errText } from "./lib/api";
  import Unlock from "./components/Unlock.svelte";
  import FirstRun from "./components/FirstRun.svelte";
  import Library from "./components/Library.svelte";
  import SessionView from "./components/SessionView.svelte";
  import Recorder from "./components/Recorder.svelte";
  import Settings from "./components/Settings.svelte";
  import Sidebar from "./components/Sidebar.svelte";

  let error = $state<string | null>(null);
  let onboarding = $state(false);

  async function boot() {
    try {
      await app.refreshStatus();
      if (app.status && !app.status.locked) {
        await app.refresh();
        onboarding = app.status.first_run;
      }
    } catch (e) {
      error = errText(e);
    }
  }

  onMount(() => {
    void app.listenAll();
    void boot();
  });
</script>

{#if error}
  <main class="center">
    <div class="panel stack" role="alert">
      <h1>Dictate could not open your library</h1>
      <p>{error}</p>
      <button onclick={boot}>Try again</button>
    </div>
  </main>
{:else if !app.status}
  <main class="center"><p class="muted">Opening…</p></main>
{:else if app.status.locked}
  <Unlock firstRun={app.status.first_run} onunlocked={async () => { await boot(); }} />
{:else if onboarding}
  <FirstRun ondone={() => (onboarding = false)} />
{:else}
  <div class="shell">
    <Sidebar />
    <main class="content">
      {#if app.view.name === "library"}
        <Library />
      {:else if app.view.name === "session"}
        {#key app.view.id}
          <SessionView id={app.view.id} seekMs={app.view.seekMs} />
        {/key}
      {:else if app.view.name === "record"}
        <Recorder />
      {:else if app.view.name === "settings"}
        <Settings tab={app.view.tab} />
      {/if}
    </main>
  </div>
{/if}

{#if app.toast}
  <div class="toast {app.toast.kind}" role={app.toast.kind === "error" ? "alert" : "status"}>
    {app.toast.text}
    <button class="ghost" aria-label="Dismiss" onclick={() => (app.toast = null)}>×</button>
  </div>
{/if}

<style>
  .center { display: grid; place-items: center; height: 100%; padding: 24px; }
  .center .panel { max-width: 460px; }
  .shell { display: grid; grid-template-columns: 240px 1fr; height: 100%; }
  .content { overflow: auto; padding: 20px 24px; }
  .toast {
    position: fixed; right: 16px; bottom: 16px; max-width: 420px;
    background: var(--panel); border: 1px solid var(--line); border-radius: var(--radius);
    padding: 10px 12px; box-shadow: 0 6px 24px rgb(0 0 0 / 0.15); display: flex; gap: 8px; align-items: start;
  }
  .toast.error { border-color: var(--danger); }
</style>
