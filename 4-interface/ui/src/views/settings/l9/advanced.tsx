// Playbooks and Audit (os/9-evolution/README.md §14.1, §6.3, §18.1), the two advanced sections, read only when one is opened. Part of the
// page's chunk: measured, a chunk of their own saved 0.5 KB gzip when the page opens and cost 1 KB of the lazy total. A refused playbook
// says why in the node's words; an audit entry carries no free text.
import { useEffect, useState } from "react";
import { Button } from "../../../components/button";
import { getRepairs } from "../../../lib/api";
import type { RepairsAdapter } from "../../../lib/api/repairs";
import type { AuditEntry, Playbook } from "../../../lib/api/types";
import { useReRead } from "./fixes";
import { oneAtATime, quoted } from "./model";

const NOTE = "text-xs text-muted-foreground";

export function PlaybooksView({ list, failed }: { list: readonly Playbook[] | null; failed: boolean }) {
  return (
    <div className="flex flex-col gap-2" data-testid="playbooks">
      {failed ? <p className="text-xs text-destructive">The playbooks could not be read.</p> : null}
      {list === null && !failed ? <p className={NOTE}>Reading the playbooks.</p> : null}
      {list?.length === 0 ? <p className={NOTE}>This release has no playbook.</p> : null}
      <ul className="flex flex-col gap-2">
        {list?.map((p) => (
          <li key={p.slug} className="border border-border p-2 text-xs" data-testid="playbook-row">
            <p className="break-all font-mono text-foreground">
              {quoted(p.slug, 255)} <span className="text-muted-foreground">grammar {p.schema ?? "not read"}</span>
            </p>
            <p className="break-words text-muted-foreground">{p.state === "loaded" ? "loaded" : `refused: ${quoted(p.reason, 512) || "no reason given"}`}</p>
          </li>
        ))}
      </ul>
    </div>
  );
}

export async function listAllAudit(a: Pick<RepairsAdapter, "audit">): Promise<AuditEntry[]> {
  const out: AuditEntry[] = [];
  let after: number | undefined;
  for (;;) {
    const r = await a.audit({ ...(after === undefined ? {} : { after_seq: after }), limit: 1000 });
    out.push(...r.entries);
    if (r.next_after_seq === null || (after !== undefined && r.next_after_seq <= after)) return out;
    after = r.next_after_seq;
  }
}

/** Every field the entry holds; a hash is cut short. */
export function auditLine(e: AuditEntry): string {
  const out = [`${e.seq} ${quoted(e.kind, 32).replace(/_/g, " ")}`, `by ${quoted(e.by, 16)}`, `boot ${quoted(e.boot_id, 8)} at ${e.mono_ms} ms`];
  if (e.proposal_id) out.push(`proposal ${quoted(e.proposal_id, 128)}`);
  if (e.action_hash) out.push(`action ${quoted(e.action_hash.slice(0, 16), 16)}`);
  if (e.probe_result) out.push(`probe ${quoted(e.probe_result, 64)}`);
  if (e.revert_result) out.push(`revert ${quoted(e.revert_result, 64)}`);
  if (e.confirmer) out.push(`confirmed by ${quoted(e.confirmer, 32)}`);
  return out.join(" · ");
}

const PAGE = 50;

export function AuditView({ entries, failed }: { entries: readonly AuditEntry[] | null; failed: boolean }) {
  const [shown, setShown] = useState(PAGE);
  // The node lists the oldest first.
  const rows = [...(entries ?? [])].reverse();
  return (
    <div className="flex flex-col gap-2" data-testid="audit">
      {failed ? <p className="text-xs text-destructive">The audit trail could not be read.</p> : null}
      {entries === null && !failed ? <p className={NOTE}>Reading the audit trail.</p> : null}
      {entries?.length === 0 ? <p className={NOTE}>Nothing is recorded yet.</p> : null}
      <ul className="flex flex-col gap-1">
        {rows.slice(0, shown).map((e) => (
          <li key={e.seq} className="break-all border-b border-border pb-1 font-mono text-xs text-foreground" data-testid="audit-row">
            {auditLine(e)}
          </li>
        ))}
      </ul>
      {rows.length > shown ? (
        <Button size="sm" className="self-start" onClick={() => setShown(shown + PAGE)}>
          Show older ({rows.length - shown})
        </Button>
      ) : null}
    </div>
  );
}

function useList<T>(load: (a: RepairsAdapter) => Promise<T[]>): { list: T[] | null; failed: boolean; reload: () => void } {
  const [state, setState] = useState<{ list: T[] | null; failed: boolean }>({ list: null, failed: false });
  const [reload] = useState(() =>
    oneAtATime(async () => {
      try {
        const list = await load(await getRepairs());
        setState({ list, failed: false });
      } catch {
        setState((s) => ({ ...s, failed: true }));
      }
    }),
  );
  useEffect(() => reload(), [reload]);
  return { ...state, reload };
}

export function Playbooks() {
  const s = useList(async (a) => (await a.playbooks()).playbooks);
  return <PlaybooksView list={s.list} failed={s.failed} />;
}

export function Audit() {
  const s = useList(listAllAudit);
  useReRead(s.reload);
  return <AuditView entries={s.list} failed={s.failed} />;
}
