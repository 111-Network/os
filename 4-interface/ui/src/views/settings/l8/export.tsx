// Storage page, Export (os/8-storage/README.md §13.2, §15.4): the command lines. The verbs run on the node's own terminal with the node
// stopped, never over HTTP, so the page only shows them.
import { Panel } from "../../../components/panel";
import { FEEDBACK } from "../row";
import { EXPORT_COMMAND, IMPORT_COMMAND, START_COMMAND, STOP_COMMAND } from "./model";

export function Commands({ verb }: { verb: string }) {
  return (
    <ol className={`list-decimal pl-6 text-foreground ${FEEDBACK}`}>
      <li>
        Stop the node first: <code>{STOP_COMMAND}</code>
      </li>
      <li>
        As the node user: <code>{verb}</code>
      </li>
      <li>
        Start it again: <code>{START_COMMAND}</code>
      </li>
    </ol>
  );
}

export function ExportSection() {
  return (
    <Panel title="export" heading={2}>
      <div className={`flex flex-col gap-3 text-muted-foreground ${FEEDBACK}`}>
        <p className="max-w-prose">An export holds the message store and the agent's history, still encrypted; only this node's words open it. It runs on the node's own terminal, never from this page.</p>
        <p>Export:</p>
        <Commands verb={EXPORT_COMMAND} />
        <p>Import an export:</p>
        <Commands verb={IMPORT_COMMAND} />
      </div>
    </Panel>
  );
}
