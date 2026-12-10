// Global UI state (Svelte 5 runes).
import { api, on, type AppStatus, type Caption, type RecorderStatus, type SessionRow, type Workspace } from "./api";

export type View =
  | { name: "library" }
  | { name: "session"; id: string; seekMs?: number }
  | { name: "record" }
  | { name: "settings"; tab?: string };

export interface Progress { stage: string; done: number; total: number }

class AppModel {
  status = $state<AppStatus | null>(null);
  view = $state<View>({ name: "library" });
  workspaces = $state<Workspace[]>([]);
  /** Set by a shortcut pressed outside the library, done when it opens. */
  libraryAction = $state<"search" | "import" | null>(null);
  showShortcuts = $state(false);
  workspaceId = $state<string | null>(null);
  sessions = $state<SessionRow[]>([]);
  progress = $state<Record<string, Progress>>({});
  /** Processing is paused (Sidebar, recording page). */
  processingPaused = $state(false);
  /** Jobs the worker has confirmed are holding at a pause point. */
  pausedJobs = $state<Record<string, true>>({});
  recorder = $state<RecorderStatus | null>(null);
  /** What the recording in progress captures, in level-meter order. */
  recSources = $state<("mic" | "system")[]>([]);
  captions = $state<Caption[]>([]);
  partial = $state<Caption | null>(null);
  toast = $state<{ text: string; kind: "info" | "error" } | null>(null);

  workspace = $derived(this.workspaces.find((w) => w.id === this.workspaceId) ?? null);

  async refreshStatus() {
    this.status = await api.appStatus();
  }

  async refresh() {
    this.workspaces = await api.listWorkspaces();
    if (!this.workspaceId || !this.workspaces.some((w) => w.id === this.workspaceId)) {
      this.workspaceId = this.workspaces[0]?.id ?? null;
    }
    this.sessions = await api.listSessions(this.workspaceId ?? undefined);
    try {
      this.processingPaused = (await api.processingStatus()).paused;
    } catch {
      // Not unlocked yet.
    }
  }

  /** Pause or resume all processing. */
  async setProcessingPaused(paused: boolean) {
    try {
      const st = await api.setProcessingPaused(paused);
      this.processingPaused = st.paused;
      if (!st.paused) this.pausedJobs = {};
      this.notify(
        st.paused
          ? "Processing paused. It picks up where it stopped when you resume, even after a restart."
          : "Processing resumed.",
      );
    } catch (e) {
      this.notify(String((e as { message?: string })?.message ?? e), "error");
    }
  }

  private forget(id: string) {
    const { [id]: _p, ...progress } = this.progress;
    this.progress = progress;
    const { [id]: _j, ...jobs } = this.pausedJobs;
    this.pausedJobs = jobs;
  }

  notify(text: string, kind: "info" | "error" = "info") {
    this.toast = { text, kind };
    setTimeout(() => {
      if (this.toast?.text === text) this.toast = null;
    }, kind === "error" ? 8000 : 4000);
  }

  async listenAll() {
    await on<{ type: string; session_id?: string; event?: Record<string, unknown>; message?: string; paused?: boolean }>("queue://event", (e) => {
      if (e.type === "worker" && e.event) {
        const ev = e.event as { type: string; session_id: string; stage?: string; done?: number; total?: number; ok?: boolean };
        if (ev.type === "progress" && ev.stage) {
          this.progress = { ...this.progress, [ev.session_id]: { stage: ev.stage, done: ev.done ?? 0, total: ev.total ?? 0 } };
        } else if (ev.type === "stage_done" && ev.stage) {
          this.progress = { ...this.progress, [ev.session_id]: { stage: ev.stage, done: 1, total: 1 } };
        } else if (ev.type === "paused") {
          this.pausedJobs = { ...this.pausedJobs, [ev.session_id]: true };
        } else if (ev.type === "resumed") {
          const { [ev.session_id]: _r, ...jobs } = this.pausedJobs;
          this.pausedJobs = jobs;
        } else if (ev.type === "finished") {
          this.forget(ev.session_id);
          if (!ev.ok) this.notify("A recording could not be fully processed. Open it to retry.", "error");
          void this.refresh();
        }
      } else if (e.type === "paused") {
        this.processingPaused = !!e.paused;
        if (!e.paused) this.pausedJobs = {};
      } else if (e.type === "started" || e.type === "failed" || e.type === "held") {
        if (e.type === "failed" && e.message) this.notify(e.message, "error");
        // A job set aside mid-step sends no "finished".
        if (e.type !== "started" && e.session_id) this.forget(e.session_id);
        void this.refresh();
      }
    });
    await on<string>("sync://error", (m) => this.notify(`Sync folder: ${m}`, "error"));
    await on<RecorderStatus>("recorder://status", (s) => (this.recorder = s));
    await on<unknown>("recorder://ended", () => {
      this.recorder = null;
      this.notify("Recording stopped because the disk is almost full. Everything recorded was saved.", "error");
      void this.refresh();
    });
    await on<Caption>("captions://caption", (c) => {
      if (c.kind === "final") {
        this.captions = [...this.captions.slice(-200), c];
        this.partial = null;
      } else {
        this.partial = c;
      }
    });
    await on<{ id: string; done: number; total: number }>("models://progress", () => {});
    await on<{ recovered_recordings: number }>("launch://report", (r) => {
      if (r.recovered_recordings > 0) {
        this.notify(`Recovered ${r.recovered_recordings} interrupted recording(s). They are being processed now.`);
      }
    });
  }
}

export const app = new AppModel();
