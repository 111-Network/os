// Licenses (`/settings/licenses`): this node's own license and the third-party notices, both shipped inside the
// dashboard as the plain text files they are (`?url`: the daemon serves them from the same embedded dist; no script
// carries them) and drawn by the safe markdown renderer the knowledge base uses. The notices file is long: its text
// is only parsed and drawn once the reader opens the disclosure.
import { useEffect, useMemo, useState } from "react";
import { hrefTo } from "../../app/location";
import { Button, ButtonLink } from "../../components/button";
import { Disclosure } from "../../components/disclosure";
import { Panel } from "../../components/panel";
import { SectionHeader } from "../../components/section-header";
import { parseMarkdown } from "../../lib/markdown";
import { Blocks, minHeadingLevel } from "../kb/render";
import { countLines, describeDoc, noticesLabel, readText, textFailed, textLoading } from "./model";
import licenseUrl from "../../../../../LICENSE.md?url";
import noticesUrl from "../../../../../THIRD-PARTY-NOTICES.md?url";

const TEXT = "font-mono text-xs leading-relaxed text-muted-foreground";

/** One markdown document. Headings start one level below the panel's own (sr-only) h2. */
function Doc({ text }: { text: string }) {
  const doc = useMemo(() => parseMarkdown(text), [text]);
  return (
    <article className="max-w-3xl break-words">
      <Blocks blocks={doc.blocks} minLevel={minHeadingLevel(doc.blocks) - 1} />
      {doc.truncated ? <p className={`mt-3 ${TEXT}`}>This document is very long. Only the first part is shown.</p> : null}
    </article>
  );
}

type Text = { state: "loading" } | { state: "ok"; text: string } | { state: "error" };

/** One text file of the dashboard itself, read when the page opens. */
function useText(url: string): { file: Text; retry: () => void } {
  const [file, setFile] = useState<Text>({ state: "loading" });
  const [attempt, setAttempt] = useState(0);
  useEffect(() => {
    let alive = true;
    setFile({ state: "loading" });
    readText(url).then(
      (text) => alive && setFile({ state: "ok", text }),
      () => alive && setFile({ state: "error" }),
    );
    return () => {
      alive = false;
    };
  }, [url, attempt]);
  return { file, retry: () => setAttempt((n) => n + 1) };
}

/** What stands in a panel while its file is read, and when it could not be. */
function Waiting({ what, failed, retry }: { what: string; failed: boolean; retry: () => void }) {
  if (!failed)
    return (
      <p role="status" className={TEXT}>
        {textLoading(what)}
      </p>
    );
  return (
    <div className="flex flex-col items-start gap-2">
      <p role="alert" className="font-mono text-xs leading-relaxed text-destructive">
        {textFailed(what)}
      </p>
      <Button size="sm" onClick={retry}>
        Try again
      </Button>
    </div>
  );
}

function LicensePanel() {
  const { file, retry } = useText(licenseUrl);
  return (
    <Panel title="license" heading={2} chromeEnd={file.state === "ok" ? describeDoc(file.text) : undefined}>
      {file.state === "ok" ? <Doc text={file.text} /> : <Waiting what="license" failed={file.state === "error"} retry={retry} />}
    </Panel>
  );
}

function NoticesPanel() {
  const { file, retry } = useText(noticesUrl);
  const [open, setOpen] = useState(false);
  return (
    <Panel title="third-party notices" heading={2} chromeEnd={file.state === "ok" ? describeDoc(file.text) : undefined} bodyClassName="flex flex-col gap-3">
      <p className={`max-w-prose ${TEXT}`}>
        The licenses of the components this node includes, reproduced so their notice and attribution requirements are met.
      </p>
      {file.state === "ok" ? (
        <Disclosure summary={noticesLabel(countLines(file.text))} onToggle={(e) => setOpen(e.currentTarget.open)}>
          {open ? <Doc text={file.text} /> : null}
        </Disclosure>
      ) : (
        <Waiting what="notices" failed={file.state === "error"} retry={retry} />
      )}
    </Panel>
  );
}

export default function LicensesView() {
  return (
    <div className="flex flex-col gap-6">
      <SectionHeader
        level={1}
        kicker="settings"
        title="Licenses"
        end={
          <ButtonLink href={hrefTo("/settings")} size="sm">
            Settings
          </ButtonLink>
        }
      />
      <p className={`max-w-prose ${TEXT}`}>
        The license this node is distributed under, and the licenses of the third-party components it includes. Both are part of this dashboard: they come from
        this node, never from the internet.
      </p>
      <LicensePanel />
      <NoticesPanel />
    </div>
  );
}
