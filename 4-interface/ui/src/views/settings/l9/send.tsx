// "Send this fix" on a kept change (os/9-evolution/README.md §11.3, §17.1): the recipient, then the node's `fix_send` consent, which names
// that recipient and shows the exact bytes, the sealed size and the carrier warning, verbatim. Every send asks again; nothing is remembered.
import { useCallback, useEffect, useId, useState } from "react";
import { hrefTo } from "../../../app/location";
import { Button } from "../../../components/button";
import { apiStore, getRepairs } from "../../../lib/api";
import { useContacts, useFabric } from "../../../lib/api/hooks";
import type { RepairsAdapter } from "../../../lib/api/repairs";
import type { Contact, FixesSend, NodeId } from "../../../lib/api/types";
import { useConsentFlow } from "../../messages/net/consent";
import { useAct } from "./act";
import { nodeName } from "./fixes";
import type { Attempter } from "./model";

export const SEND_OFF = "Sending fixes is off on this node.";
export const SEND_SETTING_HREF = "/settings/l9#heal.fixes.send";

export interface Recipient {
  id: NodeId;
  hub: boolean;
}

/** Whom the setting allows: the home hub, and under `contacts` each accepted contact. A message request is not a contact. */
export function recipients(mode: FixesSend, hub: NodeId | null, contacts: readonly Contact[] | null): Recipient[] {
  if (mode === "off") return [];
  const out: Recipient[] = hub ? [{ id: hub, hub: true }] : [];
  if (mode !== "contacts") return out;
  for (const c of contacts ?? []) if (!c.request && c.node_id !== hub) out.push({ id: c.node_id, hub: false });
  return out;
}

/** The first call carries no hash, so the node shows its text; only the person's confirm of that text sends. */
export async function sendFix(attempt: Attempter, a: Pick<RepairsAdapter, "sendFix">, attemptId: string, to: NodeId): Promise<"sent" | "cancelled"> {
  const out = await attempt((hash) => a.sendFix(attemptId, hash === undefined ? { to } : { to, accept_warning: hash }));
  if (out.ok) return "sent";
  if (out.cancelled) return "cancelled";
  throw out.error;
}

export interface SendViewProps {
  /** `heal.fixes.send`; null while not read. */
  mode: FixesSend | null;
  /** The home hub: null when there is none, undefined while the fabric is not read. */
  hub: NodeId | null | undefined;
  /** Null while not read. */
  contacts: readonly Contact[] | null;
  /** A read of the hub or the contacts did not answer. */
  failed?: boolean;
  onRetry?: () => void;
  chosen: NodeId | null;
  busy: boolean;
  onChoose: (id: NodeId) => void;
  onSend: (to: NodeId) => void;
}

export function SendView({ mode, hub, contacts, failed = false, onRetry, chosen, busy, onChoose, onSend }: SendViewProps) {
  // Radios outside a form are one group by name across the page, and each open panel needs its own.
  const group = useId();
  if (mode === null) return <p className="text-xs text-muted-foreground">Reading who this node may send to.</p>;
  if (mode === "off") {
    return (
      <p className="text-xs text-muted-foreground">
        {SEND_OFF}{" "}
        <a className="underline" href={hrefTo(SEND_SETTING_HREF)}>
          Change whom this node may send fixes to
        </a>
      </p>
    );
  }
  // Not read is not none: nothing is offered, or said to be missing, until what the setting needs is here.
  if (hub === undefined || (mode === "contacts" && contacts === null)) {
    if (!failed) return <p className="text-xs text-muted-foreground">Reading who this node may send to.</p>;
    return (
      <div className="flex flex-col gap-2">
        <p className="text-xs text-destructive">{mode === "contacts" ? "The hub or the contacts could not be read." : "The home hub could not be read."}</p>
        <Button size="sm" className="self-start" onClick={onRetry}>
          Try again
        </Button>
      </div>
    );
  }
  const list = recipients(mode, hub, contacts);
  if (list.length === 0) {
    return <p className="text-xs text-muted-foreground">{mode === "contacts" ? "There is no hub and no contact to send it to." : "This node has no home hub to send it to."}</p>;
  }
  // The home hub is the only choice under `home_hub`; a contact is always picked by hand.
  const to = list.length === 1 && list[0]!.hub ? list[0]!.id : list.some((r) => r.id === chosen) ? chosen : null;
  return (
    <div className="flex flex-col gap-2">
      <fieldset className="flex max-h-48 flex-col gap-1 overflow-auto">
        <legend className="text-[10px] uppercase tracking-widest text-muted-foreground">send it to</legend>
        {list.map((r) => (
          <label key={r.id} className="flex items-center gap-2 text-xs text-foreground">
            <input type="radio" name={group} checked={to === r.id} disabled={busy} onChange={() => onChoose(r.id)} />
            <span className="break-all">
              {nodeName(r.id, contacts)}
              {r.hub ? " (your home hub)" : ""} <span className="font-mono text-muted-foreground">{r.id.slice(0, 16)}</span>
            </span>
          </label>
        ))}
      </fieldset>
      <p className="text-xs text-muted-foreground">Next, the node shows exactly what would leave and how large it is, and asks you to confirm.</p>
      <Button size="sm" className="self-start" aria-disabled={busy || to === null || undefined} loading={busy} onClick={() => to !== null && !busy && onSend(to)}>
        Continue
      </Button>
    </div>
  );
}

function SendPanel({ attemptId, onDone }: { attemptId: string; onDone: () => void }) {
  const fabric = useFabric();
  const contacts = useContacts();
  const { busy, run, line } = useAct(onDone);
  const { dialog, attempt, pending } = useConsentFlow();
  const [mode, setMode] = useState<FixesSend | null>(null);
  const [failed, setFailed] = useState(false);
  const [chosen, setChosen] = useState<NodeId | null>(null);
  const [unread, setUnread] = useState(false);
  // The store swallows a failed read: a slice still empty after it is the failure.
  const readTargets = useCallback(() => {
    setUnread(false);
    void Promise.all([apiStore.refreshFabric(), apiStore.refreshContacts()]).then(() => {
      const s = apiStore.getState();
      setUnread(s.fabric === null || s.contacts === null);
    });
  }, []);
  useEffect(() => readTargets(), [readTargets]);
  useEffect(() => {
    let live = true;
    getRepairs()
      .then((r) => r.settings())
      .then(
        (s) => live && setMode(s["heal.fixes.send"]),
        () => live && setFailed(true),
      );
    return () => {
      live = false;
    };
  }, []);
  return (
    <div className="flex flex-col gap-2" data-testid="fix-send">
      {failed ? (
        <p className="text-xs text-destructive">The settings could not be read.</p>
      ) : (
        <SendView
          mode={mode}
          hub={fabric ? (fabric.hub.node_id ?? null) : undefined}
          contacts={contacts}
          failed={unread}
          onRetry={readTargets}
          chosen={chosen}
          busy={busy !== null || pending}
          onChoose={setChosen}
          onSend={(to) => void run("send", async (r) => ((await sendFix(attempt, r, attemptId, to)) === "sent" ? "The node took it to send. It lists under Fixes." : null))}
        />
      )}
      {dialog}
      {line}
    </div>
  );
}

export function SendFix({ attemptId, onDone }: { attemptId: string; onDone: () => void }) {
  const [open, setOpen] = useState(false);
  return (
    <>
      <Button size="sm" className="self-start" aria-expanded={open} onClick={() => setOpen(!open)}>
        Send this fix
      </Button>
      {open ? <SendPanel attemptId={attemptId} onDone={onDone} /> : null}
    </>
  );
}
