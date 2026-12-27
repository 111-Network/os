// Settings, Repairs: /settings/l9 (os/9-evolution/README.md §14.1): the verdict, Needs you, the Timeline, the Changes and the Fixes, or one
// received fix's review screen; then the settings and consent block, and Playbooks and Audit, read only when opened. The page is its own
// lazy chunk `l9`, and Layer 9's adapter is imported lazily: nothing of them loads until the person opens it or an `incident` frame comes.
// Fed by the `incident` and `proposal` frames and re-read after `reset`; no timer, no countdown.
import { useEffect, useState, useSyncExternalStore, type ReactNode } from "react";
import { Button } from "../../../components/button";
import { Disclosure } from "../../../components/disclosure";
import { Empty } from "../../../components/empty";
import { Panel } from "../../../components/panel";
import { SectionHeader } from "../../../components/section-header";
import { apiStore, getRepairs } from "../../../lib/api";
import { useProposals } from "../../../lib/api/hooks";
import type { Change, Fix, Incident, Proposal, RepairsStatus } from "../../../lib/api/types";
import { layerBySlug } from "../../../lib/layers";
import { Audit, Playbooks } from "./advanced";
import { ChangesSection } from "./changes";
import { ConsentsSection } from "./consents";
import { DraftsSection } from "./drafts";
import { FixesSection, useFixes } from "./fixes";
import { repairsReader, watchRepairs } from "./model";
import { NeedsSection } from "./needs";
import { ReviewScreen, useReviewTarget } from "./review";
import { TimelineSection } from "./timeline";
import { Verdict } from "./verdict";

export interface RepairsViewProps {
  status: RepairsStatus | null;
  incidents: readonly Incident[] | null;
  proposals: readonly Proposal[] | null;
  changes: readonly Change[] | null;
  changesFailed: boolean;
  fixes?: readonly Fix[] | null;
  fixesFailed?: boolean;
  /** `heal.ask_hub`; undefined while the settings are not read. */
  askHub: boolean | undefined;
  onDone: () => void;
}

export function RepairsView({ status, incidents, proposals, changes, changesFailed, fixes = null, fixesFailed = false, askHub, onDone }: RepairsViewProps) {
  const layer = layerBySlug("l9")!;
  return (
    <div className="flex flex-col gap-6" data-testid="repairs-settings">
      <SectionHeader level={1} kicker={`Layer ${layer.n}`} title="Repairs" />
      {status === null ? (
        <Empty kicker="unavailable" title="Repairs are not reported yet">
          The node has not sent its Layer 9 figures. If this node is older than Layer 9 it has none; otherwise this fills in once it answers.
          <div className="mt-3">
            <Button size="sm" onClick={() => void apiStore.refreshRepairs()}>
              Try again
            </Button>
          </div>
        </Empty>
      ) : (
        <>
          <Verdict status={status} />
          <NeedsSection items={status.needs_you} proposals={proposals} incidents={incidents} onDone={onDone} />
          <TimelineSection incidents={incidents} proposals={proposals} needs={status.needs_you} tasks={status.model_tasks} askHub={askHub} onDone={onDone} />
          <ChangesSection changes={changes} failed={changesFailed} onDone={onDone} />
          <FixesSection fixes={fixes} failed={fixesFailed}>
            <DraftsSection />
          </FixesSection>
          <ConsentsSection onChanged={onDone} />
          <Panel title="advanced" heading={2}>
            <AdvancedSection name="Playbooks" body={Playbooks} />
            <AdvancedSection name="Audit" body={Audit} />
          </Panel>
        </>
      )}
    </div>
  );
}

/** Playbooks or Audit: mounted, and so read, only once opened. */
function AdvancedSection({ name, body: Body }: { name: string; body: () => ReactNode }) {
  const [opened, setOpened] = useState(false);
  return (
    <Disclosure summary={name} onToggle={(e) => setOpened((o) => o || e.currentTarget.open)}>
      {opened ? <Body /> : null}
    </Disclosure>
  );
}

export default function RepairsSettingsView() {
  const review = useReviewTarget();
  return review === null ? <RepairsPage /> : <ReviewScreen proposalId={review} />;
}

function RepairsPage() {
  const getStatus = () => apiStore.getState().repairs;
  const getIncidents = () => apiStore.getState().incidents;
  const status = useSyncExternalStore(apiStore.subscribe, getStatus, getStatus);
  const incidents = useSyncExternalStore(apiStore.subscribe, getIncidents, getIncidents);
  const proposals = useProposals();
  const [changes, setChanges] = useState<Change[] | null>(null);
  const [changesFailed, setFailed] = useState(false);
  const [askHub, setAskHub] = useState<boolean>();
  const [reload] = useState(() =>
    repairsReader(getRepairs, {
      changes: (list) => {
        if (list) setChanges(list);
        setFailed(list === null);
      },
      askHub: setAskHub,
    }),
  );
  useEffect(() => watchRepairs(apiStore, reload), [reload]);
  const fixes = useFixes();
  useEffect(() => void apiStore.refreshContacts(), []);
  return (
    <RepairsView
      status={status}
      incidents={incidents}
      proposals={proposals}
      changes={changes}
      changesFailed={changesFailed}
      fixes={fixes.fixes}
      fixesFailed={fixes.failed}
      askHub={askHub}
      onDone={() => {
        reload(true);
        fixes.reload();
      }}
    />
  );
}
