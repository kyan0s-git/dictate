<script lang="ts">
  import { onMount } from "svelte";
  import { api, bytes, roleName, errText, on, type CatalogEntry } from "../lib/api";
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
    <h1>Set up Dictate on this computer</h1>
    <p class="lede">
      Dictate records or imports audio, transcribes it and writes notes on this computer.
      Nothing is uploaded. For that it needs speech and language models, downloaded once.
    </p>
    <p class="small muted">
      This computer was rated tier {app.status?.tier ?? "?"} from a quick benchmark. You can change this in Settings.
    </p>
    <table>
      <thead><tr><th>Model</th><th>Purpose</th><th>Licence</th><th class="num">Size</th></tr></thead>
      <tbody>
        {#each recommended as m (m.id)}
          <tr>
            <td>{m.id}</td>
            <td>{roleName(m.role)}</td>
            <td>{m.license}</td>
            <td class="num">
              {#if m.installed}<span class="tag ok">Installed</span>{:else}{bytes(m.size)}{/if}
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
        {installing ? "Downloading" : `Download ${bytes(total)}`}
      </button>
      <button onclick={demo} disabled={installing}>Try demo mode</button>
      <span class="spacer"></span>
      <button class="ghost" onclick={ondone} disabled={installing}>Later</button>
    </div>
    <p class="small muted">{#if installing}You can keep using this window while it downloads. {/if}Downloads resume if interrupted, and every file is checked against a pinned SHA-256 hash before use.</p>
  </div>
</main>

<style>
  .wrap { display: grid; place-items: center; min-height: 100%; padding: 40px 24px; }
  .panel { max-width: 760px; padding: 40px; }
  h1 { font-size: 32px; line-height: 40px; }
  .lede { font: 18px/28px var(--font-text); color: var(--text-2); }
  .num { text-align: right; }
  .row { margin-top: 8px; }
</style>
