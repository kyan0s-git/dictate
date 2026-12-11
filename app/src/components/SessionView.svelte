<script lang="ts">
  import { onDestroy, onMount, tick } from "svelte";
  import { ask, save } from "@tauri-apps/plugin-dialog";
  import { app } from "../lib/app.svelte";
  import { onShortcut } from "../lib/shortcuts";
  import { api, clock, duration, stageName, errText, isKeptOut, languageName, plural, speakerName, speakerPriority, stateLabel, type ExportFormat, type SessionDetail, type SpeakerPriority } from "../lib/api";
  import Icon from "./Icon.svelte";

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

  const busy = $derived(d ? ["finalizing", "recovering", "recording", "paused", "waiting"].includes(d.session.state) : false);
  const queued = $derived(d ? ["finalizing", "recovering"].includes(d.session.state) : false);
  const progress = $derived(app.progress[id]);
  const procLabel = $derived(
    !queued || !app.processingPaused ? "Processing" : app.pausedJobs[id] ? "Paused" : progress ? "Pausing…" : "Processing paused",
  );
  const energy = $derived(d?.energy?.complete ? d.energy : null);
  // The library list follows queue events; reload when this session moves.
  // Only a change in the row triggers a reload, so a detail that disagrees
  // with the row (a stale field) cannot reload forever.
  let seenRow = "";
  $effect(() => {
    const row = app.sessions.find((s) => s.id === id);
    if (!row || !d) return;
    const key = `${row.state}|${row.wait ?? ""}`;
    if (key === seenRow) return;
    const first = seenRow === "";
    seenRow = key;
    const wait = d.session.state === "waiting" ? (d.wait ?? "") : "";
    if (!first || row.state !== d.session.state || (row.wait ?? "") !== wait) void load();
  });

  async function processNow() {
    try {
      await api.processNow(id);
      app.notify("Processing starts as soon as the recording ahead of it is done.");
      await app.refresh();
    } catch (e) {
      app.notify(errText(e), "error");
    }
  }

  async function processLater() {
    try {
      await api.processLater(id);
      app.notify("Set aside until you press Process now.");
      await app.refresh();
      await load();
    } catch (e) {
      app.notify(errText(e), "error");
    }
  }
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

  // Play the cleaned-up copy (remembered across sessions).
  let cleanAudio = $state(localStorage.getItem("dictate.cleanAudio") !== "false");

  async function loadAudio() {
    if (audioUrl || !d || busy) return;
    try {
      const buf = await api.sessionAudio(id, cleanAudio && d.clean_audio);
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

  async function toggleClean() {
    cleanAudio = !cleanAudio;
    localStorage.setItem("dictate.cleanAudio", String(cleanAudio));
    const at = audioEl?.currentTime ?? 0;
    const playing = audioEl ? !audioEl.paused : false;
    if (audioUrl) URL.revokeObjectURL(audioUrl);
    audioUrl = null;
    await loadAudio();
    await tick();
    if (audioEl) {
      audioEl.currentTime = at;
      if (playing) void audioEl.play();
    }
  }

  // ---- correcting a word everywhere ---------------------------------------
  let fixing = $state(false);
  let fixFind = $state("");
  let fixReplace = $state("");
  let fixRemember = $state(true);

  function openFix() {
    const sel = window.getSelection()?.toString().trim() ?? "";
    fixFind = sel.length > 0 && sel.length < 60 ? sel : "";
    fixReplace = "";
    fixing = true;
  }

  async function applyFix(e: SubmitEvent) {
    e.preventDefault();
    if (!fixFind.trim() || !fixReplace.trim()) return;
    try {
      const n = await api.replaceInSession(id, fixFind, fixReplace, fixRemember);
      app.notify(n === 0 ? `"${fixFind}" was not found.` : `Replaced ${plural(n, "time")}.${fixRemember ? " Remembered for this workspace." : ""}`);
      if (n > 0) {
        fixing = false;
        await load();
      }
    } catch (err) {
      app.notify(errText(err), "error");
    }
  }

  function nudge(secs: number) {
    if (!audioEl) return;
    audioEl.currentTime = Math.max(0, Math.min(audioEl.duration || Infinity, audioEl.currentTime + secs));
  }

  $effect(() => {
    const offs = [
      onShortcut("play", () => {
        if (!audioEl) return;
        if (audioEl.paused) void audioEl.play();
        else audioEl.pause();
      }),
      onShortcut("back5", () => nudge(-5)),
      onShortcut("fwd5", () => nudge(5)),
      onShortcut("back", () => {
        if (editingTitle) return;
        app.view = { name: "library" };
      }),
    ];
    return () => offs.forEach((off) => off());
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

  const PRIORITIES: [SpeakerPriority, string, string][] = [
    ["focus", "Main speaker", "The notes centre on them. Others' short side remarks are left out; questions, answers and longer contributions stay in."],
    ["normal", "Normal", "Counts like everyone else."],
    ["leave_out", "Leave out of notes", "Kept in the transcript, never in the notes. For a TV or a conversation nearby."],
  ];
  let speakerMenu = $state<number | null>(null);

  async function setPriority(label: number, p: SpeakerPriority) {
    speakerMenu = null;
    if (!d || speakerPriority(d, label) === p) return;
    try {
      await api.setSpeakerPriority(id, label, p);
      await load();
      app.notify("Regenerating notes…");
    } catch (err) {
      app.notify(errText(err), "error");
    }
  }

  function closeSpeakerMenu(e: Event) {
    if (speakerMenu !== null && !(e.target as Element | null)?.closest?.(".spk-chip")) speakerMenu = null;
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

  // How many people speak: "" = let Dictate work it out.
  let speakerCount = $state("");
  $effect(() => {
    void api.getSettings([`speakers:${id}`]).then((s) => (speakerCount = s[`speakers:${id}`] ?? ""));
  });

  async function changeSpeakers(e: Event) {
    const v = (e.target as HTMLSelectElement).value;
    try {
      await api.setSetting(`speakers:${id}`, v);
      speakerCount = v;
      await api.rerun(id, "diarize");
      await load();
      app.notify("Finding speakers again…");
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

  async function moveTo(ws: string) {
    const target = app.workspaces.find((w) => w.id === ws);
    if (!target) return;
    try {
      await api.moveSessions([id], ws);
      app.workspaceId = ws;
      await app.refresh();
      app.notify(`Moved to ${target.name}.`);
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

  function stateClass(st: SessionDetail["session"]["state"]) {
    return st === "ready" ? "ok" : st === "needs_attention" ? "danger" : st === "recording" ? "rec" : "warn";
  }

  function when(ms: number | null) {
    return ms ? new Date(ms).toLocaleString(undefined, { dateStyle: "medium", timeStyle: "short" }) : "";
  }

  function confClass(c: number) {
    return c < 0.5 ? "low" : c < 0.75 ? "mid" : "";
  }
</script>

<svelte:window onclick={closeSpeakerMenu} onkeydown={(e) => e.key === "Escape" && (speakerMenu = null)} />

{#if error}
  <p role="alert">{error}</p>
{:else if !d}
  <p class="muted">Loading</p>
{:else}
  <button class="ghost back sm" onclick={() => (app.view = { name: "library" })}><Icon name="arrow-left" />{app.workspace?.name ?? "Library"}</button>

  <header class="head">
    <div class="titles">
      {#if editingTitle}
        <!-- svelte-ignore a11y_autofocus -->
        <input class="title-in" bind:value={titleDraft} onblur={saveTitle} onkeydown={(e) => e.key === "Enter" && saveTitle()} aria-label="Title" autofocus />
      {:else}
        <h1><button class="title" onclick={() => (editingTitle = true)} title="Rename">{d.session.title}</button></h1>
      {/if}
      <p class="meta">
        <span class="status {stateClass(d.session.state)}">{queued && app.processingPaused ? "Paused" : stateLabel(d.session.state, d.wait)}</span>
        <span>{when(d.session.started_at ?? d.session.created_at)}</span>
        <span>{clock(d.session.duration_ms)}</span>
        {#if d.session.language}<span>{languageName(d.session.language)}</span>{/if}
      </p>
    </div>
    <div class="actions">
      <label class="export" title="Export">
        <span class="sr-only">Export</span>
        <Icon name="export" />
        <select onchange={(e) => { const v = (e.target as HTMLSelectElement).value as ExportFormat; (e.target as HTMLSelectElement).value = ""; if (v) void exportAs(v); }} disabled={!d.transcript}>
          <option value="">Export</option>
          <option value="markdown">Notes and transcript (Markdown)</option>
          <option value="txt">Transcript (text)</option>
          <option value="srt">Subtitles (SRT)</option>
          <option value="vtt">Subtitles (WebVTT)</option>
          <option value="json">Data (JSON)</option>
        </select>
      </label>
      {#if app.workspaces.length > 1}
        <label class="export" title="Move to another workspace">
          <span class="sr-only">Move to</span>
          <Icon name="folder" />
          <select onchange={(e) => { const v = (e.target as HTMLSelectElement).value; (e.target as HTMLSelectElement).value = ""; if (v) void moveTo(v); }}>
            <option value="">Move</option>
            {#each app.workspaces.filter((w) => w.id !== d?.session.workspace_id) as w (w.id)}<option value={w.id}>{w.name}</option>{/each}
          </select>
        </label>
      {/if}
      <button class="ghost danger" onclick={remove}><Icon name="trash" />Delete</button>
    </div>
  </header>

  {#if d.session.state === "waiting"}
    <div class="panel notice row-notice" aria-live="polite">
      <div>
        <strong>{d.wait === "later" ? "Set aside to process later" : "Waiting for power"}</strong>
        <p class="small muted">
          {d.wait === "later" ? "Saved. Finished steps are kept." : "Starts when plugged in (Settings → Power)."}
        </p>
      </div>
      <button class="primary" onclick={processNow}>Process now</button>
    </div>
  {:else if busy || progress}
    <div class="panel notice" aria-live="polite" title="You can close this window; processing continues and resumes after a restart.">
      <div class="row-notice">
        <strong>{procLabel}{progress ? `: ${stageName(progress.stage)}` : ""}</strong>
        {#if queued}
          <div class="row">
            {#if app.processingPaused}
              <button class="primary sm" onclick={() => app.setProcessingPaused(false)}><Icon name="play" size={14} />Resume</button>
            {:else}
              <button class="ghost sm" onclick={() => app.setProcessingPaused(true)} title="Pause all processing; it picks up exactly where it stopped"><Icon name="pause" size={14} />Pause</button>
            {/if}
            <button class="ghost sm" onclick={processLater} title="Stop now and wait until you press Process now. Finished steps are kept.">Process later</button>
          </div>
        {/if}
      </div>
      {#if progress && progress.total > 1}
        <div class="bar" class:held={app.processingPaused}><div style="width: {Math.round((progress.done / progress.total) * 100)}%"></div></div>
      {/if}
      {#if procLabel === "Pausing…"}
        <p class="small muted" title="Speaker detection and note writing finish the part they are on first.">Stopping at the next safe point.</p>
      {:else if app.processingPaused}
        <p class="small muted" title="Pausing applies to all recordings, and lasts across restarts.">Resumes exactly where it stopped.</p>
      {/if}
    </div>
  {/if}

  {#if d.session.state === "needs_attention"}
    <div class="panel notice" role="alert">
      <strong>Processing did not finish</strong>
      <p class="small secondary">{d.jobs.filter((j) => j.status === "failed").map((j) => `${stageName(j.stage)} (${j.error_code ?? "error"})`).join(", ") || "A step failed."}</p>
      <div><button class="primary" onclick={() => retry("asr")}>Try again</button></div>
    </div>
  {/if}

  <dl class="facts">
    {#if speakers.length > 0}
      <dt>Speakers</dt>
      <dd>
        {#each speakers as s (s)}
          {@const p = speakerPriority(d, s)}
          <div class="spk-chip">
            <button
              class="sm speaker"
              class:focus={p === "focus"}
              class:out={p === "leave_out"}
              aria-haspopup="menu"
              aria-expanded={speakerMenu === s}
              title={p === "normal" ? "Rename, or choose how much they count in the notes" : PRIORITIES.find(([v]) => v === p)?.[2]}
              onclick={() => (speakerMenu = speakerMenu === s ? null : s)}
            >
              {#if p === "focus"}<Icon name="star" size={12} />{:else if p === "leave_out"}<Icon name="eye-off" size={12} />{/if}
              {speakerName(d, s)}<Icon name="chevron-down" size={12} />
            </button>
            {#if speakerMenu === s}
              <div class="menu" role="menu">
                <button role="menuitem" onclick={() => { speakerMenu = null; void renameSpeaker(s); }}><Icon name="pencil" size={14} />Rename…</button>
                {#if speakers.length > 1}
                  <hr />
                  {#each PRIORITIES as [v, label, hint] (v)}
                    <button role="menuitemradio" aria-checked={p === v} title={hint} disabled={busy} onclick={() => setPriority(s, v)}>
                      <span class="tick">{#if p === v}<Icon name="check" size={14} />{/if}</span>{label}
                    </button>
                  {/each}
                {/if}
              </div>
            {/if}
          </div>
        {/each}
      </dd>
    {/if}
    {#if d.markers.length}
      <dt>Bookmarks</dt>
      <dd>
        {#each d.markers as [ms, label], i (i)}
          <button class="sm" onclick={() => { tab = "transcript"; void tick().then(() => seek(ms)); }}><Icon name="bookmark" size={12} />{label}<span class="mark">{clock(ms)}</span></button>
        {/each}
      </dd>
    {/if}
    {#if energy}
      <dt>Processing</dt>
      <dd class="energy">
        <span>Took {duration(energy.stages.reduce((a, s) => a + s.wall_ms, 0))}, using {duration(energy.stages.reduce((a, s) => a + s.cpu_ms, 0))} of CPU time; transcribed on {energy.asr_hardware === "neural_engine" ? "the Neural Engine" : "the CPU"}{energy.profile === "low_power" ? ", low-power cores" : ""}</span>
        {#if energy.asr_note}<span class="hint">{energy.asr_note}</span>{/if}
      </dd>
    {/if}
    <dt><label for="tags-in">Tags</label></dt>
    <dd><input id="tags-in" class="tags sm" bind:value={tagsDraft} onblur={saveTags} placeholder="Comma separated" /></dd>
  </dl>

  {#if audioUrl}
    <div class="player">
      <audio bind:this={audioEl} src={audioUrl} controls ontimeupdate={() => (nowMs = (audioEl?.currentTime ?? 0) * 1000)}></audio>
      {#if d.clean_audio}
        <label class="inline small" title="Less background noise and even levels. The transcript always uses the original.">
          <input type="checkbox" checked={cleanAudio} onchange={toggleClean} /> Clean up audio
        </label>
      {/if}
    </div>
  {/if}

  <div class="tabs" role="tablist">
    <button role="tab" class="ghost" aria-selected={tab === "notes"} class:sel={tab === "notes"} onclick={() => (tab = "notes")}>Notes</button>
    <button role="tab" class="ghost" aria-selected={tab === "transcript"} class:sel={tab === "transcript"} onclick={() => (tab = "transcript")}>
      Transcript{#if d.transcript_kind === "live"}<span class="tag warn">Provisional</span>{/if}
    </button>
    <span class="spacer"></span>
    {#if tab === "notes" && d.note}
      <label class="inline small template">Template
        <select class="sm" value={d.template ?? d.note.template} onchange={changeTemplate} disabled={busy}>
          {#each templates as [tid, name] (tid)}<option value={tid}>{name}</option>{/each}
        </select>
      </label>
    {/if}
    {#if tab === "transcript" && d.transcript}
      <span class="small muted model-id">{d.transcript.model_ids.join(", ")}</span>
      <label class="inline small template">Speakers
        <select class="sm" value={speakerCount} onchange={changeSpeakers} disabled={busy} title="Tell Dictate how many people speak if it guessed wrong">
          <option value="">Automatic</option>
          {#each [1, 2, 3, 4, 5, 6, 7, 8, 10, 12] as n (n)}<option value={String(n)}>{n}</option>{/each}
        </select>
      </label>
    {/if}
    {#if d.transcript}
      <button class="ghost sm" onclick={openFix} disabled={busy} aria-expanded={fixing} title="Correct a word everywhere in this recording"><Icon name="pencil" />Correct a word</button>
    {/if}
  </div>

  {#if fixing}
    <form class="panel fixbar" onsubmit={applyFix}>
      <label>Wrong<input bind:value={fixFind} placeholder="IEA" required /></label>
      <label>Right<input bind:value={fixReplace} placeholder="IAEA" required /></label>
      <label class="inline small" title="Also corrects future recordings in this workspace (Settings → Vocabulary)"><input type="checkbox" bind:checked={fixRemember} /> Remember for {app.workspace?.name ?? "this workspace"}</label>
      <div class="row"><button class="primary" type="submit">Replace all</button><button type="button" class="ghost" onclick={() => (fixing = false)}>Cancel</button></div>
    </form>
  {/if}

  {#if tab === "notes"}
    <div class="panel sheet" role="tabpanel">
      {#if d.note}
        {#if d.note.body.title}<h2 class="note-title">{d.note.body.title}</h2>{/if}
        <p class="summary">{d.note.body.summary}</p>
        {#each d.note.body.sections.filter((s) => s.items.length) as sec (sec.key)}
          <section>
            <h3>{sec.title}</h3>
            <ul>
              {#each sec.items as it, i (i)}
                {@const cut = it.text.lastIndexOf(" ")}
                <li class:unverified={!it.verified}>
                  <span>{it.text.slice(0, cut + 1)}<span class="keep">{it.text.slice(cut + 1)}{#each it.citations.slice(0, 3) as c (c)}<button class="cite" onclick={() => cite(c)} title="Show in transcript">{clock(d.transcript?.segments.find((s) => s.id === c)?.start_ms ?? 0)}</button>{/each}</span></span>
                  {#if !it.verified}<span class="tag warn" title="Could not be matched to the transcript; check it">Unverified</span>{/if}
                </li>
              {/each}
            </ul>
          </section>
        {/each}
        <footer class="small muted">
          Written by {d.note.body.generator === "extractive" ? "an extractive summary (no language model)" : d.note.body.generator} on this computer.
          {#if (d.note.body.summary_dropped ?? 0) + d.note.body.dropped_unsupported > 0}
            Removed as not supported by the transcript: {plural(d.note.body.dropped_unsupported, "note item")}, {plural(d.note.body.summary_dropped ?? 0, "summary sentence")}.
          {/if}
        </footer>
      {:else}
        <p class="muted">{busy ? "Notes will appear when processing finishes." : "No notes yet."}</p>
      {/if}
    </div>
  {:else}
    <section class="panel transcript" role="tabpanel">
      {#if d.transcript}
        {#each d.transcript.segments as s (s.id)}
          {@const aside = isKeptOut(d, s.id)}
          <div class="seg" id="seg-{s.id}" class:active={activeSeg === s.id} class:aside>
            <button class="ghost ts" onclick={() => seek(s.start_ms)} title="Play from here">{clock(s.start_ms)}</button>
            <div>
              <p class="spk">{speakerName(d, s.speaker)}{#if aside}<span class="aside-note" title="Not in the notes">{s.speaker !== null && speakerPriority(d, s.speaker) === "leave_out" ? "Left out" : "Side remark"}</span>{/if}</p>
              <p class="words">
                {#each s.words as w, i (i)}<span class="w {confClass(w.confidence)}" class:ov={w.overlap} title={w.confidence < 0.75 ? `Low confidence (${Math.round(w.confidence * 100)}%)` : w.overlap ? "Said while someone else was talking" : undefined}>{w.text}</span>{" "}{/each}
              </p>
            </div>
          </div>
        {/each}
        {#each d.transcript.gaps as [a, b], i (i)}
          <p class="small muted gap">Audio {clock(a)}–{clock(b)} could not be transcribed.</p>
        {/each}
      {:else}
        <p class="muted">{busy ? "The transcript will appear when processing finishes." : "No transcript."}</p>
      {/if}
    </section>
  {/if}
{/if}

<style>
  .back { margin: 0 0 16px -8px; color: var(--text-2); font-weight: 400; }
  .head { display: flex; align-items: start; justify-content: space-between; gap: 24px; margin-bottom: 24px; }
  .titles { min-width: 0; }
  h1 { font-size: 32px; line-height: 40px; }
  .title { all: unset; cursor: text; border-radius: var(--r-sm); }
  .title:hover { box-shadow: 0 2px 0 var(--line-strong); }
  .title:focus-visible { outline: 2px solid var(--accent); outline-offset: 2px; }
  .title-in { font: 500 28px/40px var(--font-display); height: 44px; min-width: 420px; }
  .meta { display: flex; flex-wrap: wrap; align-items: center; gap: 4px 16px; margin-top: 8px; color: var(--muted); font-size: 13px; }
  .actions { display: flex; gap: 8px; flex: none; padding-top: 4px; }
  .export { position: relative; flex-direction: row; font-weight: 500; }
  .export :global(.icon) { position: absolute; left: 12px; top: 8px; pointer-events: none; }
  .export select { padding-left: 32px; width: 120px; }

  .notice { display: flex; flex-direction: column; gap: 8px; padding: 16px 20px; margin-bottom: 24px; }
  .row-notice { display: flex; flex-direction: row; align-items: center; justify-content: space-between; gap: 16px; }
  .row-notice p { margin: 4px 0 0; }
  dd.energy { flex-direction: column; align-items: flex-start; gap: 2px; }
  .energy > span { white-space: pre-wrap; }

  .facts { display: grid; grid-template-columns: 96px 1fr; gap: 12px 16px; align-items: center; margin: 0 0 24px; }
  dt { color: var(--muted); font-size: 13px; }
  dt label { font-weight: 400; }
  dd { margin: 0; display: flex; flex-wrap: wrap; align-items: center; gap: 8px; }
  .spk-chip { position: relative; }
  .speaker { gap: 4px; }
  .speaker :global(.icon) { color: var(--muted); }
  .speaker.focus { border-color: var(--accent); }
  .speaker.focus :global(.icon:first-child) { color: var(--accent); }
  .speaker.out { color: var(--muted); text-decoration: line-through; }
  .menu { position: absolute; z-index: 20; top: calc(100% + 4px); left: 0; min-width: 200px; padding: 4px; display: flex; flex-direction: column; background: var(--surface); border: 1px solid var(--line); border-radius: var(--r-md); box-shadow: var(--shadow-float); }
  .menu button { justify-content: flex-start; gap: 8px; height: 32px; padding: 0 8px; font-size: 13px; font-weight: 400; border: 0; background: transparent; }
  .menu button:hover:not(:disabled) { background: var(--raised); }
  .menu hr { border: 0; border-top: 1px solid var(--line); margin: 4px 0; }
  .tick { width: 14px; display: inline-flex; color: var(--accent); }
  .mark { color: var(--accent); }
  .hint { color: var(--muted); font-size: 12px; line-height: 16px; max-width: 520px; }
  .tags { width: 280px; height: 28px; }
  select.sm { height: 28px; font-size: 13px; }

  .model-id { margin-right: 12px; }
  .fixbar { display: flex; flex-wrap: wrap; align-items: end; gap: 12px 16px; margin-bottom: 24px; }
  .fixbar label:not(.inline) { display: flex; flex-direction: column; gap: 4px; width: 180px; }
  .player { display: flex; align-items: center; gap: 16px; margin-bottom: 24px; }
  .player audio { flex: 1; min-width: 0; }
  .player label { white-space: nowrap; }

  .tabs { display: flex; align-items: center; gap: 4px; border-bottom: 1px solid var(--line); margin-bottom: 24px; }
  .tabs [role="tab"] { height: 40px; padding: 0 12px; border-radius: 0; margin-bottom: -1px; border-bottom: 2px solid transparent; color: var(--muted); }
  .tabs [role="tab"]:hover:not(:disabled) { background: transparent; color: var(--text); }
  .tabs .sel { color: var(--text); border-bottom-color: var(--text); }
  .tabs .tag { margin-left: 8px; }
  .template { color: var(--muted); }

  .sheet { padding: 40px 48px; }
  .sheet > * { max-width: 68ch; }
  .note-title { font-size: 28px; line-height: 36px; margin-bottom: 12px; }
  .summary { font: 18px/30px var(--font-text); color: var(--text-2); }
  .sheet section { margin-top: 32px; }
  .sheet h3 { font-size: 18px; line-height: 24px; margin-bottom: 8px; }
  .sheet ul { margin: 0; padding-left: 20px; font: 16px/26px var(--font-text); }
  .sheet li + li { margin-top: 6px; }
  .sheet li::marker { color: var(--muted); }
  .cite { all: unset; cursor: pointer; margin-left: 8px; font: 500 12px/16px var(--font-ui); color: var(--accent); border-bottom: 1px solid transparent; }
  .cite:hover { border-bottom-color: currentColor; }
  .cite:focus-visible { outline: 2px solid var(--accent); outline-offset: 2px; border-radius: 2px; }
  .keep { white-space: nowrap; }
  .unverified > span:first-child { color: var(--muted); }
  .sheet .tag { margin-left: 6px; vertical-align: 1px; }
  .sheet footer { margin-top: 40px; padding-top: 16px; border-top: 1px solid var(--line); }

  .transcript { display: flex; flex-direction: column; gap: 4px; padding: 24px 24px 24px 12px; }
  .seg { display: grid; grid-template-columns: 64px 1fr; gap: 12px; padding: 8px 12px 8px 0; border-radius: var(--r-md); scroll-margin: 96px; }
  .seg.active { background: var(--accent-soft); }
  .ts { height: 24px; padding: 0 8px; justify-self: end; font-size: 12px; font-weight: 400; color: var(--muted); }
  .ts:hover:not(:disabled) { color: var(--accent); }
  .spk { font-size: 12px; line-height: 24px; font-weight: 500; color: var(--text-2); display: flex; gap: 8px; align-items: center; }
  .aside-note { font-weight: 400; color: var(--muted); }
  .words { font: 16px/26px var(--font-text); max-width: 72ch; }
  .seg.aside .words { color: var(--muted); }
  .w.mid { text-decoration: underline dotted var(--warn); text-underline-offset: 3px; }
  .w.low { text-decoration: underline wavy var(--danger); text-underline-offset: 3px; }
  .w.ov { background: var(--raised); border-radius: 2px; }
  .gap { padding-left: 76px; }
</style>
