<script lang="ts">
  import { onMount } from "svelte";
  import { onShortcut } from "../lib/shortcuts";
  import { app } from "../lib/app.svelte";
  import { api, clock, errText, type Device, type SystemAudioSupport } from "../lib/api";
  import Icon from "./Icon.svelte";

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
      app.recSources = [...(useMic ? (["mic"] as const) : []), ...(systemDevice ? (["system"] as const) : [])];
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

  function sourceLabel(i: number) {
    const src = app.recSources[i];
    return src === "mic" ? "Microphone" : src === "system" ? "Computer audio" : `Input ${i + 1}`;
  }

  function meter(db: number) {
    return Math.max(0, Math.min(100, ((db + 60) / 60) * 100));
  }

  $effect(() =>
    onShortcut("stop", () => {
      if (busy) return;
      if (active) return stop();
      if (!consent) return app.notify("Tick the box confirming everyone knows they are being recorded, then press it again.");
      if (useMic || systemDevice) return start();
    }),
  );
  $effect(() => {
    if (!active) return;
    const offs = [onShortcut("pause", togglePause), onShortcut("bookmark", markNow)];
    return () => offs.forEach((off) => off());
  });
</script>

{#if !active}
  <header class="page-head">
    <h1>New recording</h1>
    <p class="secondary">Recorded and transcribed on this computer, into {app.workspace?.name ?? "this workspace"}</p>
  </header>
  <div class="panel setup">
    <label>Title
      <input bind:value={title} placeholder="e.g. Lecture 15: Photosynthesis" />
    </label>

    <fieldset>
      <legend>Sources</legend>
      <label class="inline"><input type="checkbox" bind:checked={useMic} />Microphone</label>
      {#if useMic}
        <select bind:value={micDevice} aria-label="Microphone">
          <option value="">System default</option>
          {#each mics as d (d.name)}<option value={d.name}>{d.name}{d.is_default ? " (default)" : ""}</option>{/each}
        </select>
      {/if}
      <label class="sub">Computer audio, for online meetings and videos
        <select bind:value={systemDevice} disabled={sysSupport?.supported === false}>
          <option value="">Off</option>
          {#if sysSupport?.supported !== false}
            {#each loopbacks as d (d.name)}<option value={d.name}>{d.name}</option>{/each}
          {/if}
        </select>
      </label>
      {#if sysSupport && !sysSupport.supported}
        <p class="field-note" role="note">{sysSupport.note}</p>
      {:else if loopbacks.length === 0}
        <p class="field-note">No computer-audio source found. {sysSupport?.note ?? ""}</p>
      {/if}
    </fieldset>

    <label class="inline">
      <input type="checkbox" bind:checked={liveCaptions} />
      <span>Live captions <span class="field-note">A small, fast model. The final transcript is more accurate.</span></span>
    </label>
    <label class="inline consent">
      <input type="checkbox" bind:checked={consent} />
      <span>Everyone being recorded knows, and has agreed where the law requires it</span>
    </label>

    <div class="start">
      <button class="rec big" onclick={start} disabled={busy || !consent || (!useMic && !systemDevice)}><Icon name="mic" />Start recording</button>
      <p class="field-note">Audio is encrypted and saved every second, so a crash loses at most a second.</p>
    </div>
  </div>
{:else}
  <header class="live-head">
    <div class="clock">
      <span class="status {paused ? 'warn' : 'rec'}" aria-live="polite">{paused ? "Paused" : "Recording"}</span>
      <span class="time" class:dim={paused} aria-label="Elapsed time">{clock(rec?.elapsed_ms ?? 0)}</span>
    </div>
    <div class="row">
      <button onclick={markNow} disabled={paused} title="Bookmark this moment"><Icon name="bookmark" />Bookmark<kbd>M</kbd></button>
      {#if paused}
        <button class="primary" onclick={() => setPaused(false)} disabled={pausing || busy} title="Resume recording"><Icon name="play" />Resume<kbd>Space</kbd></button>
      {:else}
        <button onclick={() => setPaused(true)} disabled={pausing || busy} title="Pause recording"><Icon name="pause" />Pause<kbd>Space</kbd></button>
      {/if}
      <button class:primary={!paused} onclick={stop} disabled={busy} title="Stop recording and make the transcript and notes"><Icon name="stop" />Stop and process</button>
    </div>
  </header>
  {#if paused}
    <p class="note" role="status">Nothing is being recorded. Resume to continue this recording, or stop to process what you have.</p>
  {/if}

  <div class="levels" class:idle={paused}>
    {#each rec?.levels_dbfs ?? [] as db, i (i)}
      <span class="lv-name">{sourceLabel(i)}</span>
      <div class="meter" role="meter" aria-valuemin={-60} aria-valuemax={0} aria-valuenow={Math.round(db)} aria-label="{sourceLabel(i)} level">
        <div class:hot={db > -3} style="transform: scaleX({meter(db) / 100})"></div>
      </div>
    {/each}
  </div>
  {#if rec?.clipped}<p class="note warn">The input is clipping. Lower the input volume.</p>{/if}
  {#if rec && rec.disk !== "ok"}<p class="note danger">Disk space is {rec.disk === "low" ? "low" : "very low"}. Recording will stop safely before the disk is full.</p>{/if}

  <section class="panel captions" bind:this={captionBox} aria-live="polite" aria-label="Live captions">
    {#if app.captions.length === 0 && !app.partial}
      <p class="muted empty">Live captions will appear here</p>
    {/if}
    {#each app.captions as c, i (i)}
      <p class="cap"><span class="at">{clock(c.start_ms)}</span><span>{c.text}</span></p>
    {/each}
    {#if app.partial}<p class="cap partial"><span class="at">{clock(app.partial.start_ms)}</span><span>{app.partial.text}</span></p>{/if}
  </section>
  {#if (rec?.captions_dropped_ms ?? 0) > 0}
    <p class="note">Live captions are skipping some audio to keep up. The recording itself is complete.</p>
  {/if}
{/if}

<style>
  .page-head { margin-bottom: 24px; }
  .page-head p { margin-top: 4px; }
  .setup { max-width: 640px; display: flex; flex-direction: column; gap: 24px; }
  fieldset { border: none; margin: 0; padding: 0; display: flex; flex-direction: column; gap: 8px; }
  legend { font-weight: 500; padding: 0; margin-bottom: 8px; }
  .sub { margin-top: 8px; font-weight: 400; color: var(--text-2); }
  .inline .field-note { display: block; margin-top: 2px; }
  .inline > span { line-height: 20px; }
  .consent { padding: 12px 16px; border-radius: var(--r-md); background: var(--raised); }
  .start { display: flex; flex-direction: column; align-items: start; gap: 8px; padding-top: 8px; border-top: 1px solid var(--line); padding-top: 24px; }
  .big { height: 40px; padding: 0 20px; }

  .live-head { display: flex; align-items: center; justify-content: space-between; gap: 16px; margin-bottom: 24px; }
  .clock { display: flex; flex-direction: column; gap: 4px; }
  .time { font: 400 48px/52px var(--font-display); font-variant-numeric: tabular-nums; }
  .time.dim { color: var(--muted); }
  kbd { margin-left: 2px; }
  button.primary kbd { color: inherit; border-color: currentColor; opacity: 0.6; }
  .note { font-size: 13px; color: var(--text-2); margin-bottom: 16px; }
  .note.warn { color: var(--warn); }
  .note.danger { color: var(--danger); }

  .levels { display: grid; grid-template-columns: 120px 1fr; gap: 12px 16px; align-items: center; margin-bottom: 24px; }
  .levels.idle { opacity: 0.4; }
  .lv-name { font-size: 13px; color: var(--muted); }
  .meter { height: 6px; border-radius: 3px; background: var(--raised); overflow: hidden; }
  .meter > div { height: 100%; background: var(--ok); transform-origin: left; transition: transform 120ms linear; }
  .meter > div.hot { background: var(--danger); }

  .captions { min-height: 320px; max-height: 60vh; overflow: auto; padding: 32px 40px; display: flex; flex-direction: column; gap: 12px; }
  .cap { display: grid; grid-template-columns: 56px 1fr; gap: 16px; font: 18px/30px var(--font-text); max-width: 80ch; }
  .cap .at { font: 12px/30px var(--font-ui); color: var(--muted); }
  .partial { color: var(--muted); }
  .empty { font-family: var(--font-text); font-size: 16px; }
</style>
