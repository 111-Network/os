// Pure helpers for the Storage page (os/8-storage/README.md §4, §13, §15.4). No React and no DOM; the adapter is only a type here, so
// nothing of Layer 8's adapter is pulled into a chunk by this file.
import { consentOf, formatBytes } from "../../../lib/api/bridge";
import type { StorageAdapter } from "../../../lib/api/storage";
import type { ConsentRequired, StorageClass, StorageClassId, StorageExportOfferRequest, StorageNotice, StorageStatus, StorageStore } from "../../../lib/api/types";
import type { ConsentOutcome } from "../../messages/net/consent";

/** §4.7, verbatim. */
export const PRUNE_COPY =
  "Nothing here is deleted because of its age. When the space set aside is used up, copies that can be fetched again go first, oldest first; your own messages, contacts and anything waiting to be sent stay.";
/** §2.1: what encryption at rest buys. */
export const ENCRYPTION_COPY =
  "The stores are encrypted with a key that comes from your node's keys, which your 12 words recover. That protects copied files, backups and synced folders. It does not protect a stolen disk whose identity folder can be read, or a program running as the node's own user, such as the local agent.";

/** §13.2's command lines. */
export const STOP_COMMAND = "sudo systemctl stop 111node";
export const EXPORT_COMMAND = "111 store export --out <file>";
export const IMPORT_COMMAND = "111 store import --from <file>";
export const START_COMMAND = "sudo systemctl start 111node";

const CLASS_LABEL: Record<StorageClassId, string> = {
  fabric: "Messages and mail",
  agent: "Agent state",
  heal: "Repair records",
  logs: "Logs",
  datasets: "Datasets",
  updates: "Updates",
  components: "Components cache",
  bridge: "Bridge accounts",
  kb: "Knowledge base",
};
export const classLabel = (id: string): string => (Object.prototype.hasOwnProperty.call(CLASS_LABEL, id) ? CLASS_LABEL[id as StorageClassId] : "unknown");

export const sizeText = (bytes: number, atLeast?: boolean): string => `${atLeast ? "at least " : ""}${formatBytes(bytes)}`;

export const diskText = (d: { free: number; total: number }): string => `${formatBytes(d.free)} free of ${formatBytes(d.total)}`;
export const usedPercent = (d: { free: number; total: number }): number => (d.total > 0 ? Math.min(100, Math.max(0, Math.round(((d.total - d.free) / d.total) * 100))) : 0);

/** §4.2 item 1: the rule behind the figure. */
export function ruleText(rule: StorageStatus["keep"]["rule"]): string {
  if (rule === "termux") return "the smaller of 2 GiB and 10 % of free space, for a Termux node";
  if (rule === "hub") return "the smaller of 25 % of the disk and the free space above the reserve, for a hub";
  if (rule === "linux") return "the smaller of 2 GiB and 15 % of free space";
  return "your own figure";
}

/** §4.2 item 2: turning the hub role on later does not recompute the figure; the page suggests the 25 % one. */
export function hubSuggestion(s: StorageStatus, hub: boolean): number | null {
  if (!hub || s.keep.rule === "hub") return null;
  const n = Math.floor(Math.min(s.disk.total / 4, s.disk.free - s.disk.floor));
  return n > s.keep.bytes ? n : null;
}

/** §4.2 item 4: the Transit quota keeps its figure; the scaled one (a quarter of the messages share) is only a suggestion. */
export function transitSuggestion(s: StorageStatus): number | null {
  const cap = s.classes.find((c) => c.id === "fabric")?.cap;
  return typeof cap === "number" && cap > 0 ? Math.floor(cap / 4) : null;
}

export type OfferClass = StorageExportOfferRequest["class"];
const PRUNED: Record<OfferClass, string> = { fabric: "messages", agent: "conversations", heal: "repair records" };

/** §4.5: the classes whose export offer is unanswered. A class still `full` after its answer has none. */
export const offers = (s: StorageStatus): Array<StorageClass & { id: OfferClass }> =>
  s.classes.filter((c): c is StorageClass & { id: OfferClass } => Object.prototype.hasOwnProperty.call(PRUNED, c.id) && c.export_offer_needed);
/** Classes whose offer is answered and which wait for the next pass to make room. */
export const awaitingRoom = (s: StorageStatus): StorageClass[] => s.classes.filter((c) => c.full && !c.export_offer_needed);
export const offerText = (cls: OfferClass): string =>
  `Your oldest ${PRUNED[cls]} will be removed to make room. You can export them first with \`111 store export\` (Settings → Storage → Export shows how), or let them go.`;

export const storeWords = (store: StorageStore): string => (store === "fabric" ? "messages" : "the agent's history and repair records");

export interface SetAside {
  file: string;
  bytes: number;
  store: StorageStore;
  damaged: boolean;
}

/** The `set_aside_store` notices. The store is the file's own (`state.db…` is node-state, else the message store). */
export function setAside(notices: readonly StorageNotice[]): SetAside[] {
  return notices.flatMap((n) =>
    n.kind === "set_aside_store" && typeof n.file === "string" && n.file !== ""
      ? [{ file: n.file, bytes: n.bytes ?? 0, store: n.store ?? (n.file.startsWith("state.db") ? "node_state" : "fabric"), damaged: /\.damaged-\d+$/.test(n.file) }]
      : [],
  );
}
export const asideKind = (file: string): string => (/\.damaged-\d+$/.test(file) ? "damaged" : /\.rolled-back-v\d+$/.test(file) ? "rolled back" : /\.replaced-\d+$/.test(file) ? "replaced by an import" : "set aside");

export const refusedUpdates = (notices: readonly StorageNotice[]): Array<StorageNotice & { release: string; store: StorageStore }> =>
  notices.filter((n): n is StorageNotice & { release: string; store: StorageStore } => n.kind === "update_refused_space" && typeof n.release === "string" && typeof n.store === "string");

export const unreadableFiles = (notices: readonly StorageNotice[]): number => notices.find((n) => n.kind === "unreadable_agent_files")?.count ?? 0;

/** A cap typed in whole megabytes, as bytes; null when it is not one. */
export function parseMb(text: string): number | null {
  const t = text.trim();
  const n = /^\d{1,9}$/.test(t) ? Number(t) : 0;
  return n >= 1 ? n * 1_000_000 : null;
}

/** What Save would do with the typed text: the bytes, their echo, and the question to answer first when they are less than in force. */
export function capPlan(text: string, value: number | null): { bytes: number | null; echo: string | null; confirm: string | null } {
  const bytes = parseMb(text);
  if (bytes === null) return { bytes, echo: null, confirm: null };
  const echo = formatBytes(bytes);
  const lower = value !== null && bytes < value;
  return { bytes, echo, confirm: lower ? `Lower it from ${formatBytes(value)} to ${echo}; what no longer fits is removed` : null };
}

export interface CallState {
  pending: boolean;
  error: string | null;
  note: string | null;
}
export const IDLE: CallState = { pending: false, error: null, note: null };

export interface WriteDeps {
  /** The consent round trip around `call` (`useConsentFlow().attempt`). */
  attempt<T>(call: (hash?: string, consent?: ConsentRequired) => Promise<T>): Promise<ConsentOutcome<T>>;
  storage(): Promise<StorageAdapter>;
  set(state: CallState): void;
  refresh(): void;
  unauthenticated(err: unknown): boolean;
  errorText(err: unknown): string;
}

/** A write of the page, repeated with the hash (and the consent it belongs to) once the person confirms. */
export type StorageWrite = (storage: StorageAdapter, hash: string | undefined, consent?: ConsentRequired) => Promise<unknown>;

/** A consent for another act than the one just confirmed, carried out of the round trip so it is asked as its own question. */
class NextQuestion {
  constructor(readonly owed: unknown) {}
}

/** §7.8: the override is "a second explicit tap with its own text", not the first text changed: each action starts its own round trip. */
async function confirmed(deps: WriteDeps, storage: StorageAdapter, write: StorageWrite): Promise<ConsentOutcome<unknown>> {
  let owed: unknown;
  for (;;) {
    let first = owed;
    const out = await deps.attempt(async (hash, consent) => {
      if (first !== undefined) {
        const error = first;
        first = undefined;
        throw error;
      }
      try {
        return await write(storage, hash, consent);
      } catch (error) {
        const next = consentOf(error);
        if (consent && next && next.action !== consent.action) throw new NextQuestion(error);
        throw error;
      }
    });
    if (out.ok || out.cancelled || !(out.error instanceof NextQuestion)) return out;
    owed = out.error.owed;
  }
}

/** One write of the page: pending while it runs, idle when the person cancelled, the node's words when it failed. */
export async function runStorageWrite(deps: WriteDeps, write: StorageWrite, done: string): Promise<boolean> {
  deps.set({ pending: true, error: null, note: null });
  try {
    const storage = await deps.storage();
    const out = await confirmed(deps, storage, write);
    if (out.ok) {
      deps.set({ pending: false, error: null, note: done });
      deps.refresh();
      return true;
    }
    if (out.cancelled) {
      deps.set(IDLE);
      return false;
    }
    throw out.error;
  } catch (err) {
    if (!deps.unauthenticated(err)) deps.set({ pending: false, error: deps.errorText(err), note: null });
    return false;
  }
}
