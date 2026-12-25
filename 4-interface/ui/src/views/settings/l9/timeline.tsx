// The Timeline (os/9-evolution/README.md §14.1, §14.2): one row per incident, open ones first. Excerpts, checks and an explanation are
// untrusted text, preformatted. "Explain", "Ask again" and "Dismiss" are the person's.
import { useState } from "react";
import { hrefTo } from "../../../app/location";
import { Badge } from "../../../components/badge";
import { Button } from "../../../components/button";
import { Disclosure } from "../../../components/disclosure";
import { Panel } from "../../../components/panel";
import type { Incident, IncidentTaskMode, NeedsYouItem, Proposal, RepairsStatus } from "../../../lib/api/types";
import { useAct } from "./act";
import { actorText, askAbout, ASK_HUB_HREF, askMark, type AskMark, needsHub, PHASE_WORD, phaseOf, probeText, quoted, seenText, stillRunning, timelineOrder } from "./model";

const BY_WORD = { t0: "the node's checks", t1: "the local model", hub: "your hub" } as const;
const AGREEMENT_WORD = { rule_only: "by rule only", model_only: "the model only", agree: "rule and model agree", disagree: "rule and model disagree" } as const;
const PRE = "max-h-48 overflow-auto whitespace-pre-wrap break-words border border-border bg-secondary/20 p-2 font-mono text-xs leading-relaxed text-foreground [unicode-bidi:isolate]";
const H = "text-[10px] uppercase tracking-widest text-muted-foreground";

function Details({ incident: i }: { incident: Incident }) {
  return (
    <div className="flex flex-col gap-2 text-xs text-muted-foreground">
      {i.diagnosis ? (
        <p>
          Cause <span className="font-mono text-foreground">{quoted(i.diagnosis.cause_id, 24)}</span>, found by {BY_WORD[i.diagnosis.by] ?? "an unknown tier"};{" "}
          {Math.round(i.diagnosis.confidence.checks_satisfied / 10)}% of its checks held; {AGREEMENT_WORD[i.diagnosis.confidence.agreement] ?? "agreement unknown"}.
        </p>
      ) : null}
      {i.ruled_out.length > 0 ? <p>Ruled out: {quoted(i.ruled_out.join(", "), 512)}</p> : null}
      <p className={H}>evidence</p>
      {i.evidence.slice(0, 16).map((e) => (
        <div key={e.id}>
          <p className="break-all font-mono">
            {quoted(e.id, 32)} · {quoted(e.kind, 32)} · {quoted(e.ref, 128)}
          </p>
          <pre className={PRE}>{quoted(e.excerpt, 512)}</pre>
        </div>
      ))}
      <p className={H}>checks</p>
      <ul>
        {i.checks.slice(0, 32).map((c, n) => (
          <li key={n} className="break-all font-mono">
            {quoted(c.check_id, 64)}: {quoted(c.result, 64)}
          </li>
        ))}
      </ul>
      {i.explanation ? (
        <>
          <p className={H}>explanation, in the model&apos;s words, not checked</p>
          <pre className={PRE}>{quoted(i.explanation.text, 8192)}</pre>
        </>
      ) : null}
      <p className={H}>attempts and verify log</p>
      {i.attempts.length === 0 ? <p>No change was tried.</p> : null}
      <ul>
        {i.attempts.slice(-16).map((a) => (
          <li key={a.id} className="break-all font-mono">
            {quoted(a.action, 64)} on {quoted(a.target, 256)}: {quoted(a.state, 32)} · {probeText(a)}
          </li>
        ))}
      </ul>
      <p>Outcome: {quoted(i.outcome, 32).replace(/_/g, " ")}</p>
    </div>
  );
}

export interface RowProps {
  incident: Incident;
  proposals: readonly Proposal[] | null;
  needs: readonly NeedsYouItem[];
  askHub: boolean | undefined;
  running: boolean;
  onAsked: (running: boolean) => void;
  onDone: () => void;
}

export function IncidentRow({ incident: i, proposals, needs, askHub, running, onAsked, onDone }: RowProps) {
  const { busy, run, line } = useAct(onDone);
  const phase = phaseOf(i, { proposals, needs: [...needs], running });
  const f = i.fingerprint;
  const ask = (mode: IncidentTaskMode) =>
    run(mode, async (r) => {
      const out = await askAbout(r, i.id, mode);
      onAsked(out.running);
      return out;
    });
  return (
    <li className="flex flex-col gap-2 border border-border p-3" data-testid="incident-row" data-phase={phase}>
      <div className="flex flex-wrap items-center gap-x-3 gap-y-1">
        <p className="min-w-0 flex-1 break-words text-sm text-foreground">
          {quoted(f.subject, 64)}: {quoted(f.reason_code, 64).replace(/_/g, " ")} <span className="text-muted-foreground">(layer {f.layer})</span>
        </p>
        <Badge>{quoted(i.severity, 16)}</Badge>
        <Badge className="border-foreground text-foreground">{PHASE_WORD[phase]}</Badge>
      </div>
      <p className="text-xs text-muted-foreground">
        first seen {seenText(i.opened.wall_claim)} · last seen {seenText(i.last.wall_claim)} · {i.count} {i.count === 1 ? "time" : "times"} · last step: {actorText(i, proposals)}
      </p>
      {needsHub(i, askHub) ? (
        <p className="text-xs text-muted-foreground" data-testid="needs-hub">
          No cause was found here: it needs a hub.{" "}
          <a className="underline" href={hrefTo(ASK_HUB_HREF)}>
            Turn on asking your hub
          </a>
        </p>
      ) : null}
      <Disclosure summary={<>details<span className="sr-only"> of {quoted(f.subject, 64)}</span></>}>
        <Details incident={i} />
      </Disclosure>
      <div className="flex flex-wrap items-center gap-2">
        <Button size="sm" loading={busy === "explain"} aria-disabled={busy !== null || undefined} onClick={() => void ask("explain")}>
          Explain
        </Button>
        {i.state === "open" ? (
          <>
            <Button size="sm" loading={busy === "diagnose"} aria-disabled={busy !== null || undefined} onClick={() => void ask("diagnose")}>
              Ask again
            </Button>
            <Button
              size="sm"
              confirm="Dismiss: this is not a problem"
              loading={busy === "dismiss"}
              aria-disabled={busy !== null || undefined}
              onClick={() => void run("dismiss", async (r) => (await r.dismissIncident(i.id), "Dismissed."))}
            >
              Dismiss
            </Button>
          </>
        ) : null}
      </div>
      {line}
    </li>
  );
}

const PAGE = 50;
export interface TimelineProps {
  incidents: readonly Incident[] | null;
  proposals: readonly Proposal[] | null;
  needs: readonly NeedsYouItem[];
  tasks: RepairsStatus["model_tasks"];
  askHub: boolean | undefined;
  onDone: () => void;
}

export function TimelineSection({ incidents, proposals, needs, tasks, askHub, onDone }: TimelineProps) {
  const [shown, setShown] = useState(PAGE);
  const [asked, setAsked] = useState<Record<string, AskMark | undefined>>({});
  const rows = incidents ? timelineOrder(incidents) : [];
  return (
    <Panel title="timeline" heading={2}>
      {incidents === null ? <p className="text-xs text-muted-foreground">The incidents are not loaded yet.</p> : null}
      {incidents?.length === 0 ? <p className="text-xs text-muted-foreground">No problem was recorded.</p> : null}
      <ul className="flex flex-col gap-3">
        {rows.slice(0, shown).map((i) => (
          <IncidentRow
            key={i.id}
            incident={i}
            proposals={proposals}
            needs={needs}
            askHub={askHub}
            running={stillRunning(asked[i.id], i, tasks)}
            onAsked={(running) => setAsked((a) => ({ ...a, [i.id]: running ? askMark(i) : undefined }))}
            onDone={onDone}
          />
        ))}
      </ul>
      {rows.length > shown ? (
        <Button size="sm" className="mt-3" onClick={() => setShown(shown + PAGE)}>
          Show older ({rows.length - shown})
        </Button>
      ) : null}
    </Panel>
  );
}
