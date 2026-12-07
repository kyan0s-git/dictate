<script lang="ts">
  import { onDestroy, onMount, tick } from "svelte";
  import { ask, save } from "@tauri-apps/plugin-dialog";
  import { app } from "../lib/app.svelte";
  import { api, clock, errText, isSideTalk, speakerName, STATE_LABEL, type ExportFormat, type SessionDetail } from "../lib/api";

  let { id, seekMs }: { id: string; seekMs?: number } = $props();

  let d = $state<SessionDetail | null>(null);
  let error = $state<string | null>(null);
  let audioUrl = $state<string | null>(null);
  let audioEl: HTMLAudioElement | undefined = $state();
  let nowMs = $state(0);
  let templates = $state<[string, string][]>([]);
  let editingTitle = $state(false);
  let titleDraft = $state("");
  let tagsDraft = $state("");
  let tab = $state<"notes" | "transcript">("notes");

  const busy = $derived(d ? ["finalizing", "recovering", "recording", "paused"].includes(d.session.state) : false);
  const progress = $derived(app.progress[id]);
  const speakers = $derived.by(() => {
    const set = new Set<number>();
    for (const s of d?.transcript?.segments ?? []) if (s.speaker !== null) set.add(s.speaker);
    return [...set].sort((a, b) => a - b);
  });
  const activeSeg = $derived(d?.transcript?.segments.find((s) => nowMs >= s.start_ms && nowMs < s.end_ms)?.id ?? null);

  async function load() {
    try {
      d = await api.sessionDetail(id);
      titleDraft = d.session.title;
      tagsDraft = d.session.tags.join(", ");
      if (!d.note) tab = "transcript";
    } catch (e) {
      error = errText(e);
    }
  }

  async function loadAudio() {
    if (audioUrl || !d || busy) return;
    try {
      const buf = await api.sessionAudio(id);
      audioUrl = URL.createObjectURL(new Blob([buf], { type: "audio/wav" }));
    } catch {
      /* audio may have been purged by retention */
    }
  }

  onMount(async () => {
    templates = await api.listTemplates();
    await load();
    await loadAudio();
    if (seekMs !== undefined) {
      tab = "transcript";
      await tick();
      seek(seekMs);
    }
  });

  onDestroy(() => {
    if (audioUrl) URL.revokeObjectURL(audioUrl);
  });

  // Reload when processing for this session finishes.
  let wasBusy = false;
  $effect(() => {
    const b = !!progress || busy;
    if (wasBusy && !progress) void load().then(loadAudio);
    wasBusy = b;
  });

  function seek(ms: number) {
    if (audioEl) {
      audioEl.currentTime = ms / 1000;
      void audioEl.play().catch(() => {});
    }
    const seg = d?.transcript?.segments.find((s) => ms >= s.start_ms && ms < s.end_ms) ?? d?.transcript?.segments.find((s) => s.start_ms >= ms);
    if (seg) document.getElementById(`seg-${seg.id}`)?.scrollIntoView({ block: "center", behavior: "smooth" });
  }

  function cite(segId: number) {
    const s = d?.transcript?.segments.find((x) => x.id === segId);
    if (!s) return;
    tab = "transcript";
    void tick().then(() => seek(s.start_ms));
  }

  async function saveTitle() {
    editingTitle = false;
    if (!d || titleDraft.trim() === d.session.title) return;
    await api.renameSession(id, titleDraft);
    await load();
    await app.refresh();
  }

  async function saveTags() {
    const tags = tagsDraft.split(",").map((t) => t.trim()).filter(Boolean);
    await api.setTags(id, tags);
    await app.refresh();
  }

  async function renameSpeaker(label: number) {
    if (!d) return;
    const name = prompt("Name for this speaker", speakerName(d, label));
    if (!name?.trim()) return;
    await api.renameSpeaker(id, label, name.trim());
    await load();
  }

  const isLecture = $derived(d ? (d.template ?? d.note?.template) === "lecture" : false);

  async function changeTeacher(e: Event) {
    const label = Number((e.target as HTMLSelectElement).value);
    try {
      await api.setTeacher(id, label);
      await load();
      app.notify("Regenerating notes…");
    } catch (err) {
      app.notify(errText(err), "error");
    }
  }

  async function changeTemplate(e: Event) {
    const t = (e.target as HTMLSelectElement).value;
    try {
      await api.setTemplate(id, t);
      await load();
      app.notify("Regenerating notes…");
    } catch (err) {
      app.notify(errText(err), "error");
    }
  }

  async function retry(from: string) {
    try {
      await api.rerun(id, from);
      await load();
    } catch (err) {
      app.notify(errText(err), "error");
    }
  }

  async function exportAs(format: ExportFormat) {
    if (!d) return;
    const ext = { markdown: "md", txt: "txt", srt: "srt", vtt: "vtt", json: "json" }[format];
    const path = await save({ defaultPath: `${d.session.title}.${ext}`, filters: [{ name: format.toUpperCase(), extensions: [ext] }] });
    if (!path) return;
    try {
      await api.exportSession(id, format, path);
      app.notify("Exported. The exported file is not encrypted.");
    } catch (err) {
      app.notify(errText(err), "error");
    }
  }

  async function remove() {
    const ok = await ask("Delete this recording, its transcript and notes permanently? This cannot be undone.", { title: "Delete recording", kind: "warning" });
    if (!ok) return;
    await api.deleteSession(id);
    await app.refresh();
    app.view = { name: "library" };
  }

  function confClass(c: number) {
    return c < 0.5 ? "low" : c < 0.75 ? "mid" : "";
  }
</script>

{#if error}
  <p role="alert">{error}</p>
{:else if !d}
  <p class="muted">Loading…</p>
{:else}
  <header class="stack">
    <div class="row">
      <button class="ghost" onclick={() => (app.view = { name: "library" })} aria-label="Back to library">←</button>
      {#if editingTitle}
        <input class="title-in" bind:value={titleDraft} onblur={saveTitle} onkeydown={(e) => e.key === "Enter" && saveTitle()} aria-label="Title" />
      {:else}
        <h1><button class="ghost title" onclick={() => (editingTitle = true)} title="Rename">{d.session.title}</button></h1>
      {/if}
      <span class="chip">{STATE_LABEL[d.session.state]}</span>
      <span class="spacer"></span>
      <select onchange={(e) => { const v = (e.target as HTMLSelectElement).value as ExportFormat; (e.target as HTMLSelectElement).value = ""; if (v) void exportAs(v); }} disabled={!d.transcript} aria-label="Export">
        <option value="">Export…</option>
        <option value="markdown">Notes + transcript (Markdown)</option>
        <option value="txt">Transcript (text)</option>
        <option value="srt">Subtitles (SRT)</option>
        <option value="vtt">Subtitles (WebVTT)</option>
        <option value="json">Data (JSON)</option>
      </select>
      <button class="danger" onclick={remove}>Delete</button>
    </div>
    <div class="row wrap small muted">
      <span>{clock(d.session.duration_ms)}</span>
      {#if d.session.language}<span>· {d.session.language}</span>{/if}
      {#if d.transcript}<span>· {d.transcript.model_ids.join(", ")}</span>{/if}
      <label class="inline">· Tags <input class="tags" bind:value={tagsDraft} onblur={saveTags} placeholder="comma, separated" /></label>
    </div>
  </header>

  {#if busy || progress}
    <div class="panel stack processing" aria-live="polite">
      <strong>Processing{progress ? `: ${progress.stage}` : "…"}</strong>
      {#if progress && progress.total > 1}
        <div class="bar"><div style="width: {Math.round((progress.done / progress.total) * 100)}%"></div></div>
      {/if}
      <p class="muted small">You can close this window; processing continues and resumes after a restart.</p>
    </div>
  {/if}

  {#if d.session.state === "needs_attention"}
    <div class="panel stack" role="alert">
      <strong>Processing did not finish.</strong>
      <p class="small">{d.jobs.filter((j) => j.status === "failed").map((j) => `${j.stage} (${j.error_code ?? "error"})`).join(", ") || "A step failed."}</p>
      <div class="row"><button class="primary" onclick={() => retry("asr")}>Retry</button></div>
    </div>
  {/if}

  {#if audioUrl}
    <audio bind:this={audioEl} src={audioUrl} controls ontimeupdate={() => (nowMs = (audioEl?.currentTime ?? 0) * 1000)}></audio>
  {/if}

  {#if speakers.length > 0}
    <div class="row wrap speakers">
      <span class="small muted">Speakers:</span>
      {#each speakers as s (s)}
        <button class="chip" onclick={() => renameSpeaker(s)} title="Rename speaker">{speakerName(d, s)} ✎</button>
      {/each}
      {#if isLecture && speakers.length > 1}
        <label class="small muted" title="Who is teaching. Everyone else is a classmate: their short side remarks are left out of the notes; questions, answers and longer contributions such as a presentation are kept.">
          Teacher
          <select value={d.roles?.teacher ?? ""} onchange={changeTeacher} disabled={busy}>
            {#if !d.roles}<option value="" disabled>Choose…</option>{/if}
            {#each speakers as s (s)}<option value={s}>{speakerName(d, s)}</option>{/each}
          </select>
        </label>
      {/if}
      {#if d.markers.length}
        <span class="small muted">· Bookmarks:</span>
        {#each d.markers as [ms, label], i (i)}<button class="chip" onclick={() => { tab = "transcript"; void tick().then(() => seek(ms)); }}>{label} {clock(ms)}</button>{/each}
      {/if}
    </div>
  {/if}

  <div class="tabs" role="tablist">
    <button role="tab" aria-selected={tab === "notes"} class:sel={tab === "notes"} onclick={() => (tab = "notes")}>Notes</button>
    <button role="tab" aria-selected={tab === "transcript"} class:sel={tab === "transcript"} onclick={() => (tab = "transcript")}>
      Transcript {#if d.transcript_kind === "live"}<span class="chip warn">provisional</span>{/if}
    </button>
  </div>

  {#if tab === "notes"}
    <section class="panel stack" role="tabpanel">
      {#if d.note}
        <div class="row">
          <span class="small muted">Generated by {d.note.body.generator === "extractive" ? "extractive summary (no language model)" : d.note.body.generator}</span>
          <span class="spacer"></span>
          <label class="inline small">Template
            <select value={d.template ?? d.note.template} onchange={changeTemplate} disabled={busy}>
              {#each templates as [tid, name] (tid)}<option value={tid}>{name}</option>{/each}
            </select>
          </label>
        </div>
        {#if d.note.body.title}<h2>{d.note.body.title}</h2>{/if}
        <p>{d.note.body.summary}</p>
        {#if (d.note.body.summary_dropped ?? 0) + d.note.body.dropped_unsupported > 0}
          <p class="small muted">Removed as not supported by the transcript: {d.note.body.dropped_unsupported} note item(s), {d.note.body.summary_dropped ?? 0} summary sentence(s).</p>
        {/if}
        {#each d.note.body.sections.filter((s) => s.items.length) as sec (sec.key)}
          <h3>{sec.title}</h3>
          <ul>
            {#each sec.items as it, i (i)}
              <li class:unverified={!it.verified}>
                {it.text}
                {#each it.citations.slice(0, 3) as c (c)}
                  <button class="cite" onclick={() => cite(c)} title="Show in transcript">[{clock(d.transcript?.segments.find((s) => s.id === c)?.start_ms ?? 0)}]</button>
                {/each}
                {#if !it.verified}<span class="chip warn" title="Could not be matched to the transcript; check it">unverified</span>{/if}
              </li>
            {/each}
          </ul>
        {/each}
      {:else}
        <p class="muted">{busy ? "Notes will appear when processing finishes." : "No notes yet."}</p>
      {/if}
    </section>
  {:else}
    <section class="panel transcript" role="tabpanel">
      {#if d.transcript}
        {#each d.transcript.segments as s (s.id)}
          <div class="seg" id="seg-{s.id}" class:active={activeSeg === s.id} class:aside={isSideTalk(d, s.id)} title={isSideTalk(d, s.id) ? "A classmate's side remark: kept in the transcript, left out of the lecture notes" : undefined}>
            <button class="ghost ts small muted" onclick={() => seek(s.start_ms)}>{clock(s.start_ms)}</button>
            <div>
              <strong class="spk">{speakerName(d, s.speaker)}</strong>
              <p>
                {#each s.words as w, i (i)}<span class="w {confClass(w.confidence)}" class:ov={w.overlap} title={w.confidence < 0.75 ? `Low confidence (${Math.round(w.confidence * 100)}%)` : undefined}>{w.text}</span>{" "}{/each}
              </p>
            </div>
          </div>
        {/each}
        {#each d.transcript.gaps as [a, b], i (i)}
          <p class="small muted">Audio {clock(a)}–{clock(b)} could not be transcribed.</p>
        {/each}
      {:else}
        <p class="muted">{busy ? "The transcript will appear when processing finishes." : "No transcript."}</p>
      {/if}
    </section>
  {/if}
{/if}

<style>
  header { margin-bottom: 12px; }
  h1 { margin: 0; }
  .title { font-size: 1.35rem; font-weight: 700; padding: 0 4px; }
  .title-in { font-size: 1.2rem; min-width: 320px; }
  .tags { padding: 2px 6px; width: 220px; }
  .processing { margin-bottom: 12px; }
  audio { width: 100%; margin: 8px 0; }
  .speakers { margin: 4px 0 12px; }
  .tabs { display: flex; gap: 4px; margin-bottom: 8px; }
  .tabs button { border: none; background: transparent; border-bottom: 2px solid transparent; border-radius: 0; }
  .tabs .sel { border-bottom-color: var(--accent); font-weight: 600; }
  .cite { border: none; background: none; color: var(--accent); padding: 0 2px; font-size: 12px; }
  .unverified { color: var(--muted); }
  .transcript { display: flex; flex-direction: column; gap: 10px; }
  .seg { display: grid; grid-template-columns: 64px 1fr; gap: 8px; padding: 4px; border-radius: 6px; }
  .seg.active { background: var(--chip); }
  .seg.aside { opacity: 0.6; }
  .seg p { margin: 0; }
  .spk { font-size: 12px; }
  .w.mid { text-decoration: underline dotted var(--warn); }
  .w.low { text-decoration: underline wavy var(--danger); }
  .w.ov { font-style: italic; }
</style>
