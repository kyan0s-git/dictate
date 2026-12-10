<script lang="ts">
  import { onMount } from "svelte";
  import { app } from "./lib/app.svelte";
  import { errText } from "./lib/api";
  import Icon from "./components/Icon.svelte";
  import Unlock from "./components/Unlock.svelte";
  import FirstRun from "./components/FirstRun.svelte";
  import Library from "./components/Library.svelte";
  import SessionView from "./components/SessionView.svelte";
  import Recorder from "./components/Recorder.svelte";
  import Settings from "./components/Settings.svelte";
  import Sidebar from "./components/Sidebar.svelte";
  import Shortcuts from "./components/Shortcuts.svelte";
  import { fire, handleKey, onShortcut } from "./lib/shortcuts";
  import { listen } from "@tauri-apps/api/event";
  import { tick } from "svelte";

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

  const ready = $derived(!!app.status && !app.status.locked && !onboarding && !error);

  // The library does the action when it is (or comes) on screen.
  function toLibrary(action: "search" | "import") {
    app.libraryAction = action;
    if (app.view.name !== "library") app.view = { name: "library" };
  }

  async function recordHotkey() {
    if (!ready) return;
    if (app.recorder || app.status?.recording) {
      if (app.view.name !== "record") {
        app.view = { name: "record" };
        await tick();
      }
      fire("stop");
    } else {
      app.view = { name: "record" };
    }
  }

  // App-wide shortcuts; pages register their own on top (see lib/shortcuts).
  $effect(() => {
    if (!ready) return;
    const offs = [
      onShortcut("record", () => {
        app.view = { name: "record" };
      }),
      onShortcut("search", () => toLibrary("search")),
      onShortcut("import", () => toLibrary("import")),
      onShortcut("library", () => {
        app.view = { name: "library" };
      }),
      onShortcut("settings", () => {
        app.view = { name: "settings" };
      }),
      onShortcut("workspace", async (i) => {
        const w = app.workspaces[i ?? 0];
        if (!w) return;
        app.workspaceId = w.id;
        app.view = { name: "library" };
        await app.refresh();
      }),
      onShortcut("help", () => {
        app.showShortcuts = !app.showShortcuts;
      }),
      onShortcut("pauseProcessing", () => app.setProcessingPaused(!app.processingPaused)),
    ];
    return () => offs.forEach((off) => off());
  });

  onMount(() => {
    void app.listenAll();
    void boot();
    const un = listen("shortcut://record", () => void recordHotkey());
    return () => void un.then((f) => f());
  });
</script>

<svelte:window onkeydown={handleKey} />

{#if app.showShortcuts}<Shortcuts onclose={() => (app.showShortcuts = false)} />{/if}

{#if error}
  <main class="center">
    <div class="panel stack" role="alert">
      <h1>Your library did not open</h1>
      <p class="secondary">{error}</p>
      <div><button class="primary" onclick={boot}>Try again</button></div>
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
    <main class="content"><div class="page">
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
    </div></main>
  </div>
{/if}

{#if app.toast}
  <div class="toast {app.toast.kind}" role={app.toast.kind === "error" ? "alert" : "status"}>
    <span>{app.toast.text}</span>
    <button class="ghost icon-only sm" aria-label="Dismiss" onclick={() => (app.toast = null)}><Icon name="x" /></button>
  </div>
{/if}

<style>
  .center { display: grid; place-items: center; height: 100%; padding: 24px; }
  .center .panel { max-width: 460px; }
  .shell { display: grid; grid-template-columns: 248px 1fr; height: 100%; }
  .content { overflow: auto; }
  .page { max-width: 1120px; margin: 0 auto; padding: 32px 40px 64px; }
  .toast {
    position: fixed; right: 24px; bottom: 24px; max-width: 420px;
    display: flex; gap: 12px; align-items: center;
    padding: 8px 8px 8px 16px; border-radius: var(--r-lg);
    background: var(--surface); border: 1px solid var(--line-strong); box-shadow: var(--shadow-float);
    animation: rise 240ms var(--ease);
  }
  .toast.error { border-color: var(--danger); }
  @keyframes rise { from { opacity: 0; transform: translateY(8px); } }
</style>
