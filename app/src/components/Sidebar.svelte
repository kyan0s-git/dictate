<script lang="ts">
  import { app } from "../lib/app.svelte";
  import { api, clock, errText, plural, type Workspace } from "../lib/api";
  import { theme, type ThemePref } from "../lib/theme.svelte";
  import Icon, { type IconName } from "./Icon.svelte";
  import { keyLabel } from "../lib/shortcuts";

  let adding = $state(false);
  let name = $state("");
  let kind = $state<Workspace["kind"]>("course");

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

  const processing = $derived(
    new Set([...Object.keys(app.progress), ...app.sessions.filter((s) => s.state === "finalizing" || s.state === "recovering").map((s) => s.id)]).size,
  );
  const THEMES: [ThemePref, IconName, string][] = [
    ["light", "sun", "Light"],
    ["dark", "moon", "Dark"],
    ["system", "monitor", "Match system"],
  ];
</script>

<nav aria-label="Main">
  <div class="brand">Dictate</div>

  {#if app.recorder}
    <div class="recrow" class:paused={app.recorder.paused}>
      <button class="ghost live" onclick={() => (app.view = { name: "record" })} title="Show the recording">
        <span class="status {app.recorder.paused ? 'warn' : 'rec'}">{app.recorder.paused ? "Paused" : "Recording"}</span>
        <span class="time">{clock(app.recorder.elapsed_ms)}</span>
      </button>
      <button
        class="ghost icon-only"
        onclick={togglePause}
        aria-label={app.recorder.paused ? "Resume recording" : "Pause recording"}
        title={app.recorder.paused ? "Resume recording" : "Pause recording"}
      ><Icon name={app.recorder.paused ? "play" : "pause"} /></button>
    </div>
  {:else}
    <button class="rec newrec" onclick={() => (app.view = { name: "record" })}><Icon name="mic" />New recording</button>
  {/if}

  <div class="group">
    <h2 class="label">Workspaces</h2>
    <ul>
      {#each app.workspaces as w (w.id)}
        <li>
          <button class="ghost item" class:active={w.id === app.workspaceId && app.view.name !== "settings"} onclick={() => pick(w.id)}>
            <span class="name">{w.name}</span>
            <span class="kind">{w.kind}</span>
          </button>
        </li>
      {/each}
    </ul>
    {#if adding}
      <form class="add" onsubmit={add}>
        <input placeholder="Name, e.g. Biology 101" bind:value={name} aria-label="Workspace name" />
        <select bind:value={kind} aria-label="Workspace type">
          <option value="course">Course</option>
          <option value="project">Project</option>
          <option value="personal">Personal</option>
        </select>
        <div class="row"><button class="primary sm" type="submit">Add</button><button type="button" class="ghost sm" onclick={() => (adding = false)}>Cancel</button></div>
      </form>
    {:else}
      <button class="ghost item muted-item" onclick={() => (adding = true)}><Icon name="plus" />Add workspace</button>
    {/if}
  </div>

  <span class="spacer"></span>

  {#if app.processingPaused}
    <div class="proc">
      <span class="small">Processing paused</span>
      <button class="ghost sm" onclick={() => app.setProcessingPaused(false)} title="Resume processing ({keyLabel('Mod+Shift+P')})"><Icon name="play" size={14} />Resume</button>
    </div>
  {:else if processing > 0}
    <div class="proc">
      <span class="small muted">Processing {plural(processing, "recording")}</span>
      <button class="ghost sm" onclick={() => app.setProcessingPaused(true)} title="Pause processing; it picks up where it stopped ({keyLabel('Mod+Shift+P')})"><Icon name="pause" size={14} />Pause</button>
    </div>
  {/if}
  <button class="ghost item" onclick={() => (app.showShortcuts = true)} title="Press ? to show them anywhere"><Icon name="keyboard" />Keyboard shortcuts</button>
  <button class="ghost item" class:active={app.view.name === "settings"} onclick={() => (app.view = { name: "settings" })}><Icon name="settings" />Settings</button>

  <div class="foot">
    <span class="small muted">v{app.status?.version} · {app.status?.demo_mode ? "demo mode" : `tier ${app.status?.tier ?? "?"}`}</span>
    <div class="theme" role="radiogroup" aria-label="Appearance">
      {#each THEMES as [p, icon, label] (p)}
        <button role="radio" aria-checked={theme.pref === p} class="ghost" class:on={theme.pref === p} title={label} aria-label={label} onclick={() => theme.set(p)}><Icon name={icon} size={14} /></button>
      {/each}
    </div>
  </div>
</nav>

<style>
  nav { display: flex; flex-direction: column; gap: 4px; padding: 20px 12px 12px; background: var(--sidebar); border-right: 1px solid var(--line); overflow: auto; }
  .brand { font: 500 22px/28px var(--font-display); padding: 0 8px; margin-bottom: 16px; }
  .newrec { width: 100%; height: 36px; }
  .recrow { display: flex; gap: 4px; height: 36px; border-radius: var(--r-md); background: var(--rec-soft); }
  .recrow .live { flex: 1; height: 36px; justify-content: space-between; padding: 0 8px 0 12px; }
  .recrow .icon-only { height: 36px; width: 36px; }
  .recrow .status { color: var(--text); font-size: 13px; }
  .recrow.paused { background: var(--raised); }
  .time { font-size: 13px; color: var(--text-2); }

  .group { margin-top: 24px; }
  .label { font: 500 12px/16px var(--font-ui); color: var(--muted); padding: 0 8px; margin-bottom: 8px; }
  ul { list-style: none; margin: 0; padding: 0; display: flex; flex-direction: column; gap: 2px; }
  .item { width: 100%; height: 32px; padding: 0 8px; justify-content: start; gap: 8px; font-weight: 400; color: var(--text-2); }
  .item .name { flex: 1; text-align: left; overflow: hidden; text-overflow: ellipsis; }
  .item .kind { font-size: 12px; color: var(--muted); }
  .item.active { background: var(--surface); color: var(--text); box-shadow: inset 0 0 0 1px var(--line); }
  .muted-item { color: var(--muted); margin-top: 2px; }
  .add { display: flex; flex-direction: column; gap: 8px; padding: 8px; }

  .proc { display: flex; align-items: center; justify-content: space-between; gap: 8px; padding: 0 0 4px 8px; }
  .proc button { gap: 4px; }
  .foot { display: flex; align-items: center; justify-content: space-between; padding: 8px 4px 0 8px; margin-top: 4px; border-top: 1px solid var(--line); }
  .theme { display: flex; gap: 2px; }
  .theme button { width: 28px; height: 28px; padding: 0; color: var(--muted); }
  .theme button.on { background: var(--surface); color: var(--text); box-shadow: inset 0 0 0 1px var(--line); }
</style>
