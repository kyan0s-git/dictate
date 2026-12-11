// Typed wrappers over the Rust commands (app/src-tauri/src/commands.rs).
import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";

export type Tier = "A" | "B" | "C";
export type SessionState = "idle" | "recording" | "paused" | "finalizing" | "ready" | "needs_attention" | "recovering" | "waiting";

export interface UiError { code: string; message: string; action: string }

export interface AppStatus {
  version: string;
  locked: boolean;
  needs_passphrase: boolean;
  first_run: boolean;
  key_source: "os_keychain" | "passphrase" | null;
  tier: Tier | null;
  demo_mode: boolean;
  recording: string | null;
  queue_len: number;
}

export interface Policy {
  audio_retention_days: number | null;
  session_retention_days: number | null;
  allow_cloud_llm: boolean;
  allow_voiceprints: boolean;
  redaction: "off" | "exports_and_cloud" | "everywhere";
}

export interface Workspace { id: string; name: string; kind: "course" | "project" | "personal"; policy: Policy }

export interface SessionRow {
  id: string;
  workspace_id: string;
  folder_id: string | null;
  title: string;
  state: SessionState;
  source: "mic" | "system" | "both" | "import";
  language: string | null;
  started_at: number | null;
  ended_at: number | null;
  duration_ms: number;
  created_at: number;
  tags: string[];
  /** Why a waiting session waits: for power, or set aside by the user. */
  wait: "power" | "later" | null;
}

export interface Word { text: string; start_ms: number; end_ms: number; confidence: number; speaker: number | null; overlap?: boolean }
export interface Segment { id: number; speaker: number | null; start_ms: number; end_ms: number; words: Word[] }
export interface TranscriptDoc { language: string | null; model_ids: string[]; segments: Segment[]; gaps: [number, number][] }

export interface NoteItem { text: string; citations: number[]; verified: boolean }
export interface NoteSection { key: string; title: string; items: NoteItem[] }
export interface NoteDoc { template: string; title: string | null; summary: string; sections: NoteSection[]; generator: string; dropped_unsupported: number; summary_dropped?: number }

export interface JobRow { stage: string; status: "pending" | "running" | "done" | "failed" | "skipped"; attempt: number; error_code: string | null }

export interface SessionDetail {
  session: SessionRow;
  transcript_kind: "live" | "final" | "edited" | null;
  transcript: TranscriptDoc | null;
  note: { id: number; template: string; model_id: string; created_at: number; body: NoteDoc } | null;
  speakers: [number, string][];
  jobs: JobRow[];
  markers: [number, string][];
  template: string | null;
  /** Speaker priorities: the main speaker the notes centre on, and who is left out of them. */
  roles: { focus: number | null; others: number[]; left_out?: number[]; user_set?: boolean } | null;
  /** Segments the notes leave out (shown dimmed): side remarks, and left-out speakers. */
  kept_out: number[];
  wait: "power" | "later" | null;
  energy: EnergyReport | null;
  clean_audio: boolean;
}

export interface StageCost { stage: string; wall_ms: number; cpu_ms: number }
export interface EnergyReport {
  stages: StageCost[];
  asr_hardware: "neural_engine" | "cpu";
  asr_note?: string;
  profile: "efficient" | "low_power";
  complete: boolean;
}
export type BatterySetting = "efficient" | "low_power" | "wait";
/** Processing paused as a whole (survives a restart), and the job it holds. */
export interface ProcessingStatus {
  paused: boolean;
  running: string | null;
}

export interface PowerInfo {
  status: { source: "ac" | "battery" | "unknown"; percent: number | null };
  setting: BatterySetting;
  engine: "neural_engine" | "cpu";
}

export interface SearchHit { session_id: string; session_title: string; seg_id: number; start_ms: number; snippet: string }
export interface Device { name: string; is_default: boolean; is_loopback: boolean }
export interface SystemAudioSupport { supported: boolean; note: string }
export interface CatalogEntry {
  id: string; version: string; role: string; kind: string; license: string; attribution?: string;
  tiers: Tier[]; languages: string[]; size: number;
  installed: boolean; recommended: boolean; installing: boolean;
}
export interface RecorderStatus {
  session_id: string; elapsed_ms: number; levels_dbfs: number[]; clipped: boolean;
  paused: boolean; disk: "ok" | "low" | "very_low" | "full"; captions_dropped_ms: number;
}
export interface Caption { kind: "partial" | "final"; start_ms: number; text: string }
export interface AuditRecord { at: string; actor: string; action: string; object: string; hash: string }

export type ExportFormat = "markdown" | "txt" | "srt" | "vtt" | "json";

export const api = {
  appStatus: () => invoke<AppStatus>("app_status"),
  unlock: (passphrase: string) => invoke<void>("unlock", { passphrase }),
  setTier: (tier: Tier | null) => invoke<void>("set_tier", { tier }),
  listWorkspaces: () => invoke<Workspace[]>("list_workspaces"),
  createWorkspace: (name: string, kind: Workspace["kind"], policy?: Policy) => invoke<Workspace>("create_workspace", { name, kind, policy }),
  updateWorkspace: (workspaceId: string, name: string, kind: Workspace["kind"]) => invoke<void>("update_workspace", { workspaceId, name, kind }),
  deleteWorkspace: (workspaceId: string, moveTo?: string) => invoke<void>("delete_workspace", { workspaceId, moveTo }),
  moveSessions: (ids: string[], workspaceId: string) => invoke<void>("move_sessions", { ids, workspaceId }),
  deleteSessions: (ids: string[]) => invoke<void>("delete_sessions", { ids }),
  syncNow: () => invoke<{ written: number; unchanged: number; committed: boolean; git_error: string | null }>("sync_now"),
  replaceInSession: (id: string, find: string, replace: string, remember: boolean) => invoke<number>("replace_in_session", { id, find, replace, remember }),
  setWorkspacePolicy: (workspaceId: string, policy: Policy) => invoke<void>("set_workspace_policy", { workspaceId, policy }),
  listSessions: (workspaceId?: string) => invoke<SessionRow[]>("list_sessions", { workspaceId }),
  sessionDetail: (id: string) => invoke<SessionDetail>("session_detail", { id }),
  search: (query: string) => invoke<SearchHit[]>("search", { query }),
  renameSession: (id: string, title: string) => invoke<void>("rename_session", { id, title }),
  setTags: (id: string, tags: string[]) => invoke<void>("set_tags", { id, tags }),
  setSpeakerPriority: (id: string, label: number, priority: SpeakerPriority) =>
    invoke<void>("set_speaker_priority", { id, label, priority }),
  renameSpeaker: (id: string, label: number, name: string) => invoke<void>("rename_speaker", { id, label, name }),
  listTemplates: () => invoke<[string, string][]>("list_templates"),
  setTemplate: (id: string, template: string) => invoke<void>("set_template", { id, template }),
  rerun: (id: string, from: string) => invoke<void>("rerun", { id, from }),
  deleteSession: (id: string) => invoke<void>("delete_session", { id }),
  exportSession: (id: string, format: ExportFormat, path: string) => invoke<void>("export_session", { req: { id, format, path } }),
  sessionAudio: (id: string, clean = false) => invoke<ArrayBuffer>("session_audio", { id, clean }),
  listDevices: () => invoke<Device[]>("list_devices"),
  systemAudioSupport: () => invoke<SystemAudioSupport>("system_audio_support"),
  startRecording: (req: { workspace_id: string; title: string; use_mic: boolean; mic_device: string | null; system_device: string | null; live_captions: boolean }) =>
    invoke<string>("start_recording", { req }),
  pauseRecording: () => invoke<void>("pause_recording"),
  resumeRecording: () => invoke<void>("resume_recording"),
  mark: (label: string) => invoke<number>("mark", { label }),
  stopRecording: () => invoke<string>("stop_recording"),
  importFiles: (workspaceId: string, paths: string[]) => invoke<string[]>("import_files", { workspaceId, paths }),
  modelsCatalog: () => invoke<CatalogEntry[]>("models_catalog"),
  installModel: (id: string) => invoke<void>("install_model", { id }),
  cancelInstall: (id: string) => invoke<void>("cancel_install", { id }),
  removeModel: (id: string) => invoke<void>("remove_model", { id }),
  getSettings: (keys: string[]) => invoke<Record<string, string | null>>("get_settings", { keys }),
  setSetting: (key: string, value: string) => invoke<void>("set_setting", { key, value }),
  auditLog: () => invoke<{ records: AuditRecord[]; chain_ok: boolean; first_bad: number | null }>("audit_log"),
  backupNow: () => invoke<string>("backup_now"),
  powerStatus: () => invoke<PowerInfo>("power_status"),
  processNow: (id: string) => invoke<void>("process_now", { id }),
  processLater: (id: string) => invoke<void>("process_later", { id }),
  processingStatus: () => invoke<ProcessingStatus>("processing_status"),
  setProcessingPaused: (paused: boolean) => invoke<ProcessingStatus>("set_processing_paused", { paused }),
};

export function on<T>(event: string, cb: (payload: T) => void): Promise<UnlistenFn> {
  return listen<T>(event, (e) => cb(e.payload));
}

export function errText(e: unknown): string {
  if (e && typeof e === "object" && "action" in e) {
    const u = e as UiError;
    return `${u.action} (${u.code})`;
  }
  return String(e);
}

export function clock(ms: number): string {
  const s = Math.floor(ms / 1000);
  const h = Math.floor(s / 3600);
  const m = Math.floor((s % 3600) / 60);
  const ss = String(s % 60).padStart(2, "0");
  return h > 0 ? `${h}:${String(m).padStart(2, "0")}:${ss}` : `${String(m).padStart(2, "0")}:${ss}`;
}

/** "1 recording", "3 recordings". */
export function plural(n: number, one: string, many = `${one}s`): string {
  return `${n} ${n === 1 ? one : many}`;
}

const LANGS: Record<string, string> = { en: "English", de: "German", es: "Spanish", fr: "French", it: "Italian", nl: "Dutch", pt: "Portuguese", pl: "Polish" };
export function languageName(code: string): string {
  return LANGS[code] ?? code.toUpperCase();
}

export function bytes(n: number): string {
  if (n >= 1e9) return `${(n / 1e9).toFixed(1)} GB`;
  if (n >= 1e6) return `${(n / 1e6).toFixed(0)} MB`;
  return `${(n / 1e3).toFixed(0)} KB`;
}

export const STATE_LABEL: Record<SessionState, string> = {
  idle: "Not started",
  recording: "Recording",
  paused: "Paused",
  finalizing: "Processing",
  ready: "Ready",
  needs_attention: "Needs attention",
  recovering: "Recovering",
  waiting: "Waiting",
};

/** The status word for a session, with the reason when it waits. */
export function stateLabel(state: SessionState, wait: "power" | "later" | null | undefined): string {
  if (state === "waiting") return wait === "later" ? "Process later" : "Waiting for power";
  return STATE_LABEL[state];
}

/** "1 min 40 s", "45 s", "2 h 5 min". */
export function duration(ms: number): string {
  const s = Math.round(ms / 1000);
  if (s < 60) return `${s} s`;
  const m = Math.floor(s / 60);
  if (m < 60) return s % 60 ? `${m} min ${s % 60} s` : `${m} min`;
  return `${Math.floor(m / 60)} h ${m % 60} min`;
}

/** What a processing stage does, in plain words. */
export const STAGE_LABEL: Record<string, string> = {
  diarize: "finding speakers",
  asr: "transcribing",
  align: "lining up words and speakers",
  notes: "writing notes",
  transcode: "compressing audio",
};
export function stageName(stage: string): string {
  return STAGE_LABEL[stage] ?? stage;
}

const ROLE_LABEL: Record<string, string> = {
  final_asr: "Transcription",
  live_asr: "Live captions",
  llm: "Notes",
  segmentation: "Speaker detection",
  embedding: "Voice matching",
  vad: "Speech detection",
  denoiser: "Noise reduction",
  voice_extractor: "Voice separation",
};
export function roleName(role: string): string {
  return ROLE_LABEL[role] ?? role.replaceAll("_", " ");
}

/** How much a speaker counts in the notes. */
export type SpeakerPriority = "focus" | "normal" | "leave_out";

export function speakerPriority(d: SessionDetail, label: number): SpeakerPriority {
  if (d.roles?.focus === label) return "focus";
  if (d.roles?.left_out?.includes(label)) return "leave_out";
  return "normal";
}

/** A segment the notes leave out: shown dimmed in the transcript. */
export function isKeptOut(d: SessionDetail, segId: number): boolean {
  return d.kept_out.includes(segId);
}

export function speakerName(d: SessionDetail, label: number | null): string {
  if (label === null) return "Speaker";
  const named = d.speakers.find(([l]) => l === label);
  if (named) return named[1];
  if (d.session.source === "both" && label === 0) return "You";
  return `Speaker ${label + 1}`;
}
