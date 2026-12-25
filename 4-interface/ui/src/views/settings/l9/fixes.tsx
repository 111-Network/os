// Fixes (os/9-evolution/README.md §14.1, §11.4, §11.5): the fixes received and sent. A received one has no accept here: it has a link to its
// review screen. Everything a sender wrote is untrusted and drawn as text. No frame carries a fix, so the list is read when the page opens
// and when the proposals or the incidents change; no timer.
import { useEffect, useState, type ReactNode } from "react";
import { hrefTo } from "../../../app/location";
import { Badge } from "../../../components/badge";
import { Panel } from "../../../components/panel";
import { apiStore, getRepairs } from "../../../lib/api";
import { contactName } from "../../../lib/api/contacts";
import { useContacts } from "../../../lib/api/hooks";
import type { RepairsAdapter } from "../../../lib/api/repairs";
import type { Contact, Fix, NodeId } from "../../../lib/api/types";
import { oneAtATime, quoted, reviewHref } from "./model";

/** A node's name as this node holds it, else its id cut short. */
export function nodeName(id: NodeId, contacts: readonly Contact[] | null): string {
  const c = contacts?.find((x) => x.node_id === id);
  return c ? quoted(contactName(c), 64) : `${quoted(id.slice(0, 8), 8)}…${quoted(id.slice(-4), 4)}`;
}

/** What the page says of a fix (§11.4). */
export function fixShownText(f: Pick<Fix, "shown" | "state">): string {
  if (f.state === "refused") return "refused";
  if (f.state === "decided") return "decided";
  switch (f.shown) {
    case "does_not_apply_yet":
      return "does not apply here yet";
    case "does_not_apply":
      return "does not apply here";
    case "needs_later_release":
      return "needs a later release";
    case "proposal":
      return "waiting for your review";
    case "sent":
      return "sent";
    default:
      return "state not known";
  }
}

/** §11.5: a count of other owners' signed vouches, never a claim of this node's. */
export function vouchText(v: Fix["vouches"]): string {
  return v.reverted > 0 ? `accepted by ${v.accepted}, reverted by ${v.reverted}` : `accepted by ${v.accepted}`;
}

export const TOO_LARGE = "Too large for a carrier: more than 2,937 B sealed.";

export async function listAllFixes(a: Pick<RepairsAdapter, "fixes">): Promise<Fix[]> {
  const out: Fix[] = [];
  let after: number | undefined;
  for (;;) {
    const r = await a.fixes({ ...(after === undefined ? {} : { after_seq: after }), limit: 1000 });
    out.push(...r.fixes);
    if (r.next_after_seq === null || (after !== undefined && r.next_after_seq <= after)) return out;
    after = r.next_after_seq;
  }
}

export interface FixesState {
  fixes: Fix[] | null;
  failed: boolean;
  reload: () => void;
}

/** The whole list, one walk at a time (`oneAtATime`); null when it could not be read. */
export function fixesReader(load: () => Promise<Pick<RepairsAdapter, "fixes">>, on: (list: Fix[] | null) => void): () => void {
  return oneAtATime(async () => {
    try {
      on(await listAllFixes(await load()));
    } catch {
      on(null);
    }
  });
}

/** The fixes the node holds, read now and again when the proposals, the incidents or the store's `reset` move. */
export function useFixes(): FixesState {
  const [state, setState] = useState<{ fixes: Fix[] | null; failed: boolean }>({ fixes: null, failed: false });
  const [reload] = useState(() => fixesReader(getRepairs, (list) => setState((s) => ({ fixes: list ?? s.fixes, failed: list === null }))));
  useEffect(() => reload(), [reload]);
  useReRead(reload);
  return { ...state, reload };
}

/** No frame carries a fix, a draft or an audit entry: read again when the proposals, the incidents or the store's `reset` move. */
export function useReRead(reload: () => void): void {
  useEffect(() => {
    let { proposals, incidents, meta } = apiStore.getState();
    return apiStore.subscribe(() => {
      const now = apiStore.getState();
      const moved = now.proposals !== proposals || now.incidents !== incidents || now.meta !== meta;
      ({ proposals, incidents, meta } = now);
      if (moved) reload();
    });
  }, [reload]);
}

export function FixRow({ fix: f, contacts }: { fix: Fix; contacts: readonly Contact[] | null }) {
  const sent = f.direction === "sent";
  const reviewable = !sent && f.state !== "decided" && f.state !== "refused" && f.shown === "proposal" && f.proposal_id !== null;
  const at = f.fingerprint;
  return (
    <li className="flex flex-col gap-2 border border-border p-3" data-testid="fix-row" data-direction={f.direction}>
      <div className="flex flex-wrap items-center gap-x-3 gap-y-1">
        <p className="min-w-0 flex-1 break-words text-sm text-foreground">
          {at ? `${quoted(at.subject, 64)}: ${quoted(at.reason_code, 64).replace(/_/g, " ")}` : "A fix this release cannot read"}
          {sent ? null : <span className="text-muted-foreground"> from {nodeName(f.author, contacts)}</span>}
        </p>
        <Badge className="border-foreground text-foreground">{fixShownText(f)}</Badge>
      </div>
      {f.cause_id ? (
        <p className="break-all text-xs text-muted-foreground">
          Cause: <span className="font-mono">{quoted(f.cause_id, 24)}</span>
        </p>
      ) : null}
      {sent ? (
        <p className="text-xs text-muted-foreground">
          {vouchText(f.vouches)} · {f.sealed_size} B sealed
        </p>
      ) : null}
      {sent && !f.fits_carrier ? <p className="text-xs text-destructive">{TOO_LARGE}</p> : null}
      {reviewable ? (
        <a className="self-start text-xs underline" href={hrefTo(reviewHref(f.proposal_id!))}>
          Review this fix
        </a>
      ) : null}
    </li>
  );
}

const PAGE = 50;

export function FixesSection({ fixes, failed, children }: { fixes: readonly Fix[] | null; failed: boolean; children?: ReactNode }) {
  const contacts = useContacts();
  const [shown, setShown] = useState(PAGE);
  // The node lists the oldest first.
  const rows = [...(fixes ?? [])].reverse();
  const part = (direction: Fix["direction"], title: string, none: string) => {
    const mine = rows.filter((f) => f.direction === direction);
    return (
      <div className="flex flex-col gap-2">
        <h3 className="text-[10px] uppercase tracking-widest text-muted-foreground">{title}</h3>
        {fixes !== null && mine.length === 0 ? <p className="text-xs text-muted-foreground">{none}</p> : null}
        <ul className="flex flex-col gap-3">
          {mine.slice(0, shown).map((f) => (
            <FixRow key={f.id} fix={f} contacts={contacts} />
          ))}
        </ul>
        {mine.length > shown ? (
          <button type="button" className="self-start text-xs underline" onClick={() => setShown(shown + PAGE)}>
            Show older ({mine.length - shown})
          </button>
        ) : null}
      </div>
    );
  };
  return (
    <Panel title="fixes" heading={2}>
      {failed ? <p className="mb-2 text-xs text-destructive">The list of fixes could not be read.</p> : null}
      {fixes === null && !failed ? <p className="mb-2 text-xs text-muted-foreground">The fixes are not loaded yet.</p> : null}
      <div className="flex flex-col gap-4">
        {part("received", "received", "No fix from another node is held.")}
        {part("sent", "sent", "No fix was sent from this node.")}
        {children}
      </div>
    </Panel>
  );
}
