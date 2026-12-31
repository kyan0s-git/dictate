<script lang="ts">
  import { onMount } from "svelte";
  import { check, type Update } from "@tauri-apps/plugin-updater";
  import { relaunch } from "@tauri-apps/plugin-process";
  import { open as openDialog } from "@tauri-apps/plugin-dialog";
  import { app } from "../lib/app.svelte";
  import { theme } from "../lib/theme.svelte";
  import { api, bytes, languageName, roleName, errText, on, type AuditRecord, type BatterySetting, type CatalogEntry, type Policy, type PowerInfo, type Tier } from "../lib/api";

  let { tab = "models" }: { tab?: string } = $props();
  let current = $state("models");
  $effect(() => {
    current = tab;
  });

  const TABS = [
    ["models", "Models"],
    ["general", "General"],
    ["power", "Power"],
    ["privacy", "Privacy & retention"],
    ["vocab", "Vocabulary"],
    ["storage", "Storage"],
    ["sync", "Sync to folder"],
    ["advanced", "Advanced"],
    ["updates", "Updates"],
    ["audit", "Audit log"],
    ["about", "About & licences"],
  ] as const;

  // models
  let catalog = $state<CatalogEntry[]>([]);
  let dl = $state<Record<string, number>>({});
  // general
  let tier = $state<string>("");
  let language = $state("en");
  let liveCaptions = $state(true);
  let demo = $state(false);
  let defaultTemplate = $state("auto");
  let removeFillers = $state(false);
  let templates = $state<[string, string][]>([]);
  // advanced
  let maxThreads = $state("");
  const cores = typeof navigator !== "undefined" ? navigator.hardwareConcurrency || 8 : 8;
  // power
  let power = $state<PowerInfo | null>(null);
  let onBattery = $state<BatterySetting>("efficient");
  let autoProcess = $state(true);
  const BATTERY: [BatterySetting, string, string][] = [
    ["efficient", "Efficient", "Full speed, using the Neural Engine where available."],
    ["low_power", "Low-power cores", "Slower, but cool and quiet. A one-hour recording takes about 15–25 minutes."],
    ["wait", "Wait until plugged in", "Recordings wait until the computer is charging. You can still process one now."],
  ];
  // privacy
  let policy = $state<Policy | null>(null);
  // vocab
  let vocab = $state("");
  // storage
  let opusQuality = $state("standard");
  let keepLossless = $state(false);
  let listenCleanup = $state(true);
  // updates
  let update = $state<Update | null>(null);
  let updateMsg = $state("");
  let updating = $state(false);
  // sync
  let syncDir = $state("");
  let syncGit = $state(false);
  let syncPush = $state(false);
  let syncing = $state(false);
  // audit
  let audit = $state<{ records: AuditRecord[]; chain_ok: boolean; first_bad: number | null } | null>(null);

  async function loadAll() {
    catalog = await api.modelsCatalog();
    const s = await api.getSettings(["tier", "language", "live_captions", "demo_mode", "opus_quality", "keep_lossless", "power_on_battery", "auto_process", "listen_cleanup", "sync_dir", "sync_git", "sync_push", "default_template", "remove_fillers", "max_threads", `vocab:${app.workspaceId}`]);
    onBattery = (s.power_on_battery as BatterySetting | null) ?? "efficient";
    autoProcess = s.auto_process !== "false";
    power = await api.powerStatus().catch(() => null);
    tier = s.tier ?? "";
    language = s.language ?? "en";
    liveCaptions = s.live_captions !== "false";
    demo = s.demo_mode === "true";
    opusQuality = s.opus_quality ?? "standard";
    keepLossless = s.keep_lossless === "true";
    listenCleanup = s.listen_cleanup !== "false";
    vocab = s[`vocab:${app.workspaceId}`] ?? "";
    syncDir = s.sync_dir ?? "";
    defaultTemplate = s.default_template || "auto";
    removeFillers = s.remove_fillers === "true";
    maxThreads = s.max_threads ?? "";
    templates = await api.listTemplates();
    syncGit = s.sync_git === "true";
    syncPush = s.sync_push === "true";
    policy = app.workspace ? { ...app.workspace.policy } : null;
  }

  async function chooseSyncDir() {
    const picked = await openDialog({ directory: true, multiple: false, title: "Choose a folder for your notes" });
    if (typeof picked !== "string") return;
    syncDir = picked;
    await set("sync_dir", picked);
    await syncNow();
  }

  async function stopSync() {
    syncDir = "";
    await set("sync_dir", "");
  }

  async function syncNow() {
    syncing = true;
    try {
      const r = await api.syncNow();
      if (r.git_error) app.notify(`Notes written, but Git said: ${r.git_error}`, "error");
      else app.notify(r.written === 0 ? "The folder is up to date." : `Wrote ${r.written} note${r.written === 1 ? "" : "s"}${r.committed ? " and committed them" : ""}.`);
    } catch (e) {
      app.notify(errText(e), "error");
    } finally {
      syncing = false;
    }
  }

  onMount(() => {
    void loadAll();
    const un1 = on<{ id: string; done: number; total: number }>("models://progress", (p) => (dl = { ...dl, [p.id]: p.total ? p.done / p.total : 0 }));
    const un2 = on<{ id: string; ok: boolean }>("models://done", async () => (catalog = await api.modelsCatalog()));
    return () => {
      void un1.then((f) => f());
      void un2.then((f) => f());
    };
  });

  async function install(id: string) {
    try {
      catalog = catalog.map((m) => (m.id === id ? { ...m, installing: true } : m));
      await api.installModel(id);
      app.notify(`Installed ${id}. New recordings will use it.`);
    } catch (e) {
      app.notify(errText(e), "error");
    }
    catalog = await api.modelsCatalog();
  }

  async function remove(id: string) {
    await api.removeModel(id);
    catalog = await api.modelsCatalog();
  }

  async function set(key: string, value: string) {
    try {
      await api.setSetting(key, value);
      app.notify("Saved.");
    } catch (e) {
      app.notify(errText(e), "error");
    }
  }

  async function saveTier() {
    await api.setTier(tier ? (tier as Tier) : null);
    await app.refreshStatus();
    catalog = await api.modelsCatalog();
    app.notify("Saved. Restart Dictate to apply to background processing.");
  }

  async function savePolicy() {
    if (!policy || !app.workspaceId) return;
    try {
      await api.setWorkspacePolicy(app.workspaceId, $state.snapshot(policy));
      await app.refresh();
      app.notify("Policy saved");
    } catch (e) {
      app.notify(errText(e), "error");
    }
  }

  function numOrNull(v: string): number | null {
    const n = parseInt(v, 10);
    return Number.isFinite(n) && n > 0 ? n : null;
  }

  async function checkUpdates() {
    updateMsg = "Checking…";
    try {
      update = await check();
      updateMsg = update ? `Version ${update.version} is available.` : "You have the latest version.";
    } catch (e) {
      updateMsg = `Could not check for updates: ${errText(e)}`;
    }
  }

  async function installUpdate() {
    if (!update) return;
    if (app.recorder) {
      app.notify("Stop the recording before updating.", "error");
      return;
    }
    updating = true;
    try {
      let got = 0;
      let total = 0;
      await update.downloadAndInstall((ev) => {
        if (ev.event === "Started") total = ev.data.contentLength ?? 0;
        if (ev.event === "Progress") {
          got += ev.data.chunkLength;
          updateMsg = total ? `Downloading… ${Math.round((got / total) * 100)}%` : "Downloading…";
        }
      });
      updateMsg = "Installed. Restarting…";
      await relaunch();
    } catch (e) {
      updateMsg = `Update failed; you can keep using this version. ${errText(e)}`;
    } finally {
      updating = false;
    }
  }

  async function backup() {
    try {
      const p = await api.backupNow();
      app.notify(`Encrypted backup saved to ${p}`);
    } catch (e) {
      app.notify(errText(e), "error");
    }
  }
</script>

<h1 class="page-title">Settings</h1>
<div class="layout">
  <div class="tabs" role="tablist" aria-orientation="vertical">
    {#each TABS as [k, label] (k)}
      <button role="tab" class="ghost" aria-selected={current === k} class:sel={current === k} onclick={() => (current = k)}>{label}</button>
    {/each}
  </div>

  <section class="panel stack" role="tabpanel">
    {#if current === "models"}
      <div class="sec-head">
        <h2>Models</h2>
        <p class="secondary">Models run on this computer. The ones recommended for tier {app.status?.tier} are marked. Every download is checked against a pinned SHA-256 hash.</p>
      </div>
      <table>
        <thead><tr><th>Model</th><th>Role</th><th>Licence</th><th class="num">Size</th><th></th></tr></thead>
        <tbody>
          {#each catalog as m (m.id)}
            <tr>
              <td><span class="model">{m.id}</span><div class="small muted">{m.languages.length > 3 ? `${m.languages.length} languages` : m.languages.map(languageName).join(", ") || "Any language"}{#if m.recommended}<span class="rec-mark">&nbsp;·&nbsp;Recommended</span>{/if}</div></td>
              <td>{roleName(m.role)}{#if m.role === "voice_extractor"}<div class="small muted">Optional, experimental: transcribes each voice where people talk at once. Recovers 1–3 % more of the words in our tests but does not lower the error rate yet, and can double transcription time on meetings with a lot of crosstalk.</div>{/if}</td>
              <td class="lic">{m.license}{#if m.attribution}<div class="small muted">attribution in About</div>{/if}</td>
              <td class="num">{bytes(m.size)}</td>
              <td>
                {#if m.installed}
                  <button class="ghost danger sm" onclick={() => remove(m.id)}>Remove</button>
                {:else if m.installing}
                  <div class="bar" style="width: 120px"><div style="width: {Math.round((dl[m.id] ?? 0) * 100)}%"></div></div>
                  <button class="ghost small" onclick={() => api.cancelInstall(m.id)}>Cancel</button>
                {:else}
                  <button class="sm" onclick={() => install(m.id)}>Install</button>
                {/if}
              </td>
            </tr>
          {/each}
        </tbody>
      </table>
      <p class="muted small">Each model keeps its own licence; see About &amp; licences for the credits they require.</p>
    {:else if current === "general"}
      <h2>General</h2>
      <fieldset class="appearance">
        <legend>Appearance</legend>
        <div class="seg" role="radiogroup" aria-label="Appearance">
          {#each [["light", "Light"], ["dark", "Dark"], ["system", "Match system"]] as [v, label] (v)}
            <button role="radio" aria-checked={theme.pref === v} class:on={theme.pref === v} onclick={() => theme.set(v as "light" | "dark" | "system")}>{label}</button>
          {/each}
        </div>
      </fieldset>
      <fieldset class="appearance">
        <legend>Text size</legend>
        <div class="seg" role="radiogroup" aria-label="Text size">
          {#each [["small", "Small"], ["medium", "Medium"], ["large", "Large"]] as [v, label] (v)}
            <button role="radio" aria-checked={theme.size === v} class:on={theme.size === v} onclick={() => theme.setSize(v as "small" | "medium" | "large")}>{label}</button>
          {/each}
        </div>
      </fieldset>
      <label>Performance tier
        <select bind:value={tier} onchange={saveTier}>
          <option value="">Automatic ({app.status?.tier})</option>
          <option value="A">A — 4 cores, 8 GB (small, fast models)</option>
          <option value="B">B — 8 cores, 16 GB</option>
          <option value="C">C — GPU or 32 GB+ (largest models)</option>
        </select>
      </label>
      <label>Spoken language
        <select bind:value={language} onchange={() => set("language", language)}>
          <option value="en">English</option>
          <option value="de">German</option>
          <option value="es">Spanish</option>
          <option value="fr">French</option>
          <option value="it">Italian</option>
          <option value="nl">Dutch</option>
          <option value="pt">Portuguese</option>
          <option value="pl">Polish</option>
        </select>
      </label>
      <label>Notes template
        <select bind:value={defaultTemplate} onchange={() => set("default_template", defaultTemplate)}>
          <option value="auto" title="Lecture or talk for courses, Meeting otherwise">By workspace type</option>
          {#each templates as [tid, name] (tid)}<option value={tid}>{name}</option>{/each}
        </select>
      </label>
      <label class="inline"><input type="checkbox" bind:checked={removeFillers} onchange={() => set("remove_fillers", String(removeFillers))} /> Remove filler words (um, uh, erm) from transcripts</label>
      <label class="inline"><input type="checkbox" bind:checked={liveCaptions} onchange={() => set("live_captions", String(liveCaptions))} /> Live captions while recording</label>
      <label class="inline"><input type="checkbox" bind:checked={demo} onchange={() => set("demo_mode", String(demo))} /> Demo mode (placeholder recognizer when no models are installed)</label>
    {:else if current === "power"}
      <div class="sec-head">
        <h2>Power</h2>
        <p class="secondary">
          {#if power}
            {power.status.source === "battery" ? `On battery${power.status.percent !== null ? ` (${power.status.percent} %)` : ""}` : power.status.source === "ac" ? "Plugged in" : "No battery found, so this computer counts as plugged in"}.
            Transcription runs on {power.engine === "neural_engine" ? "the Neural Engine" : "the CPU"}.
          {/if}
        </p>
      </div>
      <fieldset>
        <legend>On battery</legend>
        {#each BATTERY as [v, label, note] (v)}
          <label class="choice">
            <input type="radio" name="battery" value={v} checked={onBattery === v} onchange={() => { onBattery = v; void set("power_on_battery", v); }} />
            <span><span class="choice-title">{label}</span><span class="field-note">{note}</span></span>
          </label>
        {/each}
      </fieldset>
      <p class="field-note">Plugged in, Dictate always processes at full speed.</p>
      <label class="inline"><input type="checkbox" bind:checked={autoProcess} onchange={() => set("auto_process", String(autoProcess))} /> Process recordings as soon as they stop</label>
      <p class="field-note">Turned off, new recordings wait until you press Process now on them.</p>
    {:else if current === "privacy"}
      <div class="sec-head"><h2>Privacy and retention</h2><p class="secondary">For {app.workspace?.name}</p></div>
      {#if policy}
        <label><span>Delete audio after <span class="field-note">Days. Leave empty to keep it</span></span>
          <input type="number" min="1" value={policy.audio_retention_days ?? ""} oninput={(e) => policy && (policy.audio_retention_days = numOrNull((e.target as HTMLInputElement).value))} />
        </label>
        <label><span>Delete whole recordings after <span class="field-note">Days. Leave empty to keep them</span></span>
          <input type="number" min="1" value={policy.session_retention_days ?? ""} oninput={(e) => policy && (policy.session_retention_days = numOrNull((e.target as HTMLInputElement).value))} />
        </label>
        <label>Redact emails, phone numbers and ID numbers
          <select bind:value={policy.redaction}>
            <option value="off">Off</option>
            <option value="exports_and_cloud">In exports</option>
            <option value="everywhere">Everywhere</option>
          </select>
        </label>
        <p class="field-note">Cloud processing is not available in this version. Everything stays on this computer.</p>
        <div><button class="primary" onclick={savePolicy}>Save policy</button></div>
      {/if}
    {:else if current === "vocab"}
      <div class="sec-head"><h2>Vocabulary</h2><p class="secondary">Add names, jargon and acronyms, one per line, so Dictate spells them correctly. This list is only for {app.workspace ? `your workspace “${app.workspace.name}”` : "the current workspace"}; each workspace has its own.</p></div>
      <textarea rows="12" bind:value={vocab}></textarea>
      <div><button class="primary" onclick={() => set(`vocab:${app.workspaceId}`, vocab)}>Save</button></div>
    {:else if current === "storage"}
      <h2>Storage</h2>
      <label>Audio quality after processing
        <select bind:value={opusQuality} onchange={() => set("opus_quality", opusQuality)}>
          <option value="saver">Compact (16 kbps, ~7 MB/hour)</option>
          <option value="standard">Standard (24 kbps, ~11 MB/hour)</option>
          <option value="high">High (32 kbps, ~14 MB/hour)</option>
        </select>
      </label>
      <label class="inline"><input type="checkbox" bind:checked={keepLossless} onchange={() => set("keep_lossless", String(keepLossless))} /> Also keep the lossless original (~115 MB/hour)</label>
      <label class="inline"><input type="checkbox" bind:checked={listenCleanup} onchange={() => set("listen_cleanup", String(listenCleanup))} /> Make a cleaned-up copy for listening</label>
      <p class="field-note">Takes out rumble, typing and room noise, and brings quiet or distant speakers up to an even level. The transcript always uses the original. Adds about a fifth to storage.</p>
      <div><button onclick={backup}>Back up library now</button></div>
      <p class="muted small">Backups are encrypted with the same key as your library.</p>
    {:else if current === "sync"}
      <div class="sec-head"><h2>Sync to folder</h2><p class="secondary" title="Notes are updated when a recording is processed, renamed, tagged or corrected.">A Markdown note of each finished recording, kept in a folder such as an Obsidian vault.</p></div>
      {#if syncDir}
        <p class="path"><code>{syncDir}</code></p>
        <div class="row">
          <button class="primary" onclick={syncNow} disabled={syncing}>{syncing ? "Syncing" : "Sync now"}</button>
          <button onclick={chooseSyncDir}>Choose another folder</button>
          <button class="ghost" onclick={stopSync}>Stop syncing</button>
        </div>
        <label class="inline"><input type="checkbox" bind:checked={syncGit} onchange={() => set("sync_git", String(syncGit))} /> Commit changes when the folder is a Git repository</label>
        {#if syncGit}
          <label class="inline"><input type="checkbox" bind:checked={syncPush} onchange={() => set("sync_push", String(syncPush))} /> Push after committing</label>
        {/if}
        <p class="field-note">One file per recording, in a folder per workspace, named by date and title, with the title, date, duration, workspace and tags in the front matter. Only these files are committed; the rest of the repository is left alone. Deleting a recording here does not delete its note there.</p>
      {:else}
        <div><button class="primary" onclick={chooseSyncDir}>Choose a folder</button></div>
      {/if}
      <p class="field-note">Notes in this folder are not encrypted: anything that can read the folder, including cloud sync, can read them. Workspace redaction settings still apply.</p>
    {:else if current === "advanced"}
      <h2>Advanced</h2>
      <label>Processing threads
        <select bind:value={maxThreads} onchange={() => set("max_threads", maxThreads)}>
          <option value="">Automatic (performance cores, up to 8)</option>
          {#each Array.from({ length: Math.min(cores, 16) }, (_, i) => i + 1) as n (n)}<option value={String(n)}>At most {n}</option>{/each}
        </select>
      </label>
      <p class="field-note">Fewer threads keep the computer cooler and quieter while a recording is processed; it takes longer. The battery settings are under Power.</p>
      <p class="field-note">Changes apply to the next recording processed.</p>
    {:else if current === "updates"}
      <h2>Updates</h2>
      <p class="secondary">You have version {app.status?.version}. Updates are signed, and one that fails verification is never installed.</p>
      <div class="row">
        <button onclick={checkUpdates} disabled={updating}>Check for updates</button>
        {#if update}<button class="primary" onclick={installUpdate} disabled={updating}>Install and restart</button>{/if}
      </div>
      {#if updateMsg}<p aria-live="polite">{updateMsg}</p>{/if}
      {#if update?.body}<pre class="notes">{update.body}</pre>{/if}
    {:else if current === "audit"}
      <h2>Audit log</h2>
      {#if !audit}
        <button onclick={async () => (audit = await api.auditLog())}>Load</button>
      {:else}
        <p class:bad={!audit.chain_ok}>{audit.chain_ok ? "Integrity check passed: the log has not been altered." : `Integrity check failed at entry ${audit.first_bad}. The log was altered after that point.`}</p>
        <table>
          <thead><tr><th>When</th><th>Who</th><th>Action</th><th>Object</th></tr></thead>
          <tbody>
            {#each audit.records.slice().reverse().slice(0, 300) as r (r.hash)}
              <tr><td class="small">{r.at}</td><td>{r.actor}</td><td>{r.action}</td><td class="small muted">{r.object}</td></tr>
            {/each}
          </tbody>
        </table>
      {/if}
    {:else if current === "about"}
      <h2>About &amp; licences</h2>
      <p>Dictate {app.status?.version}. Everything runs on this computer; models are downloaded once and verified against pinned SHA-256 hashes.</p>
      <h3>Models</h3>
      <ul class="credits">
        {#each catalog as m (m.id)}
          <li><strong>{m.id}</strong> · {m.license}{#if m.attribution}<p class="small">{m.attribution}</p>{/if}</li>
        {/each}
      </ul>
      <h3>Runtime libraries</h3>
      <ul class="credits small">
        <li>sherpa-onnx (Apache-2.0) with ONNX Runtime (MIT)</li>
        <li>FluidAudio (Apache-2.0), for transcription on the Apple Neural Engine</li>
        <li>llama.cpp (MIT)</li>
        <li>SQLCipher (BSD-style) with OpenSSL (Apache-2.0)</li>
        <li>Tauri (Apache-2.0 / MIT) and Svelte (MIT)</li>
        <li>Fraunces, Instrument Sans and Source Serif 4 typefaces (SIL Open Font License 1.1)</li>
      </ul>
      <p class="muted small">Every release includes CycloneDX SBOMs listing all Rust and npm dependencies with their licences.</p>
    {/if}
  </section>
</div>

<style>
  .page-title { margin-bottom: 24px; }
  .layout { display: grid; grid-template-columns: 200px 1fr; gap: 32px; align-items: start; }
  .tabs { display: flex; flex-direction: column; gap: 2px; position: sticky; top: 0; }
  .tabs button { justify-content: start; height: 32px; padding: 0 12px; font-weight: 400; color: var(--text-2); }
  .tabs .sel { background: var(--surface); color: var(--text); box-shadow: inset 0 0 0 1px var(--line); }
  section.panel { gap: 20px; padding: 32px; min-width: 0; }
  section.panel > :global(label), section.panel > :global(fieldset) { max-width: 480px; }
  .sec-head { display: flex; flex-direction: column; gap: 4px; }
  .model { font-weight: 500; }
  .rec-mark { color: var(--ok); }
  .lic { white-space: nowrap; }
  .num { text-align: right; white-space: nowrap; }
  td:last-child { text-align: right; white-space: nowrap; }
  fieldset { border: none; padding: 0; margin: 0; display: flex; flex-direction: column; gap: 8px; }
  legend { font-weight: 500; padding: 0; margin-bottom: 8px; }
  .seg { display: inline-flex; padding: 2px; gap: 2px; border-radius: var(--r-md); background: var(--raised); width: max-content; }
  .seg button { height: 28px; border: none; box-shadow: none; background: transparent; font-weight: 400; color: var(--text-2); border-radius: var(--r-sm); }
  .seg button.on { background: var(--surface); color: var(--text); box-shadow: var(--shadow), inset 0 0 0 1px var(--line); }
  textarea { width: 100%; font-family: ui-monospace, monospace; }
  .path code { word-break: break-all; font-size: 13px; }
  .choice { display: flex; flex-direction: row; align-items: flex-start; gap: 10px; padding: 6px 0; font-weight: 400; }
  .choice input { margin-top: 3px; }
  .choice > span { display: flex; flex-direction: column; gap: 2px; }
  .choice-title { font-weight: 500; }
  .notes { white-space: pre-wrap; background: var(--raised); padding: 12px 16px; border-radius: var(--r-md); }
  .bad { color: var(--danger); font-weight: 500; }
  .credits { padding-left: 20px; margin: 0; display: flex; flex-direction: column; gap: 8px; }
  .credits p { margin: 4px 0 0; color: var(--text-2); }
</style>
