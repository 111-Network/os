// Changes (os/9-evolution/README.md §14.1, §7.7): what was kept, and whether it can be taken back.
import { useState } from "react";
import { Button } from "../../../components/button";
import { Panel } from "../../../components/panel";
import type { Change } from "../../../lib/api/types";
import { useAct } from "./act";
import { quoted, undoReasonText } from "./model";
import { SendFix } from "./send";

/** What the node does by itself (§2.2), so that the list below is not read as the whole of it. */
export const SELF_TEXT =
  "These are changes a person accepted. By itself the node only puts a change back, when its probe fails, nobody confirms it in time, or the node restarted in the middle of it.";

export function ChangeRow({ change: c, onDone }: { change: Change; onDone: () => void }) {
  const { busy, run, line } = useAct(onDone);
  return (
    <li className="flex flex-col gap-2 border border-border p-3" data-testid="change-row">
      <p className="break-words font-mono text-xs text-foreground">
        {quoted(c.action, 64)} on {quoted(c.target, 256)}
      </p>
      {c.undo_available ? (
        <Button
          size="sm"
          className="self-start"
          confirm="Undo this change"
          loading={busy === "undo"}
          onClick={() => void run("undo", async (r) => (await r.undoChange(c.attempt_id), "Undoing. The result shows on this page."))}
        >
          Undo
        </Button>
      ) : (
        <p className="text-xs text-muted-foreground">{undoReasonText(c)}</p>
      )}
      {line}
      <SendFix attemptId={c.attempt_id} onDone={onDone} />
    </li>
  );
}

const PAGE = 50;

export function ChangesSection({ changes, failed, onDone }: { changes: readonly Change[] | null; failed: boolean; onDone: () => void }) {
  const [shown, setShown] = useState(PAGE);
  const rows = [...(changes ?? [])].sort((a, b) => b.kept_seq - a.kept_seq);
  return (
    <Panel title="changes" heading={2}>
      <p className="mb-3 text-xs leading-relaxed text-muted-foreground">{SELF_TEXT}</p>
      {failed ? <p className="text-xs text-destructive">The list of changes could not be read.</p> : null}
      {changes === null && !failed ? <p className="text-xs text-muted-foreground">The changes are not loaded yet.</p> : null}
      {changes?.length === 0 ? <p className="text-xs text-muted-foreground">No change is kept.</p> : null}
      <ul className="flex flex-col gap-3">
        {rows.slice(0, shown).map((c) => (
          <ChangeRow key={c.attempt_id} change={c} onDone={onDone} />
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
