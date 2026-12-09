<script lang="ts">
  import { onMount } from "svelte";
  import { SHORTCUTS, keyLabel } from "../lib/shortcuts";
  import Icon from "./Icon.svelte";

  let { onclose }: { onclose: () => void } = $props();
  let dialog: HTMLDialogElement | undefined = $state();

  const groups = [...new Set(SHORTCUTS.map((s) => s.group))].map((g) => [g, SHORTCUTS.filter((s) => s.group === g)] as const);

  onMount(() => dialog?.showModal());
</script>

<dialog bind:this={dialog} onclose={onclose} aria-labelledby="sc-title" onclick={(e) => e.target === dialog && dialog?.close()}>
  <header>
    <h2 id="sc-title">Keyboard shortcuts</h2>
    <button class="ghost icon-only sm" aria-label="Close" onclick={() => dialog?.close()}><Icon name="x" /></button>
  </header>
  {#each groups as [g, list] (g)}
    <section>
      <h3 class="label">{g}</h3>
      <dl>
        {#each list as s (s.keys + s.group)}
          <dt>{s.label}</dt>
          <dd>{#each s.keys.split("|") as k, i (k)}{#if i > 0}<span class="or">or</span>{/if}<kbd>{keyLabel(k)}</kbd>{/each}</dd>
        {/each}
      </dl>
    </section>
  {/each}
</dialog>

<style>
  dialog { width: min(520px, calc(100vw - 48px)); max-height: calc(100vh - 96px); padding: 24px; border: 1px solid var(--line); border-radius: var(--r-lg); background: var(--surface); color: var(--text); box-shadow: var(--shadow-lg, var(--shadow)); }
  dialog::backdrop { background: rgb(0 0 0 / 0.3); }
  header { display: flex; align-items: center; justify-content: space-between; margin-bottom: 16px; }
  h2 { font: 500 20px/28px var(--font-display); margin: 0; }
  section + section { margin-top: 20px; }
  .label { font: 500 12px/16px var(--font-ui); color: var(--muted); margin: 0 0 8px; }
  dl { display: grid; grid-template-columns: 1fr auto; gap: 8px 16px; margin: 0; }
  dt { color: var(--text-2); }
  dd { margin: 0; text-align: right; }
  .or { margin: 0 6px; color: var(--muted); font-size: 12px; }
  kbd { font: 500 12px/20px var(--font-ui); padding: 0 6px; border: 1px solid var(--line-strong); border-bottom-width: 2px; border-radius: 4px; background: var(--raised); color: var(--text); }
</style>
