<script lang="ts">
  import { app } from "../lib/app.svelte";
  import { api, clock, errText, type Workspace } from "../lib/api";

  let adding = $state(false);
  let name = $state("");
  let kind = $state<Workspace["kind"]>("project");

  async function pick(id: string) {
    app.workspaceId = id;
    app.view = { name: "library" };
    await app.refresh();
  }

  async function add(e: SubmitEvent) {
    e.preventDefault();
    if (!name.trim()) return;
    try {
      const w = await api.createWorkspace(name.trim(), kind);
      name = "";
      adding = false;
      await pick(w.id);
    } catch (err) {
      app.notify(errText(err), "error");
    }
  }

  async function togglePause() {
    try {
      if (app.recorder?.paused) await api.resumeRecording();
      else await api.pauseRecording();
    } catch (e) {
      app.notify(errText(e), "error");
    }
  }

  const processing = $derived(Object.keys(app.progress).length);
</script>

<nav aria-label="Main">
  <div class="brand">Dictate</div>
  {#if app.recorder}
    <div class="recrow">
      <button class="rec live" onclick={() => (app.view = { name: "record" })}>
        {app.recorder.paused ? "❚❚ Paused" : "● Recording"} {clock(app.recorder.elapsed_ms)}
      </button>
      <button
        class="ghost"
        onclick={togglePause}
        aria-label={app.recorder.paused ? "Resume recording" : "Pause recording"}
        title={app.recorder.paused ? "Resume recording" : "Pause recording"}
      >{app.recorder.paused ? "▶" : "❚❚"}</button>
    </div>
  {:else}
    <button class="rec" onclick={() => (app.view = { name: "record" })}>● New recording</button>
  {/if}

  <h3 class="muted small section">Workspaces</h3>
  <ul>
    {#each app.workspaces as w (w.id)}
      <li>
        <button class="ghost item" class:active={w.id === app.workspaceId && app.view.name === "library"} onclick={() => pick(w.id)}>
          {w.name} <span class="muted small">{w.kind}</span>
        </button>
      </li>
    {/each}
  </ul>
  {#if adding}
    <form class="stack add" onsubmit={add}>
      <input placeholder="Name, e.g. Biology 101" bind:value={name} aria-label="Workspace name" />
      <select bind:value={kind} aria-label="Workspace type">
        <option value="course">Course</option>
        <option value="project">Project</option>
        <option value="personal">Personal</option>
      </select>
      <div class="row"><button class="primary" type="submit">Add</button><button type="button" class="ghost" onclick={() => (adding = false)}>Cancel</button></div>
    </form>
  {:else}
    <button class="ghost small" onclick={() => (adding = true)}>+ Add workspace</button>
  {/if}

  <span class="spacer"></span>
  {#if processing > 0}<p class="muted small">Processing {processing} recording(s)…</p>{/if}
  <button class="ghost item" class:active={app.view.name === "settings"} onclick={() => (app.view = { name: "settings" })}>Settings</button>
  <p class="muted small">v{app.status?.version} · {app.status?.demo_mode ? "demo mode" : `tier ${app.status?.tier ?? "?"}`}</p>
</nav>

<style>
  nav { display: flex; flex-direction: column; gap: 6px; padding: 16px 12px; border-right: 1px solid var(--line); background: var(--panel); overflow: auto; }
  .brand { font-weight: 700; font-size: 1.1rem; padding: 0 6px 8px; }
  .section { margin: 12px 6px 0; text-transform: uppercase; letter-spacing: 0.04em; }
  ul { list-style: none; margin: 0; padding: 0; }
  .item { width: 100%; text-align: left; display: flex; justify-content: space-between; }
  .item.active { background: var(--chip); }
  .live { animation: pulse 2s infinite; }
  .add { padding: 6px; }
  .spacer { flex: 1; }
  @keyframes pulse { 50% { opacity: 0.75; } }
  @media (prefers-reduced-motion: reduce) { .live { animation: none; } }
  .recrow { display: flex; gap: 4px; align-items: stretch; }
  .recrow .live { flex: 1; }
</style>
