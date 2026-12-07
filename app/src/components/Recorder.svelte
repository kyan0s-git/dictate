<script lang="ts">
  import { onMount } from "svelte";
  import { app } from "../lib/app.svelte";
  import { api, clock, errText, type Device, type SystemAudioSupport } from "../lib/api";

  let devices = $state<Device[]>([]);
  let sysSupport = $state<SystemAudioSupport | null>(null);
  let title = $state("");
  let useMic = $state(true);
  let micDevice = $state<string>("");
  let systemDevice = $state<string>("");
  let liveCaptions = $state(true);
  let consent = $state(false);
  let busy = $state(false);
  let captionBox: HTMLElement | undefined = $state();

  const rec = $derived(app.recorder);
  const active = $derived(!!app.status?.recording || !!rec);
  const loopbacks = $derived(devices.filter((d) => d.is_loopback));
  const mics = $derived(devices.filter((d) => !d.is_loopback));

  onMount(async () => {
    try {
      [devices, sysSupport] = await Promise.all([api.listDevices(), api.systemAudioSupport()]);
      const s = await api.getSettings(["live_captions"]);
      liveCaptions = s.live_captions !== "false";
    } catch (e) {
      app.notify(errText(e), "error");
    }
  });

  $effect(() => {
    void app.captions.length;
    captionBox?.scrollTo({ top: captionBox.scrollHeight });
  });

  async function start() {
    if (!app.workspaceId) return;
    busy = true;
    try {
      app.captions = [];
      app.partial = null;
      await api.startRecording({
        workspace_id: app.workspaceId,
        title,
        use_mic: useMic,
        mic_device: micDevice || null,
        system_device: systemDevice || null,
        live_captions: liveCaptions,
      });
      await app.refreshStatus();
    } catch (e) {
      app.notify(errText(e), "error");
    } finally {
      busy = false;
    }
  }

  async function stop() {
    busy = true;
    try {
      const id = await api.stopRecording();
      app.recorder = null;
      await app.refreshStatus();
      await app.refresh();
      app.view = { name: "session", id };
    } catch (e) {
      app.notify(errText(e), "error");
    } finally {
      busy = false;
    }
  }

  // Paused/recording as the user last asked for it, shown at once; the next
  // status event from the recorder confirms it.
  let pauseWanted = $state<boolean | null>(null);
  let pausing = $state(false);
  const paused = $derived(pauseWanted ?? rec?.paused ?? false);
  $effect(() => {
    if (rec && pauseWanted !== null && rec.paused === pauseWanted) pauseWanted = null;
  });

  async function setPaused(want: boolean) {
    if (pausing || busy || want === paused) return;
    pausing = true;
    pauseWanted = want;
    try {
      if (want) await api.pauseRecording();
      else await api.resumeRecording();
    } catch (e) {
      pauseWanted = null;
      app.notify(errText(e), "error");
    } finally {
      pausing = false;
    }
  }

  function togglePause() {
    return setPaused(!paused);
  }

  async function markNow() {
    try {
      const at = await api.mark("Bookmark");
      app.notify(`Bookmarked ${clock(at)}`);
    } catch (e) {
      app.notify(errText(e), "error");
    }
  }

  function meter(db: number) {
    return Math.max(0, Math.min(100, ((db + 60) / 60) * 100));
  }

  function onKey(e: KeyboardEvent) {
    if (!active || (e.target as HTMLElement)?.tagName === "INPUT") return;
    if (e.key === "m") void markNow();
    if (e.key === " ") {
      e.preventDefault();
      void togglePause();
    }
  }
</script>

<svelte:window onkeydown={onKey} />

{#if !active}
  <div class="panel stack setup">
    <h1>New recording</h1>
    <label>Title <input bind:value={title} placeholder="e.g. Weekly product sync" /></label>
    <label class="inline"><input type="checkbox" bind:checked={useMic} /> Microphone</label>
    {#if useMic}
      <label>Microphone device
        <select bind:value={micDevice}>
          <option value="">System default</option>
          {#each mics as d (d.name)}<option value={d.name}>{d.name}{d.is_default ? " (default)" : ""}</option>{/each}
        </select>
      </label>
    {/if}
    <label>Also record computer audio (meetings, videos)
      <select bind:value={systemDevice} disabled={sysSupport?.supported === false}>
        <option value="">Off</option>
        {#if sysSupport?.supported !== false}
          {#each loopbacks as d (d.name)}<option value={d.name}>{d.name}</option>{/each}
        {/if}
      </select>
    </label>
    {#if sysSupport && !sysSupport.supported}
      <p class="muted small" role="note">{sysSupport.note}</p>
    {:else if loopbacks.length === 0}
      <p class="muted small">No system-audio source found. {sysSupport?.note ?? ""}</p>
    {/if}
    <label class="inline"><input type="checkbox" bind:checked={liveCaptions} /> Show live captions (uses a small model; the final transcript is more accurate)</label>
    <label class="inline consent">
      <input type="checkbox" bind:checked={consent} />
      Everyone being recorded knows and has agreed, where the law requires it.
    </label>
    <div class="row">
      <button class="rec" onclick={start} disabled={busy || !consent || (!useMic && !systemDevice)}>● Start recording</button>
    </div>
    <p class="muted small">Audio is encrypted and written to disk every second, so a crash or power loss loses at most about one second.</p>
  </div>
{:else}
  <div class="stack">
    <header class="row">
      <span class="chip rec" class:paused aria-live="polite">{paused ? "❚❚ Paused" : "● Recording"}</span>
      <span class="time" class:muted={paused} aria-label="Elapsed time">{clock(rec?.elapsed_ms ?? 0)}</span>
      <span class="spacer"></span>
      <button onclick={markNow} disabled={paused} title="Bookmark this moment (M)">Bookmark</button>
      {#if paused}
        <button class="primary" onclick={() => setPaused(false)} disabled={pausing || busy} title="Resume recording (Space)">▶ Resume</button>
      {:else}
        <button onclick={() => setPaused(true)} disabled={pausing || busy} title="Pause recording (Space)">❚❚ Pause</button>
      {/if}
      <button class:primary={!paused} onclick={stop} disabled={busy} title="Stop recording and make the transcript and notes">■ Stop and process</button>
    </header>
    {#if paused}
      <p class="small muted" role="status">Paused — nothing is being recorded. Resume to continue the same recording, or stop to process what you have.</p>
    {/if}

    <div class="levels" class:idle={paused}>
      {#each rec?.levels_dbfs ?? [] as db, i (i)}
        <div class="lv">
          <span class="small muted">{i === 0 && useMic ? "Mic" : "Computer"}</span>
          <div class="bar" role="meter" aria-valuemin={-60} aria-valuemax={0} aria-valuenow={Math.round(db)} aria-label="Input level">
            <div style="width: {meter(db)}%; background: {db > -3 ? 'var(--danger)' : 'var(--ok)'}"></div>
          </div>
        </div>
      {/each}
    </div>
    {#if rec?.clipped}<p class="small" style="color: var(--warn)">Input is clipping — lower the input volume.</p>{/if}
    {#if rec && rec.disk !== "ok"}<p class="small" style="color: var(--danger)">Disk space is {rec.disk === "low" ? "low" : "very low"}. Recording will stop safely before the disk is full.</p>{/if}

    <section class="panel captions" bind:this={captionBox} aria-live="polite" aria-label="Live captions">
      {#if app.captions.length === 0 && !app.partial}
        <p class="muted">Live captions will appear here.</p>
      {/if}
      {#each app.captions as c, i (i)}
        <p><span class="muted small">{clock(c.start_ms)}</span> {c.text}</p>
      {/each}
      {#if app.partial}<p class="partial">{app.partial.text}</p>{/if}
    </section>
    {#if (rec?.captions_dropped_ms ?? 0) > 0}
      <p class="muted small">Live captions are skipping some audio to keep up. The recording itself is complete.</p>
    {/if}
  </div>
{/if}

<style>
  .setup { max-width: 560px; }
  .consent { padding: 8px; border-radius: 8px; background: var(--chip); }
  .time { font-variant-numeric: tabular-nums; font-size: 1.4rem; font-weight: 600; }
  .levels { display: grid; gap: 6px; }
  .levels.idle { opacity: 0.35; }
  .chip.paused { background: var(--chip); color: var(--warn); }
  .lv { display: grid; grid-template-columns: 70px 1fr; align-items: center; gap: 8px; }
  .captions { min-height: 300px; max-height: 60vh; overflow: auto; font-size: 1.05rem; }
  .partial { color: var(--muted); font-style: italic; }
</style>
