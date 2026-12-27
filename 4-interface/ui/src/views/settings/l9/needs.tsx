// "Needs you" (os/9-evolution/README.md §14.1): the node's own list of what waits for a person, one card each. A repair is a card from the
// parsed JSON; its consent text is the node's, shown in the dialog the other accepts use. A peer's fix is never accepted from here.
import { hrefTo } from "../../../app/location";
import { Button } from "../../../components/button";
import { Panel } from "../../../components/panel";
import { apiStore, getAdapter } from "../../../lib/api";
import type { Decision, Incident, NeedsYouItem, Proposal } from "../../../lib/api/types";
import { decideProposal } from "../../agent/proposals";
import { useConsentFlow } from "../../messages/net/consent";
import { useAct } from "./act";
import { actionArgs, actionWords, CONFIRM_LABEL, confirmWords, parseRepairBody, probeText, quoted, restore, reviewHref } from "./model";

const Quote = ({ children, label }: { children: string; label: string }) => (
  <div>
    <p className="text-[10px] uppercase tracking-widest text-muted-foreground">{label}</p>
    <pre className="max-h-48 overflow-auto whitespace-pre-wrap break-words border border-border bg-secondary/20 p-2 font-mono text-xs leading-relaxed text-foreground [unicode-bidi:isolate]">
      {children}
    </pre>
  </div>
);

/** The card of a `repair`, `fix` or `human_step` proposal: the cause, each action with its probe and what it does not undo. */
export function RepairProposal({ proposal }: { proposal: Proposal }) {
  const body = parseRepairBody(proposal.body);
  if (!body) return <Quote label="its text, as written">{quoted(proposal.body, 16384)}</Quote>;
  return (
    <div className="flex flex-col gap-2" data-testid="repair-proposal">
      <p className="text-xs text-muted-foreground">
        Cause: <span className="font-mono text-foreground">{quoted(body.cause, 64) || "not named"}</span>
      </p>
      <Quote label={proposal.kind === "fix" ? "their words, not checked" : "why"}>{quoted(body.why, 2048)}</Quote>
      {body.actions.length === 0 ? <p className="text-xs text-muted-foreground">It names no action.</p> : null}
      <ul className="flex flex-col gap-2">
        {body.actions.slice(0, 8).map((a, i) => {
          const w = actionWords(a);
          const args = actionArgs(a);
          return (
            <li key={i} className="flex flex-col gap-1 border border-border p-2" data-testid="repair-action">
              <p className="font-mono text-xs text-foreground">{quoted(a.action, 40)}</p>
              {args ? <pre className="max-h-32 overflow-auto whitespace-pre-wrap break-words font-mono text-xs text-muted-foreground">{args}</pre> : null}
              <dl className="text-xs leading-relaxed text-muted-foreground">
                <dt className="inline">Probe: </dt>
                <dd className="inline">{w.probe}</dd>
                <br />
                <dt className="inline">Not undone: </dt>
                <dd className="inline" data-testid="not-undone">
                  {w.notUndone}
                </dd>
              </dl>
            </li>
          );
        })}
      </ul>
      {body.actions.length > 8 ? <p className="text-xs text-destructive">It holds more than 8 actions; the node does not accept that.</p> : null}
    </div>
  );
}

function ProposalItem({ item, proposal, onDone }: { item: NeedsYouItem; proposal: Proposal | undefined; onDone: () => void }) {
  const { busy, run, line } = useAct(onDone);
  const { dialog, attempt } = useConsentFlow();
  const decide = (decision: Decision) =>
    run(decision, async () => {
      if ((await decideProposal(await getAdapter(), attempt, proposal!, decision)) === "cancelled") return null;
      return decision === "dismissed" ? "Proposal dismissed." : "Accepted.";
    });
  const open = proposal !== undefined && proposal.decision === null;
  return (
    <>
      {proposal === undefined && item.kind === "refused" ? (
        <p className="text-xs text-muted-foreground">Nothing more about it is on this page.</p>
      ) : proposal === undefined ? (
        <p className="text-xs text-muted-foreground">
          Its details are not loaded.{" "}
          <Button size="sm" onClick={() => void apiStore.refreshProposals()}>
            Load them
          </Button>
        </p>
      ) : (
        <RepairProposal proposal={proposal} />
      )}
      {proposal?.kind === "fix" ? (
        <p className="text-xs text-muted-foreground">
          A fix from another node is accepted only on its full review screen, never from this row.{" "}
          <a className="underline" href={hrefTo(reviewHref(proposal.id))}>
            Review it
          </a>
        </p>
      ) : null}
      {item.kind === "refused" ? (
        <p className="text-xs text-destructive">The node refused this and applied nothing.</p>
      ) : null}
      {open ? (
        <div className="flex flex-wrap items-center gap-2">
          {item.kind === "proposal" && proposal.kind !== "fix" ? (
            <Button size="sm" variant="primary" arrow={false} loading={busy === "accepted"} aria-disabled={busy !== null || undefined} onClick={() => void decide("accepted")}>
              {proposal.kind === "human_step" ? "Mark as read" : "Accept, with automatic undo"}
            </Button>
          ) : null}
          <Button size="sm" loading={busy === "dismissed"} aria-disabled={busy !== null || undefined} onClick={() => void decide("dismissed")}>
            Dismiss
          </Button>
        </div>
      ) : null}
      {dialog}
      {line}
    </>
  );
}

function AttemptItem({ item, incidents, onDone }: { item: NeedsYouItem; incidents: readonly Incident[] | null; onDone: () => void }) {
  const { busy, run, line } = useAct(onDone);
  const { dialog, attempt } = useConsentFlow();
  const found = (incidents ?? []).flatMap((i) => i.attempts).find((a) => a.id === item.id);
  const leave = (
    <Button
      size="sm"
      confirm="Leave it as it is"
      loading={busy === "leave"}
      aria-disabled={busy !== null || undefined}
      onClick={() => void run("leave", async (r) => (await r.dismissAttempt(item.id), "Left as it is."))}
    >
      Leave as is
    </Button>
  );
  return (
    <>
      {found ? (
        <p className="break-words font-mono text-xs text-muted-foreground">
          {quoted(found.action, 64)} on {quoted(found.target, 256)} · {probeText(found)}
        </p>
      ) : (
        <p className="text-xs text-destructive">
          {item.incident_id === null ? "This page cannot show which change this is." : "Which change this is has not loaded. "}
          {item.incident_id === null ? null : (
            <Button size="sm" onClick={() => void apiStore.refreshIncidents()}>
              Load it
            </Button>
          )}
        </p>
      )}
      {item.kind === "confirm" ? (
        confirmWords(found).map((w) => (
          <p key={w} className="text-xs leading-relaxed text-muted-foreground">
            {w}
          </p>
        ))
      ) : (
        <p className="text-xs leading-relaxed text-destructive">
          {item.kind === "revert_failed"
            ? "The node could not put this change back. Check it yourself."
            : "Putting this change back needs a consent that is no longer current. Restore it, or leave it as it is."}
        </p>
      )}
      <div className="flex flex-wrap items-center gap-2">
        {item.kind === "confirm" ? (
          <Button
            size="sm"
            variant="primary"
            arrow={false}
            loading={busy === "confirm"}
            aria-disabled={busy !== null || undefined}
            onClick={() => void run("confirm", async (r) => (await r.confirmAttempt(item.id), "Kept."))}
          >
            {CONFIRM_LABEL}
          </Button>
        ) : null}
        {item.kind === "revert_blocked" ? (
          <Button
            size="sm"
            variant="primary"
            arrow={false}
            loading={busy === "restore"}
            aria-disabled={busy !== null || undefined}
            onClick={() => void run("restore", async (r) => ((await restore(attempt, r, item.id)) === "done" ? "Restoring." : null))}
          >
            Restore
          </Button>
        ) : null}
        {item.kind === "confirm" ? null : leave}
      </div>
      {dialog}
      {line}
    </>
  );
}

const HEADING: Record<NeedsYouItem["kind"], string> = {
  proposal: "a proposal",
  confirm: "confirm a change",
  revert_failed: "reverting failed",
  revert_blocked: "revert blocked",
  refused: "refused",
};
const SHOWN = 50;

export interface NeedsProps {
  items: readonly NeedsYouItem[];
  proposals: readonly Proposal[] | null;
  incidents: readonly Incident[] | null;
  onDone: () => void;
}

export function NeedsSection({ items, proposals, incidents, onDone }: NeedsProps) {
  return (
    <Panel title="needs you" heading={2}>
      {items.length === 0 ? (
        <p className="text-xs text-muted-foreground">Nothing is waiting for you.</p>
      ) : (
        <ul className="flex flex-col gap-3">
          {items.slice(0, SHOWN).map((item) => (
            <li key={`${item.kind}:${item.id}`} className="flex flex-col gap-2 border border-border p-3" data-testid="needs-item" data-kind={item.kind}>
              <p className="break-words text-sm text-foreground">
                <span className="me-2 font-mono text-[10px] uppercase tracking-widest text-muted-foreground">{HEADING[item.kind] ?? "waiting"}</span>
                {quoted(item.title, 256)}
              </p>
              {item.kind === "proposal" || item.kind === "refused" ? (
                <ProposalItem item={item} proposal={proposals?.find((p) => p.id === item.id)} onDone={onDone} />
              ) : (
                <AttemptItem item={item} incidents={incidents} onDone={onDone} />
              )}
            </li>
          ))}
        </ul>
      )}
      {items.length > SHOWN ? <p className="mt-2 text-xs text-muted-foreground">{items.length - SHOWN} more wait.</p> : null}
    </Panel>
  );
}
