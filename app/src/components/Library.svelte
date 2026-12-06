<script lang="ts">
  import { open } from "@tauri-apps/plugin-dialog";
  import { app } from "../lib/app.svelte";
  import { api, clock, errText, STATE_LABEL, type SearchHit, type SessionRow } from "../lib/api";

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
    app.notify(`Importing ${paths.length} file(s)…`);
    try {
      const ids = await api.importFiles(app.workspaceId, paths);
      await app.refresh();
      app.notify(`Imported ${ids.length} of ${paths.length}. Transcription has started.`);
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

  function highlight(snippet: string): string {
    // FTS5 marks matches with \u0002 … \u0003; escape everything else.
    const esc = snippet.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;");
    return esc.replace(/\u0002/g, "<mark>").replace(/\u0003/g, "</mark>");
  }
</script>

<header class="row">
  <h1>{app.workspace?.name ?? "Library"}</h1>
  <span class="spacer"></span>
  <button onclick={importFiles}>Import audio or video…</button>
</header>

<div class="search">
  <input type="search" placeholder="Search all transcripts (3+ characters)" bind:value={query} aria-label="Search transcripts" />
</div>

{#if query.trim().length >= 3}
  <section aria-live="polite">
    <h2 class="muted small">{searching ? "Searching…" : `${hits.length} result(s)`}</h2>
    <ul class="list">
      {#each hits as h (h.session_id + ":" + h.seg_id)}
        <li>
          <button class="ghost hit" onclick={() => (app.view = { name: "session", id: h.session_id, seekMs: h.start_ms })}>
            <strong>{h.session_title}</strong> <span class="muted small">{clock(h.start_ms)}</span>
            <!-- eslint-disable-next-line svelte/no-at-html-tags -- escaped above -->
            <span class="snippet">{@html highlight(h.snippet)}</span>
          </button>
        </li>
      {/each}
    </ul>
  </section>
{:else if app.sessions.length === 0}
  <div class="panel empty">
    <h2>No recordings yet</h2>
    <p class="muted">Start a recording, or import an existing audio or video file.</p>
    <div class="row"><button class="rec" onclick={() => (app.view = { name: "record" })}>● New recording</button><button onclick={importFiles}>Import…</button></div>
  </div>
{:else}
  <ul class="list">
    {#each app.sessions as s (s.id)}
      <li>
        <button class="ghost session" onclick={() => (app.view = { name: "session", id: s.id })}>
          <span class="title">{s.title}</span>
          <span class="meta muted small">{date(s.created_at)} · {clock(s.duration_ms)}{s.tags.length ? " · " + s.tags.join(", ") : ""}</span>
          <span class="chip {stateClass(s.state)}">
            {STATE_LABEL[s.state]}
            {#if app.progress[s.id]}
              — {app.progress[s.id]?.stage}
              {#if (app.progress[s.id]?.total ?? 0) > 1}{Math.round(((app.progress[s.id]?.done ?? 0) / (app.progress[s.id]?.total ?? 1)) * 100)}%{/if}
            {/if}
          </span>
        </button>
      </li>
    {/each}
  </ul>
{/if}

<style>
  header { margin-bottom: 12px; }
  .search input { width: 100%; padding: 8px 12px; margin-bottom: 16px; }
  .list { list-style: none; margin: 0; padding: 0; display: flex; flex-direction: column; gap: 4px; }
  .session, .hit { width: 100%; text-align: left; display: grid; gap: 2px 12px; padding: 10px 12px; border-radius: var(--radius); }
  .session { grid-template-columns: 1fr auto; }
  .session .meta { grid-column: 1; }
  .session .chip { grid-row: 1 / span 2; grid-column: 2; align-self: center; }
  .session:hover, .hit:hover { background: var(--panel); }
  .title { font-weight: 600; }
  .snippet :global(mark) { background: color-mix(in srgb, var(--accent) 25%, transparent); color: inherit; border-radius: 3px; }
  .empty { max-width: 520px; }
</style>
