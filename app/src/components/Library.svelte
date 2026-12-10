<script lang="ts">
  import { ask, open } from "@tauri-apps/plugin-dialog";
  import { app } from "../lib/app.svelte";
  import { tick } from "svelte";
  import { api, clock, stageName, errText, plural, stateLabel, type SearchHit, type SessionRow, type Workspace } from "../lib/api";
  import Icon from "./Icon.svelte";

  let query = $state("");
  let hits = $state<SearchHit[]>([]);
  let searching = $state(false);
  let timer: ReturnType<typeof setTimeout> | undefined;

  $effect(() => {
    const q = query.trim();
    clearTimeout(timer);
    if (q.length < 3) {
      hits = [];
      return;
    }
    timer = setTimeout(async () => {
      searching = true;
      try {
        hits = await api.search(q);
      } catch (e) {
        app.notify(errText(e), "error");
      } finally {
        searching = false;
      }
    }, 200);
  });

  let searchEl: HTMLInputElement | undefined = $state();

  function focusSearch() {
    searchEl?.focus();
    searchEl?.select();
  }

  // A shortcut pressed on another page asked for this.
  $effect(() => {
    const a = app.libraryAction;
    if (!a) return;
    app.libraryAction = null;
    void tick().then(() => (a === "search" ? focusSearch() : importFiles()));
  });

  async function importFiles() {
    const picked = await open({
      multiple: true,
      filters: [{ name: "Audio or video", extensions: ["wav", "mp3", "m4a", "mp4", "aac", "flac", "ogg", "oga", "opus", "webm", "mov"] }],
    });
    const paths = Array.isArray(picked) ? picked : picked ? [picked] : [];
    if (!paths.length || !app.workspaceId) return;
    app.notify(`Importing ${plural(paths.length, "file")}…`);
    try {
      const ids = await api.importFiles(app.workspaceId, paths);
      await app.refresh();
      app.notify(`Imported ${ids.length} of ${plural(paths.length, "file")}. Transcription has started.`);
    } catch (e) {
      app.notify(errText(e), "error");
    }
  }

  // ---- workspace editing ------------------------------------------------
  let editing = $state(false);
  let wsName = $state("");
  let wsKind = $state<Workspace["kind"]>("course");
  let moveTo = $state("");

  function startEdit() {
    if (!app.workspace) return;
    wsName = app.workspace.name;
    wsKind = app.workspace.kind;
    moveTo = "";
    editing = true;
  }

  async function saveWorkspace(e: SubmitEvent) {
    e.preventDefault();
    if (!app.workspaceId || !wsName.trim()) return;
    try {
      await api.updateWorkspace(app.workspaceId, wsName.trim(), wsKind);
      editing = false;
      await app.refresh();
    } catch (err) {
      app.notify(errText(err), "error");
    }
  }

  async function deleteWorkspace() {
    const ws = app.workspace;
    if (!ws) return;
    const n = app.sessions.length;
    const target = app.workspaces.find((w) => w.id === moveTo);
    const msg = n === 0
      ? `Delete the workspace ${ws.name}?`
      : target
        ? `Delete the workspace ${ws.name} and move its ${plural(n, "recording")} to ${target.name}?`
        : `Delete the workspace ${ws.name} and its ${plural(n, "recording")} permanently? Transcripts, notes and audio are destroyed. This cannot be undone.`;
    if (!(await ask(msg, { title: "Delete workspace", kind: "warning" }))) return;
    try {
      await api.deleteWorkspace(ws.id, target?.id);
      editing = false;
      app.workspaceId = target?.id ?? null;
      await app.refresh();
    } catch (err) {
      app.notify(errText(err), "error");
    }
  }

  // ---- selecting several recordings -------------------------------------
  let selecting = $state(false);
  let picked = $state<Set<string>>(new Set());
  const others = $derived(app.workspaces.filter((w) => w.id !== app.workspaceId));

  function toggle(id: string) {
    const next = new Set(picked);
    if (next.has(id)) next.delete(id);
    else next.add(id);
    picked = next;
  }

  function stopSelecting() {
    selecting = false;
    picked = new Set();
  }

  async function movePicked(ws: string) {
    const target = app.workspaces.find((w) => w.id === ws);
    if (!target || picked.size === 0) return;
    try {
      await api.moveSessions([...picked], ws);
      app.notify(`Moved ${plural(picked.size, "recording")} to ${target.name}.`);
      stopSelecting();
      await app.refresh();
    } catch (err) {
      app.notify(errText(err), "error");
    }
  }

  async function processPickedLater() {
    let n = 0;
    for (const id of picked) {
      const s = app.sessions.find((x) => x.id === id);
      if (s && (s.state === "finalizing" || s.state === "recovering")) {
        try {
          await api.processLater(id);
          n++;
        } catch (err) {
          app.notify(errText(err), "error");
        }
      }
    }
    app.notify(
      n > 0
        ? `Set ${plural(n, "recording")} aside. Open one and press Process now when you want it.`
        : "None of these is waiting to be processed.",
    );
    stopSelecting();
    await app.refresh();
  }

  async function deletePicked() {
    const n = picked.size;
    if (n === 0) return;
    if (!(await ask(`Delete ${plural(n, "recording")} with their transcripts and notes permanently? This cannot be undone.`, { title: "Delete recordings", kind: "warning" }))) return;
    try {
      await api.deleteSessions([...picked]);
      stopSelecting();
      await app.refresh();
    } catch (err) {
      app.notify(errText(err), "error");
    }
  }

  function stateClass(s: SessionRow["state"]) {
    return s === "ready" ? "ok" : s === "needs_attention" ? "danger" : s === "recording" ? "rec" : "warn";
  }

  function date(ms: number) {
    return new Date(ms).toLocaleString(undefined, { dateStyle: "medium", timeStyle: "short" });
  }

  function stateText(s: SessionRow) {
    const p = app.progress[s.id];
    const pausedHere = app.processingPaused && (s.state === "finalizing" || s.state === "recovering");
    const label = pausedHere ? "Paused" : stateLabel(s.state, s.wait);
    if (!p) return label;
    const pct = p.total > 1 ? ` ${Math.round((p.done / p.total) * 100)}%` : "";
    return `${label} · ${stageName(p.stage)}${pct}`;
  }

  function highlight(snippet: string): string {
    // FTS5 marks matches with \u0002 … \u0003; escape everything else.
    const esc = snippet.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;");
    return esc.replace(/\u0002/g, "<mark>").replace(/\u0003/g, "</mark>");
  }
</script>

<header class="head">
  <div>
    <h1>{app.workspace?.name ?? "Library"}</h1>
    <p class="secondary">{plural(app.sessions.length, "recording")}</p>
  </div>
  <div class="row">
    {#if app.workspace}<button class="ghost" onclick={startEdit} aria-expanded={editing}><Icon name="pencil" />Edit workspace</button>{/if}
    {#if app.sessions.length > 0}<button class="ghost" onclick={() => (selecting ? stopSelecting() : (selecting = true))}><Icon name="check" />{selecting ? "Done" : "Select"}</button>{/if}
    <button onclick={importFiles}><Icon name="import" />Import audio or video</button>
  </div>
</header>

{#if editing}
  <form class="panel wsedit" onsubmit={saveWorkspace}>
    <label>Name<input bind:value={wsName} required /></label>
    <label>Type
      <select bind:value={wsKind}>
        <option value="course">Course</option>
        <option value="project">Project</option>
        <option value="personal">Personal</option>
      </select>
    </label>
    <div class="row"><button class="primary" type="submit">Save</button><button type="button" class="ghost" onclick={() => (editing = false)}>Cancel</button></div>
    {#if app.workspaces.length > 1}
      <div class="danger-zone">
        {#if app.sessions.length > 0}
          <label>When deleting, its recordings
            <select bind:value={moveTo}>
              <option value="">are deleted too</option>
              {#each others as w (w.id)}<option value={w.id}>move to {w.name}</option>{/each}
            </select>
          </label>
        {/if}
        <button type="button" class="ghost danger" onclick={deleteWorkspace}><Icon name="trash" />Delete workspace</button>
      </div>
    {/if}
  </form>
{/if}

{#if selecting}
  <div class="selbar" role="toolbar" aria-label="Selected recordings">
    <span class="small">{picked.size} selected</span>
    <button class="ghost sm" onclick={() => (picked = new Set(app.sessions.map((s) => s.id)))}>Select all</button>
    <span class="spacer"></span>
    {#if others.length}
      <select class="sm" disabled={picked.size === 0} onchange={(e) => { const v = (e.target as HTMLSelectElement).value; (e.target as HTMLSelectElement).value = ""; if (v) void movePicked(v); }} aria-label="Move selected">
        <option value="">Move to…</option>
        {#each others as w (w.id)}<option value={w.id}>{w.name}</option>{/each}
      </select>
    {/if}
    <button class="ghost sm" disabled={picked.size === 0} onclick={processPickedLater}>Process later</button>
    <button class="ghost sm danger" disabled={picked.size === 0} onclick={deletePicked}><Icon name="trash" />Delete</button>
  </div>
{/if}

<div class="search">
  <Icon name="search" />
  <input type="search" placeholder="Search transcripts" bind:this={searchEl} bind:value={query} aria-label="Search transcripts" />
</div>

{#if query.trim().length >= 3}
  <section aria-live="polite">
    <p class="count small">{searching ? "Searching" : plural(hits.length, "match", "matches")}</p>
    {#if hits.length}
      <ul class="list">
        {#each hits as h (h.session_id + ":" + h.seg_id)}
          <li>
            <button class="ghost hit" onclick={() => (app.view = { name: "session", id: h.session_id, seekMs: h.start_ms })}>
              <span class="title">{h.session_title}</span>
              <span class="at">{clock(h.start_ms)}</span>
              <!-- eslint-disable-next-line svelte/no-at-html-tags -- escaped above -->
              <span class="snippet">{@html highlight(h.snippet)}</span>
            </button>
          </li>
        {/each}
      </ul>
    {/if}
  </section>
{:else if query.trim().length > 0}
  <p class="count small">Type at least 3 characters</p>
{:else if app.sessions.length === 0}
  <div class="panel empty">
    <h2>No recordings yet</h2>
    <p class="secondary">Record a class or meeting, or import an audio or video file you already have. Everything is transcribed on this computer.</p>
    <div class="row"><button class="rec" onclick={() => (app.view = { name: "record" })}><Icon name="mic" />New recording</button><button onclick={importFiles}><Icon name="import" />Import</button></div>
  </div>
{:else}
  <ul class="list">
    {#each app.sessions as s (s.id)}
      <li class:picked={picked.has(s.id)}>
        <button class="ghost session" class:selecting onclick={() => (selecting ? toggle(s.id) : (app.view = { name: "session", id: s.id }))} aria-pressed={selecting ? picked.has(s.id) : undefined}>
          {#if selecting}<input type="checkbox" checked={picked.has(s.id)} tabindex="-1" aria-hidden="true" />{/if}
          <span class="title">{s.title}</span>
          <span class="meta">{date(s.created_at)}<span class="dot">·</span>{clock(s.duration_ms)}{#each s.tags as t (t)}<span class="tag">{t}</span>{/each}</span>
          <span class="status {stateClass(s.state)}">{stateText(s)}</span>
        </button>
      </li>
    {/each}
  </ul>
{/if}

<style>
  .head { display: flex; align-items: end; justify-content: space-between; gap: 16px; margin-bottom: 24px; }
  .head p { margin-top: 4px; }
  .search { position: relative; margin-bottom: 24px; color: var(--muted); }
  .search :global(.icon) { position: absolute; left: 12px; top: 12px; }
  .search input { height: 40px; padding-left: 36px; }
  .count { color: var(--muted); margin-bottom: 8px; }
  .list { list-style: none; margin: 0; padding: 0; background: var(--surface); border: 1px solid var(--line); border-radius: var(--r-lg); overflow: hidden; box-shadow: var(--shadow); }
  .list li + li { border-top: 1px solid var(--line); }
  .session, .hit { width: 100%; height: auto; border-radius: 0; display: grid; justify-content: stretch; text-align: left; font-weight: 400; gap: 4px 16px; padding: 16px 20px; }
  .session { grid-template-columns: 1fr auto; }
  .session.selecting { grid-template-columns: auto 1fr auto; }
  .session.selecting input { grid-row: 1 / span 2; align-self: center; pointer-events: none; }
  .session.selecting .meta { grid-column: 2; }
  .session.selecting .status { grid-column: 3; }
  li.picked { background: var(--accent-soft); }
  .wsedit { display: flex; flex-wrap: wrap; align-items: end; gap: 16px; margin-bottom: 24px; }
  .wsedit label { display: flex; flex-direction: column; gap: 4px; min-width: 200px; }
  .danger-zone { display: flex; align-items: end; gap: 12px; margin-left: auto; }
  .selbar { display: flex; align-items: center; gap: 8px; margin-bottom: 12px; padding: 8px 12px; border: 1px solid var(--line); border-radius: var(--r-md); background: var(--surface); }
  .selbar .spacer { flex: 1; }
  .selbar select { width: auto; }
  .session .meta { grid-column: 1; }
  .session .status { grid-row: 1 / span 2; grid-column: 2; }
  .hit { grid-template-columns: 1fr auto; }
  .hit .snippet { grid-column: 1 / -1; }
  .title { font-size: 15px; line-height: 22px; font-weight: 500; color: var(--text); }
  .meta { display: flex; align-items: center; gap: 6px; flex-wrap: wrap; font-size: 13px; color: var(--muted); }
  .dot { color: var(--line-strong); }
  .meta .tag { margin-left: 4px; }
  .at { font-size: 13px; color: var(--accent); }
  .snippet { font: 15px/24px var(--font-text); color: var(--text-2); }
  .snippet :global(mark) { background: var(--accent-soft); color: var(--text); border-radius: 2px; padding: 0 2px; }
  .empty { max-width: 560px; display: flex; flex-direction: column; gap: 12px; }
  .empty .row { margin-top: 8px; }
</style>
