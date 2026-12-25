// A draft's download screen (os/9-evolution/README.md §9 item 1, §14.1): both files are shown in full before either can be saved, and the
// full node id goes into them only when the person ticks it. The node renders the files; this screen never edits them.
import { useEffect, useReducer, useState, type ReactNode } from "react";
import { redirectIfUnauthenticated } from "../../../app/AuthGate";
import { Badge } from "../../../components/badge";
import { Button } from "../../../components/button";
import { getRepairs } from "../../../lib/api";
import type { RepairsAdapter } from "../../../lib/api/repairs";
import type { Draft } from "../../../lib/api/types";
import { useReRead } from "./fixes";
import { oneAtATime, quoted, repairProblem } from "./model";

export interface DraftFiles {
  /** The `git am` mbox and the pull request text, as the node rendered them. */
  mbox: string;
  pr: string;
}

export const INCLUDE_ID_TEXT = "Include the node id. Publishing it links your GitHub account to this node's permanent identity.";

/** A character that does not show, or reorders or breaks the text, is written by its number: the screen says what the file holds. */
export const visible = (s: string): string =>
  s.replace(/(?![\t\n])[\p{Cc}\p{Cf}\p{Zl}\p{Zp}\p{Default_Ignorable_Code_Point}]/gu, (c) => `<U+${c.codePointAt(0)!.toString(16).toUpperCase().padStart(4, "0")}>`);

export const mboxName = (fixId: string): string => `fix-${fixId.replace(/[^A-Za-z0-9._-]/g, "").slice(0, 64)}.mbox`;

export function saveText(name: string, text: string): void {
  const url = URL.createObjectURL(new Blob([text], { type: "text/plain;charset=utf-8" }));
  const a = document.createElement("a");
  a.href = url;
  a.download = name;
  a.click();
  URL.revokeObjectURL(url);
}

export interface DraftScreenProps {
  id: string;
  includeNodeId: boolean;
  /** The files rendered for this tick; null while they are not loaded, so nothing unseen is saved. */
  files: DraftFiles | null;
  onIncludeNodeId: (v: boolean) => void;
}

/** The text of a file as it is shown, worked out once per rendering: up to 1 MiB each, and the list around it renders often. */
const shownTexts = new WeakMap<DraftFiles, DraftFiles>();
function shownFiles(f: DraftFiles): DraftFiles {
  let s = shownTexts.get(f);
  if (!s) {
    s = { mbox: visible(f.mbox), pr: visible(f.pr) };
    shownTexts.set(f, s);
  }
  return s;
}

const PRE = "max-h-96 overflow-auto whitespace-pre-wrap break-words border border-border bg-secondary/20 p-2 font-mono text-xs text-foreground [unicode-bidi:isolate]";

/** The tick comes first: `children` (what starts the fetch) follow it, so the choice is made before the export. */
export function DraftScreen({ id, includeNodeId, files, onIncludeNodeId, busy = false, children }: DraftScreenProps & { busy?: boolean; children?: ReactNode }) {
  const text = files ? shownFiles(files) : null;
  const parts: [string, string, string, string][] =
    files && text
      ? [
          ["Download mbox", mboxName(id), files.mbox, text.mbox],
          ["Download PR.md", "PR.md", files.pr, text.pr],
        ]
      : [];
  return (
    <div className="flex flex-col gap-3" data-testid="draft-screen">
      <label className="flex items-start gap-2 text-xs text-foreground">
        <input type="checkbox" checked={includeNodeId} disabled={busy} onChange={(e) => onIncludeNodeId(e.target.checked)} />
        <span>{INCLUDE_ID_TEXT}</span>
      </label>
      {children}
      {files === null ? <p className="text-xs text-muted-foreground">The two files are not loaded, so there is nothing to save yet.</p> : null}
      {parts.map(([label, name, saved, seen]) => (
        <div key={name} className="flex flex-col gap-2">
          <p className="break-all font-mono text-xs text-muted-foreground">{name}</p>
          <pre className={PRE}>{seen}</pre>
          <Button size="sm" className="self-start" onClick={() => saveText(name, saved)}>
            {label}
          </Button>
        </div>
      ))}
    </div>
  );
}

// ---------------------------------------------------------------- the drafts in Fixes (§14.1, §9 item 1)

/** Said before the first fetch: the mbox download is the export. */
export const EXPORT_WARNING = "Showing the files fetches the mbox, and that is the export: the node marks this draft exported, even if you save nothing.";

/** The whole list; a row can come again on a later page after an export, so the newest copy of an id is kept. Newest first. */
export async function listAllDrafts(a: Pick<RepairsAdapter, "drafts">): Promise<Draft[]> {
  const byId = new Map<string, Draft>();
  let after: number | undefined;
  for (;;) {
    const r = await a.drafts({ ...(after === undefined ? {} : { after_seq: after }), limit: 1000 });
    for (const d of r.drafts) {
      byId.delete(d.id);
      byId.set(d.id, d);
    }
    if (r.next_after_seq === null || (after !== undefined && r.next_after_seq <= after)) return [...byId.values()].reverse();
    after = r.next_after_seq;
  }
}

/**
 * The list in the order the page already shows it, with drafts not seen before on top. An export moves a draft's `seq`, and the row just
 * opened must not move under the person.
 */
export function draftsReader(load: () => Promise<Pick<RepairsAdapter, "drafts">>, on: (drafts: Draft[] | null, problem: string | null) => void): () => void {
  let order: string[] = [];
  return oneAtATime(async () => {
    try {
      const list = await listAllDrafts(await load());
      const byId = new Map(list.map((d) => [d.id, d]));
      const held = new Set(order);
      order = [...list.filter((d) => !held.has(d.id)).map((d) => d.id), ...order.filter((id) => byId.has(id))];
      on(order.map((id) => byId.get(id)!), null);
    } catch (err) {
      on(null, repairProblem(err));
    }
  });
}

/**
 * One draft's two files, held per state of the node id tick: a rendering is fetched once, and one made for the other state is never
 * returned. `PR.md` is fetched first because it changes nothing, so a failure there exports nothing.
 */
export function draftFetcher(load: () => Promise<Pick<RepairsAdapter, "draftMbox" | "draftPr">>, id: string) {
  const held = new Map<boolean, DraftFiles>();
  const going = new Map<boolean, Promise<void>>();
  return {
    files: (includeNodeId: boolean): DraftFiles | null => held.get(includeNodeId) ?? null,
    fetch(includeNodeId: boolean): Promise<void> {
      if (held.has(includeNodeId)) return Promise.resolve();
      let p = going.get(includeNodeId);
      if (!p) {
        p = (async () => {
          const a = await load();
          const pr = await a.draftPr(id, includeNodeId);
          const mbox = await a.draftMbox(id, includeNodeId);
          held.set(includeNodeId, { mbox, pr });
        })().finally(() => going.delete(includeNodeId));
        going.set(includeNodeId, p);
      }
      return p;
    },
  };
}

export interface DraftPanelProps {
  draft: Pick<Draft, "id" | "state">;
  includeNodeId: boolean;
  files: DraftFiles | null;
  busy: boolean;
  problem: string | null;
  onShow: () => void;
  onIncludeNodeId: (v: boolean) => void;
}

/** An opened draft: what the fetch does is said before the button that does it. */
export function DraftPanel({ draft: d, includeNodeId, files, busy, problem, onShow, onIncludeNodeId }: DraftPanelProps) {
  return (
    <DraftScreen id={d.id} includeNodeId={includeNodeId} files={files} busy={busy} onIncludeNodeId={onIncludeNodeId}>
      {files === null ? (
        <>
          <p className="text-xs text-foreground">{d.state === "open" ? EXPORT_WARNING : "This draft is already marked exported."}</p>
          <Button size="sm" className="self-start" loading={busy} onClick={onShow}>
            Show the two files
          </Button>
        </>
      ) : null}
      {problem ? (
        <p role="alert" className="text-xs text-destructive">
          {problem}
        </p>
      ) : null}
    </DraftScreen>
  );
}

/**
 * What one row holds. The files given are always the ones for the tick as it stands. The list is read again after every try, a failed
 * one too: the node may have marked the draft exported before the answer was lost.
 */
export function draftRow(fetcher: ReturnType<typeof draftFetcher>, on: { exported: () => void; changed: () => void }) {
  let includeNodeId = false;
  let busy = false;
  let problem: string | null = null;
  return {
    view: () => ({ includeNodeId, files: fetcher.files(includeNodeId), busy, problem }),
    tick(v: boolean): void {
      includeNodeId = v;
      problem = null;
      on.changed();
    },
    async show(): Promise<void> {
      if (busy) return;
      busy = true;
      problem = null;
      on.changed();
      try {
        await fetcher.fetch(includeNodeId);
      } catch (err) {
        if (!redirectIfUnauthenticated(err)) problem = repairProblem(err);
      } finally {
        busy = false;
        on.changed();
        on.exported();
      }
    },
  };
}

export function DraftRow({ draft: d, onExported }: { draft: Draft; onExported: () => void }) {
  const [, redraw] = useReducer((n: number) => n + 1, 0);
  const [row] = useState(() => draftRow(draftFetcher(getRepairs, d.id), { exported: onExported, changed: redraw }));
  const [open, setOpen] = useState(false);
  return (
    <li className="flex flex-col gap-2 border border-border p-3" data-testid="draft-row">
      <div className="flex flex-wrap items-center gap-x-3 gap-y-1">
        <p className="min-w-0 flex-1 break-words text-sm text-foreground">{quoted(d.title, 256)}</p>
        <Badge>{d.class === "kb" ? "knowledge-base note" : "code"}</Badge>
        <Badge className="border-foreground text-foreground">{d.state}</Badge>
      </div>
      {d.incident_id ? <p className="break-all font-mono text-xs text-muted-foreground">{quoted(d.incident_id, 64)}</p> : null}
      <Button size="sm" className="self-start" aria-expanded={open} onClick={() => setOpen(!open)}>
        {open ? "Close" : "Open this draft"}
      </Button>
      {open ? <DraftPanel draft={d} {...row.view()} onShow={() => void row.show()} onIncludeNodeId={row.tick} /> : null}
    </li>
  );
}

const PAGE = 50;

export function DraftsView({ drafts, problem, onExported }: { drafts: readonly Draft[] | null; problem: string | null; onExported: () => void }) {
  const [shown, setShown] = useState(PAGE);
  return (
    <div className="flex flex-col gap-2" data-testid="drafts">
      <h3 className="text-[10px] uppercase tracking-widest text-muted-foreground">drafts</h3>
      {problem ? <p className="text-xs text-destructive">The list of drafts could not be read. {problem}</p> : null}
      {drafts === null && !problem ? <p className="text-xs text-muted-foreground">The drafts are not loaded yet.</p> : null}
      {drafts?.length === 0 && !problem ? <p className="text-xs text-muted-foreground">No draft is held.</p> : null}
      <ul className="flex flex-col gap-3">
        {drafts?.slice(0, shown).map((d) => (
          <DraftRow key={d.id} draft={d} onExported={onExported} />
        ))}
      </ul>
      {drafts && drafts.length > shown ? (
        <button type="button" className="self-start text-xs underline" onClick={() => setShown(shown + PAGE)}>
          Show older ({drafts.length - shown})
        </button>
      ) : null}
    </div>
  );
}

export function DraftsSection() {
  const [state, setState] = useState<{ drafts: Draft[] | null; problem: string | null }>({ drafts: null, problem: null });
  const [reload] = useState(() => draftsReader(getRepairs, (drafts, problem) => setState((s) => ({ drafts: drafts ?? s.drafts, problem }))));
  useEffect(() => reload(), [reload]);
  useReRead(reload);
  return <DraftsView drafts={state.drafts} problem={state.problem} onExported={reload} />;
}
