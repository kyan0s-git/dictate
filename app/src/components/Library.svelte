<script lang="ts">
  import { open } from "@tauri-apps/plugin-dialog";
  import { app } from "../lib/app.svelte";
  import { api, clock, stageName, errText, plural, stateLabel, type SearchHit, type SessionRow } from "../lib/api";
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

  function stateClass(s: SessionRow["state"]) {
    return s === "ready" ? "ok" : s === "needs_attention" ? "danger" : s === "recording" ? "rec" : "warn";
  }

  function date(ms: number) {
    return new Date(ms).toLocaleString(undefined, { dateStyle: "medium", timeStyle: "short" });
  }

  function stateText(s: SessionRow) {
    const p = app.progress[s.id];
    if (!p) return stateLabel(s.state, s.wait);
    const pct = p.total > 1 ? ` ${Math.round((p.done / p.total) * 100)}%` : "";
    return `${stateLabel(s.state, s.wait)} · ${stageName(p.stage)}${pct}`;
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
  <button onclick={importFiles}><Icon name="import" />Import audio or video</button>
</header>

<div class="search">
  <Icon name="search" />
  <input type="search" placeholder="Search transcripts" bind:value={query} aria-label="Search transcripts" />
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
      <li>
        <button class="ghost session" onclick={() => (app.view = { name: "session", id: s.id })}>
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
