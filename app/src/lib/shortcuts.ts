// Keyboard shortcuts: one list (shown in the help sheet) and one handler.
// Views register what a shortcut does while they are on screen; the most
// recently registered handler wins.

export const isMac = typeof navigator !== "undefined" && /Mac|iPhone|iPad/.test(navigator.platform);

export type ShortcutId =
  | "record"
  | "stop"
  | "pause"
  | "bookmark"
  | "search"
  | "import"
  | "settings"
  | "library"
  | "workspace"
  | "play"
  | "back5"
  | "fwd5"
  | "back"
  | "help"
  | "pauseProcessing";

type Def = { id: ShortcutId; keys: string; label: string; group: string };

/** `Mod` is Cmd on macOS and Ctrl elsewhere. */
export const SHORTCUTS: Def[] = [
  { id: "record", keys: "Mod+Shift+R", label: "Start or stop recording, from any app", group: "Anywhere" },
  { id: "record", keys: "Mod+N", label: "New recording", group: "Anywhere" },
  { id: "search", keys: "Mod+K|/", label: "Search transcripts", group: "Anywhere" },
  { id: "import", keys: "Mod+O", label: "Import audio or video", group: "Anywhere" },
  { id: "library", keys: "Mod+L", label: "Library", group: "Anywhere" },
  { id: "workspace", keys: "Mod+1…9", label: "Switch workspace", group: "Anywhere" },
  { id: "settings", keys: "Mod+,", label: "Settings", group: "Anywhere" },
  { id: "help", keys: "?", label: "Show these shortcuts", group: "Anywhere" },
  { id: "pauseProcessing", keys: "Mod+Shift+P", label: "Pause or resume processing", group: "Anywhere" },
  { id: "stop", keys: "Mod+Enter", label: "Start or stop recording", group: "Recording" },
  { id: "pause", keys: "Space", label: "Pause or resume", group: "Recording" },
  { id: "bookmark", keys: "M", label: "Bookmark this moment", group: "Recording" },
  { id: "play", keys: "Space", label: "Play or pause", group: "Playing a recording" },
  { id: "back5", keys: "←", label: "Back 5 seconds", group: "Playing a recording" },
  { id: "fwd5", keys: "→", label: "Forward 5 seconds", group: "Playing a recording" },
  { id: "back", keys: "Escape", label: "Back to the library", group: "Playing a recording" },
];

export function keyLabel(keys: string): string {
  return keys
    .replace("Mod", isMac ? "⌘" : "Ctrl")
    .replace("Shift", isMac ? "⇧" : "Shift")
    .replaceAll("+", isMac ? "" : "+");
}

type Handler = (arg?: number) => void | Promise<void>;
const handlers = new Map<ShortcutId, Handler[]>();

/** Register a handler; returns the function that removes it (use in $effect). */
export function onShortcut(id: ShortcutId, fn: Handler): () => void {
  const list = handlers.get(id) ?? [];
  list.push(fn);
  handlers.set(id, list);
  return () => {
    const l = handlers.get(id) ?? [];
    const i = l.lastIndexOf(fn);
    if (i >= 0) l.splice(i, 1);
  };
}

export function fire(id: ShortcutId, arg?: number): boolean {
  const l = handlers.get(id);
  const fn = l?.[l.length - 1];
  if (!fn) return false;
  void fn(arg);
  return true;
}

function typing(t: EventTarget | null): boolean {
  const el = t as HTMLElement | null;
  if (!el) return false;
  const tag = el.tagName;
  return tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT" || el.isContentEditable;
}

/** Window keydown handler. */
export function handleKey(e: KeyboardEvent) {
  // A dialog (the shortcut sheet, a confirmation) handles its own keys.
  if (document.querySelector("dialog[open]")) return;
  const mod = isMac ? e.metaKey : e.ctrlKey;
  const k = e.key.length === 1 ? e.key.toLowerCase() : e.key;
  let hit: [ShortcutId, number?] | null = null;
  if (mod && !e.altKey) {
    if (k === "n" && !e.shiftKey) hit = ["record"];
    else if (k === "p" && e.shiftKey) hit = ["pauseProcessing"];
    else if (k === "k") hit = ["search"];
    else if (k === "o") hit = ["import"];
    else if (k === "l") hit = ["library"];
    else if (k === ",") hit = ["settings"];
    else if (k === "Enter") hit = ["stop"];
    else if (/^[1-9]$/.test(k)) hit = ["workspace", Number(k) - 1];
  } else if (!mod && !e.altKey && !typing(e.target)) {
    if (k === "/") hit = ["search"];
    else if (k === "?") hit = ["help"];
    else if (k === "m") hit = ["bookmark"];
    else if (k === " " && (e.target as HTMLElement | null)?.tagName === "BUTTON") hit = null;
    else if (k === " ") hit = handlers.get("pause")?.length ? ["pause"] : ["play"];
    else if (k === "ArrowLeft") hit = ["back5"];
    else if (k === "ArrowRight") hit = ["fwd5"];
    else if (k === "Escape") hit = ["back"];
  }
  if (hit && fire(hit[0], hit[1])) e.preventDefault();
}
