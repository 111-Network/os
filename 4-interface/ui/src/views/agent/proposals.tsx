// Open proposals as inline cards above the input (spec 6.1): summary, kind, created time, the body
// behind a disclosure, and Mark accepted / Dismiss / Why?. Decisions are recorded for Layer 9 to
// pick up; nothing is applied from here.
import { useState } from "react";
import { redirectIfUnauthenticated } from "../../app/AuthGate";
import { formatAgo } from "../../app/format";
import { useNow } from "../../app/hooks";
import { announce } from "../../app/LiveRegion";
import { hrefTo } from "../../app/location";
import { Badge } from "../../components/badge";
import { Button } from "../../components/button";
import { Disclosure } from "../../components/disclosure";
import { apiStore, getAdapter, isApiError, type Adapter } from "../../lib/api";
import type { Decision, Proposal } from "../../lib/api/sse.gen";
import { useConsentFlow } from "../messages/net/consent";
import { ProposalBody, isBridgeKind } from "./proposal-body";

/**
 * Accepting a bridge (Layer 6), a relay (Layer 7), a storage (Layer 8) or a repair (Layer 9, `heal_remove`) proposal runs the same
 * validation as the direct route, so it can answer 409 `consent_required`: the card shows the dialog and repeats the decision with the
 * hash. Every other kind is recorded as it is.
 */
export const acceptRunsConsent = (kind: string | undefined): boolean =>
  isBridgeKind(kind) ||
  kind === "relay" ||
  kind === "storage" ||
  kind === "repair" ||
  kind === "fix";

/** A fix another node sent is accepted only on its full review screen, never by one tap on a row (os/9-evolution/README.md §11.4 step 7). */
export const acceptedHere = (kind: string | undefined): boolean =>
  kind !== "fix";

/**
 * A decision's `applied` record (Layer 8, os/8-storage/README.md §2.4 rule 5) in one line: "being applied" while it is `{pending: true}`
 * (a decided proposal whose apply was cut off), nothing otherwise. The record's other keys are not read until the node fixes their shape.
 */
export function appliedLine(
  decision: Proposal["decision"] | undefined,
): string | null {
  const applied = decision?.applied;
  return applied && typeof applied === "object" && applied.pending === true
    ? "Being applied now."
    : null;
}

type Attempt = ReturnType<typeof useConsentFlow>["attempt"];

/**
 * Record a decision. Accepting a bridge (Layer 6) or a relay (Layer 7) proposal runs the same validation as the direct route, so a consent
 * gate answers 409 with the exact text: the person reads it in the card's dialog (`attempt`), and the decision is repeated with its hash.
 * "cancelled": the person said no to the text, and the proposal stays open. Any refusal is thrown.
 */
export async function decideProposal(
  adapter: Pick<Adapter, "decide">,
  attempt: Attempt,
  proposal: Pick<Proposal, "id" | "kind">,
  decision: Decision,
): Promise<"done" | "cancelled"> {
  if (decision === "accepted" && acceptRunsConsent(proposal.kind)) {
    const out = await attempt((hash) =>
      adapter.decide(proposal.id, decision, hash),
    );
    if (out.ok) return "done";
    if (out.cancelled) return "cancelled";
    throw out.error;
  }
  await adapter.decide(proposal.id, decision);
  return "done";
}

function createdText(iso: string, now: number): string {
  const t = Date.parse(iso);
  return Number.isNaN(t) ? iso : formatAgo((now - t) / 1000);
}

interface CardProps {
  proposal: Proposal;
  now: number;
  onWhy: (p: Proposal) => void;
  onDecided: () => void;
}

function ProposalCard({ proposal, now, onWhy, onDecided }: CardProps) {
  const [busy, setBusy] = useState<Decision | null>(null);
  const [error, setError] = useState<string | null>(null);
  const { dialog, attempt } = useConsentFlow();

  const decide = async (decision: Decision) => {
    setBusy(decision);
    setError(null);
    try {
      const adapter = await getAdapter();
      if (
        (await decideProposal(adapter, attempt, proposal, decision)) ===
        "cancelled"
      )
        return;
      announce(
        decision === "accepted"
          ? "proposal marked accepted"
          : "proposal dismissed",
      );
      onDecided();
    } catch (err) {
      if (redirectIfUnauthenticated(err)) return;
      // Decided elsewhere in the meantime: the refresh below removes the card.
      if (!(isApiError(err) && err.code === "already_decided"))
        setError(
          err instanceof Error
            ? err.message
            : "The decision could not be saved.",
        );
    } finally {
      setBusy(null);
      void apiStore.refreshProposals();
    }
  };

  return (
    <li className="border border-border p-3">
      <div className="flex flex-wrap items-center gap-x-3 gap-y-1">
        <p className="min-w-0 flex-1 break-words text-sm text-foreground">
          {proposal.title}
        </p>
        <Badge>{proposal.kind}</Badge>
        <time
          dateTime={proposal.created_at}
          title={proposal.created_at}
          className="text-[10px] text-muted-foreground"
        >
          {createdText(proposal.created_at, now)}
        </time>
      </div>
      <Disclosure
        summary={
          <>
            details<span className="sr-only"> of {proposal.title}</span>
          </>
        }
        className="mt-1"
      >
        <ProposalBody body={proposal.body} kind={proposal.kind} />
      </Disclosure>
      <div className="mt-1 flex flex-wrap gap-2">
        {acceptedHere(proposal.kind) ? (
          <Button
            size="sm"
            variant="primary"
            arrow={false}
            loading={busy === "accepted"}
            aria-disabled={busy !== null || undefined}
            onClick={() => void decide("accepted")}
          >
            Mark accepted
          </Button>
        ) : (
          <p className="basis-full text-xs text-muted-foreground">
            A fix from another node is accepted on its review screen, on the
            Repairs page.{" "}
            <a
              className="underline"
              href={hrefTo(
                `/settings/l9#fix=${encodeURIComponent(proposal.id)}`,
              )}
            >
              Open it
            </a>
          </p>
        )}
        <Button
          size="sm"
          loading={busy === "dismissed"}
          aria-disabled={busy !== null || undefined}
          onClick={() => void decide("dismissed")}
        >
          Dismiss
        </Button>
        <Button
          size="sm"
          aria-disabled={busy !== null || undefined}
          onClick={() => onWhy(proposal)}
        >
          Why?
        </Button>
      </div>
      {dialog ? <div className="mt-2">{dialog}</div> : null}
      {error ? (
        <p role="alert" className="mt-2 text-xs text-destructive">
          {error}
        </p>
      ) : null}
    </li>
  );
}

export interface ProposalCardsProps {
  /** Open proposals, newest first. */
  proposals: Proposal[];
  onWhy: (p: Proposal) => void;
  /** A decision was saved (the card is about to disappear): move focus somewhere sensible. */
  onDecided: () => void;
  /** Decided proposals whose apply is still pending (`decision.applied.pending`): listed without buttons. */
  applying?: Proposal[];
}

export function ProposalCards({
  proposals,
  onWhy,
  onDecided,
  applying = [],
}: ProposalCardsProps) {
  const now = useNow(proposals.length > 0, 30_000);
  const applyingList =
    applying.length > 0 ? (
      <section
        aria-label="Proposals being applied"
        className="shrink-0 border border-border bg-secondary/20 p-3"
        data-testid="proposals-applying"
      >
        <ul className="flex flex-col gap-2">
          {applying.map((p) => (
            <li key={p.id} className="border border-border p-3">
              <div className="flex flex-wrap items-center gap-x-3 gap-y-1">
                <p className="min-w-0 flex-1 break-words text-sm text-foreground">
                  {p.title}
                </p>
                <Badge>{p.kind}</Badge>
              </div>
              <p
                role="status"
                className="mt-2 text-xs text-muted-foreground"
                data-testid="proposal-applied"
              >
                {appliedLine(p.decision)}
              </p>
            </li>
          ))}
        </ul>
      </section>
    ) : null;
  if (proposals.length === 0) return applyingList;
  return (
    <>
      {applyingList}
      <section
        aria-label="Open proposals"
        className="shrink-0 border border-border bg-secondary/20 p-3"
      >
        <p className="mb-2 text-[10px] uppercase tracking-widest text-muted-foreground">
          {proposals.length === 1
            ? "1 proposal needs you"
            : `${proposals.length} proposals need you`}
        </p>
        <ul className="flex flex-col gap-2">
          {proposals.map((p) => (
            <ProposalCard
              key={p.id}
              proposal={p}
              now={now}
              onWhy={onWhy}
              onDecided={onDecided}
            />
          ))}
        </ul>
        <p className="mt-2 text-xs text-muted-foreground">
          Applying accepted proposals arrives with Layer 9 (Repairs); for now
          follow the steps or ask the agent.
        </p>
      </section>
    </>
  );
}
