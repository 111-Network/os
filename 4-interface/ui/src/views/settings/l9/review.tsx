// The review screen of a received fix (os/9-evolution/README.md §11.4 step 7, §14.1, §14.5): the typed fields, the peer subset and the fixed
// vouch text. The only place a fix is accepted. Nothing of the sender's is Markdown, a link or a button.
import { useCallback, useEffect, useState, useSyncExternalStore } from "react";
import { hrefTo, routeFragment } from "../../../app/location";
import { Button } from "../../../components/button";
import { Panel } from "../../../components/panel";
import { SectionHeader } from "../../../components/section-header";
import { apiStore, getAdapter } from "../../../lib/api";
import { useContacts, useProposals } from "../../../lib/api/hooks";
import type { Contact, Decision, Fix, Proposal } from "../../../lib/api/types";
import { decideProposal } from "../../agent/proposals";
import { useConsentFlow } from "../../messages/net/consent";
import { useAct } from "./act";
import { nodeName, useFixes } from "./fixes";
import { actionArgs, parseRepairBody, quoted, REVIEW_PREFIX } from "./model";
import { RepairProposal } from "./needs";

/** The proposal id a `#/settings/l9#fix=…` route names, or null. */
export function reviewTarget(hash: string): string | null {
  const frag = routeFragment(hash);
  if (!frag?.startsWith(REVIEW_PREFIX)) return null;
  try {
    return decodeURIComponent(frag.slice(REVIEW_PREFIX.length)) || null;
  } catch {
    return null;
  }
}

const onHash = (cb: () => void) => {
  window.addEventListener("hashchange", cb);
  return () => window.removeEventListener("hashchange", cb);
};

export function useReviewTarget(): string | null {
  return useSyncExternalStore(
    onHash,
    () => reviewTarget(window.location.hash),
    () => null,
  );
}

export const vouchSentence = (alias: string): string => `Accepting tells ${alias} that you accepted, and whether it was reverted.`;
export const THEIR_TEST = "Their test, not this node's: any result the sender saw was measured on their node.";

export const NOT_READ = "The fix could not be read from this node.";
export const NOT_HELD = "This node no longer holds this fix, so it cannot be accepted.";

/** Why there is no accept, or null when the fix may be accepted: the person must have been able to read all of what it does. */
export function blockedText(proposal: Proposal, fix: Fix | undefined): string | null {
  if (proposal.decision !== null) return "This fix is decided.";
  if (!fix) return "The sender's fields are not loaded, so it cannot be accepted yet.";
  if (fix.state === "refused" || fix.shown !== "proposal") return "The node does not offer to apply this fix.";
  const body = parseRepairBody(proposal.body);
  if (!body) return "What this fix would do cannot be read, so it cannot be accepted.";
  if (body.actions.length > 8) return "It holds more than 8 actions; the node does not accept that.";
  return null;
}

/** "Automatic undo" is said only of something that runs. */
export function acceptLabel(proposal: Proposal): string {
  const runs = parseRepairBody(proposal.body)?.actions.some((a) => a.action !== "advise" && a.action !== "human_step");
  return runs ? "Accept, with automatic undo" : "Accept";
}

function Fields({ fix, author }: { fix: Fix; author: string }) {
  const to = fix.applies_to;
  const at = fix.fingerprint;
  const rows: [string, string][] = [
    ["From", `${author} (${quoted(fix.author, 64)})`],
    ["Problem", at ? `layer ${at.layer}, ${quoted(at.subject, 64)}, ${quoted(at.reason_code, 64)}` : "not read by this release"],
    ["Cause", quoted(fix.cause_id, 24) || "not named"],
    ["Their node", to ? `${quoted(to.category, 32)}, release ${quoted(to.release, 32)}, layers ${quoted(to.layers_run.join(", "), 64)}` : "not read by this release"],
    ["Their components", to ? quoted(to.components.join(", "), 256) || "none" : "not read by this release"],
    ["Size", `${fix.sealed_size} B sealed`],
  ];
  return (
    <dl className="grid grid-cols-[max-content_1fr] gap-x-3 gap-y-1 text-xs" data-testid="fix-fields">
      {rows.map(([k, v]) => (
        <div key={k} className="contents">
          <dt className="text-muted-foreground">{k}</dt>
          <dd className="break-all font-mono text-foreground">{v}</dd>
        </div>
      ))}
    </dl>
  );
}

export interface ReviewProps {
  /** The `fix` proposal; null while not loaded, undefined when the node holds none under that id. */
  proposal: Proposal | null | undefined;
  fix: Fix | undefined;
  /** The list of fixes: null while not read. `failed` says that its last read, or the proposals', did not answer. */
  fixes: readonly Fix[] | null;
  failed: boolean;
  onRetry: () => void;
  contacts: readonly Contact[] | null;
  onDone: () => void;
}

export function ReviewView({ proposal, fix, fixes, failed, onRetry, contacts, onDone }: ReviewProps) {
  const { busy, run, line } = useAct(onDone);
  const { dialog, attempt } = useConsentFlow();
  const back = (
    <a className="self-start text-xs underline" href={hrefTo("/settings/l9")}>
      Back to Repairs
    </a>
  );
  const retry = (
    <Button size="sm" className="self-start" onClick={onRetry}>
      Try again
    </Button>
  );
  if (!proposal) {
    return (
      <div className="flex flex-col gap-4" data-testid="fix-review">
        {back}
        <p className="text-xs text-muted-foreground">{proposal === undefined ? "This node holds no open fix under this link." : failed ? NOT_READ : "Loading the fix."}</p>
        {proposal === null && failed ? retry : null}
      </div>
    );
  }
  const author = fix ? nodeName(fix.author, contacts) : "its sender";
  const theirs = fix?.actions.filter((a) => a.shown_as !== "action") ?? [];
  // "Not loaded", "could not be read" and "not held" are three different things to say.
  const unmatched = !fix && proposal.decision === null;
  const blocked = unmatched && failed ? NOT_READ : unmatched && fixes !== null ? NOT_HELD : blockedText(proposal, fix);
  const decide = (decision: Decision) =>
    run(decision, async () => {
      if ((await decideProposal(await getAdapter(), attempt, proposal, decision)) === "cancelled") return null;
      return decision === "dismissed" ? "Fix dismissed." : "Accepted.";
    });
  return (
    <div className="flex flex-col gap-4" data-testid="fix-review">
      {back}
      <SectionHeader level={1} kicker="a fix from another node" title="Review the fix" />
      <p className="break-words text-sm text-foreground">{quoted(proposal.title, 256)}</p>
      {fix ? <Fields fix={fix} author={author} /> : null}
      <p className="text-xs leading-relaxed text-muted-foreground">{THEIR_TEST}</p>
      <Panel title="what accepting does here" heading={2}>
        <RepairProposal proposal={proposal} />
      </Panel>
      {theirs.length > 0 ? (
        <Panel title="their words, not checked" heading={2}>
          <p className="mb-2 text-xs text-muted-foreground">This node runs none of the steps below.</p>
          {theirs.map((t, n) => {
            const args = actionArgs(t.action);
            return (
              <pre key={n} className="mb-2 max-h-48 overflow-auto whitespace-pre-wrap break-words border border-border bg-secondary/20 p-2 font-mono text-xs text-foreground [unicode-bidi:isolate]">
                {`${quoted(t.action.action, 4096)}${args ? `\n${args}` : ""}`}
              </pre>
            );
          })}
        </Panel>
      ) : null}
      {blocked ? <p className="text-xs text-destructive">{blocked}</p> : <p className="text-sm text-foreground">{vouchSentence(author)}</p>}
      {unmatched && failed ? retry : null}
      {proposal.decision === null ? (
        <div className="flex flex-wrap items-center gap-2">
          {blocked ? null : (
            <Button size="sm" variant="primary" arrow={false} loading={busy === "accepted"} aria-disabled={busy !== null || undefined} onClick={() => void decide("accepted")}>
              {acceptLabel(proposal)}
            </Button>
          )}
          <Button size="sm" loading={busy === "dismissed"} aria-disabled={busy !== null || undefined} onClick={() => void decide("dismissed")}>
            Dismiss
          </Button>
        </div>
      ) : null}
      {dialog}
      {line}
    </div>
  );
}

export function ReviewScreen({ proposalId }: { proposalId: string }) {
  const proposals = useProposals();
  const contacts = useContacts();
  const { fixes, failed, reload } = useFixes();
  const [unread, setUnread] = useState(false);
  // The store swallows a failed read: a slice still empty after it is the failure.
  const readProposals = useCallback(() => {
    setUnread(false);
    void apiStore.refreshProposals().then(() => setUnread(apiStore.getState().proposals === null));
  }, []);
  useEffect(() => {
    readProposals();
    void apiStore.refreshContacts();
  }, [readProposals]);
  const proposal = proposals === null ? null : proposals.find((p) => p.id === proposalId && p.kind === "fix");
  const fix = fixes?.find((f) => f.direction === "received" && f.proposal_id === proposalId);
  return (
    <ReviewView
      proposal={proposal}
      fix={fix}
      fixes={fixes}
      failed={proposals === null ? unread : failed}
      onRetry={() => {
        readProposals();
        reload();
      }}
      contacts={contacts}
      onDone={reload}
    />
  );
}
