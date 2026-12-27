// Storage page, Disk (os/8-storage/README.md §15.4, §4.7, §5.1): the gauge, the reserve, low disk, and a second gauge when the dataset
// folder is its own filesystem.
import { Panel } from "../../../components/panel";
import { formatBytes } from "../../../lib/api/bridge";
import type { StorageDisk } from "../../../lib/api/types";
import { FEEDBACK } from "../row";
import { diskText, PRUNE_COPY, usedPercent } from "./model";

function Gauge({ label, disk }: { label: string; disk: { free: number; total: number; floor: number; disk_low: boolean } }) {
  const pct = usedPercent(disk);
  return (
    <div className="flex flex-col gap-2 font-mono text-xs leading-relaxed">
      <p className="text-foreground">
        {label}: {diskText(disk)}
      </p>
      <div role="meter" aria-label={`${label} used`} aria-valuemin={0} aria-valuemax={100} aria-valuenow={pct} aria-valuetext={`${pct} percent`} className="h-3 w-full border border-border">
        <div className="h-full bg-foreground" style={{ width: `${pct}%` }} />
      </div>
      <p className="text-muted-foreground">Reserve: {formatBytes(disk.floor)} stays free.</p>
      {disk.disk_low ? (
        <p role="status" className="text-destructive">
          Disk is low: below the reserve.
        </p>
      ) : null}
    </div>
  );
}

export function DiskSection({ disk }: { disk: StorageDisk }) {
  return (
    <Panel title="disk" heading={2}>
      <div className="flex flex-col gap-4">
        <Gauge label="Node disk" disk={disk} />
        {disk.origin ? <Gauge label="Dataset disk" disk={disk.origin} /> : null}
        <p className={`max-w-prose text-muted-foreground ${FEEDBACK}`}>{PRUNE_COPY}</p>
      </div>
    </Panel>
  );
}
