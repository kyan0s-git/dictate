<script lang="ts">
  import { onMount } from "svelte";
  import { api, bytes, errText, on, type CatalogEntry } from "../lib/api";
  import { app } from "../lib/app.svelte";

  let { ondone: finish }: { ondone: () => void } = $props();

  async function ondone() {
    await api.setSetting("onboarded", "true");
    finish();
  }
  let catalog = $state<CatalogEntry[]>([]);
  let installing = $state(false);
  let error = $state<string | null>(null);
  let progress = $state<Record<string, number>>({});

  const recommended = $derived(catalog.filter((m) => m.recommended));
  const total = $derived(recommended.filter((m) => !m.installed).reduce((s, m) => s + m.size, 0));

  onMount(() => {
    void api.modelsCatalog().then((c) => (catalog = c));
    const un = on<{ id: string; done: number; total: number }>("models://progress", (p) => {
      progress = { ...progress, [p.id]: p.total ? p.done / p.total : 0 };
    });
    return () => void un.then((f) => f());
  });

  async function install() {
    installing = true;
    error = null;
    try {
      for (const m of recommended.filter((m) => !m.installed)) {
        await api.installModel(m.id);
      }
      catalog = await api.modelsCatalog();
      ondone();
    } catch (e) {
      error = errText(e);
    } finally {
      installing = false;
    }
  }

  async function demo() {
    await api.setSetting("demo_mode", "true");
    app.notify("Demo mode: recordings are processed with a placeholder recognizer until models are installed.");
    ondone();
  }
</script>

<main class="wrap">
  <div class="panel stack">
    <h1>Welcome to Dictate</h1>
    <p>
      Dictate records or imports audio, transcribes it and writes notes <strong>on this computer</strong>.
      Nothing is uploaded. To do that it needs speech and language models, downloaded once.
    </p>
    <p class="muted small">
      This computer was rated tier {app.status?.tier ?? "?"} from a quick benchmark. You can change this in Settings.
    </p>
    <table>
      <thead><tr><th>Model</th><th>Purpose</th><th>License</th><th>Size</th></tr></thead>
      <tbody>
        {#each recommended as m (m.id)}
          <tr>
            <td>{m.id}</td>
            <td>{m.role.replace("_", " ")}</td>
            <td>{m.license}</td>
            <td>
              {#if m.installed}<span class="chip ok">installed</span>{:else}{bytes(m.size)}{/if}
              {#if progress[m.id] !== undefined && !m.installed}
                <div class="bar" aria-label="Download progress"><div style="width: {Math.round((progress[m.id] ?? 0) * 100)}%"></div></div>
              {/if}
            </td>
          </tr>
        {/each}
      </tbody>
    </table>
    {#if error}<p role="alert" style="color: var(--danger)">{error}</p>{/if}
    <div class="row">
      <button class="primary" onclick={install} disabled={installing}>
        {installing ? "Downloading… (you can keep this open)" : `Download ${bytes(total)}`}
      </button>
      <button onclick={demo} disabled={installing}>Skip for now (demo mode)</button>
      <span class="spacer"></span>
      <button class="ghost" onclick={ondone} disabled={installing}>Later</button>
    </div>
    <p class="muted small">Downloads resume if interrupted, and every file is checked against a pinned SHA-256 hash before use.</p>
  </div>
</main>

<style>
  .wrap { display: grid; place-items: center; min-height: 100%; padding: 24px; }
  .panel { max-width: 760px; }
</style>
