// A draft's download screen (os/9-evolution/README.md §9 item 1, §14.1): both files are shown in full before either can be saved, and the
// full node id goes into them only when the person ticks it. The node renders the files; this screen never edits them.
import { Button } from "../../../components/button";

export interface DraftFiles {
  /** The `git am` mbox and the pull request text, as the node rendered them. */
  mbox: string;
  pr: string;
}

export const INCLUDE_ID_TEXT = "Include the node id. Publishing it links your GitHub account to this node's permanent identity.";

/** A character that does not show, or reorders or breaks the text, is written by its number: the screen says what the file holds. */
export const visible = (s: string): string =>
  s.replace(/(?![\t\n])[\p{Cc}\p{Cf}\p{Zl}\p{Zp}\p{Default_Ignorable_Code_Point}]/gu, (c) => `<U+${c.codePointAt(0)!.toString(16).toUpperCase().padStart(4, "0")}>`);

export const mboxName = (fixId: string): string => `fix-${fixId.replace(/[^A-Za-z0-9._-]/g, "").slice(0, 64)}.mbox`;

export function saveText(name: string, text: string): void {
  const url = URL.createObjectURL(new Blob([text], { type: "text/plain;charset=utf-8" }));
  const a = document.createElement("a");
  a.href = url;
  a.download = name;
  a.click();
  URL.revokeObjectURL(url);
}

export interface DraftScreenProps {
  id: string;
  includeNodeId: boolean;
  /** The files rendered for this tick; null while they are not loaded, so nothing unseen is saved. */
  files: DraftFiles | null;
  onIncludeNodeId: (v: boolean) => void;
}

const PRE = "max-h-96 overflow-auto whitespace-pre-wrap break-words border border-border bg-secondary/20 p-2 font-mono text-xs text-foreground [unicode-bidi:isolate]";

export function DraftScreen({ id, includeNodeId, files, onIncludeNodeId }: DraftScreenProps) {
  const parts: [string, string, string][] = files
    ? [
        ["Download mbox", mboxName(id), files.mbox],
        ["Download PR.md", "PR.md", files.pr],
      ]
    : [];
  return (
    <div className="flex flex-col gap-3" data-testid="draft-screen">
      <label className="flex items-start gap-2 text-xs text-foreground">
        <input type="checkbox" checked={includeNodeId} onChange={(e) => onIncludeNodeId(e.target.checked)} />
        <span>{INCLUDE_ID_TEXT}</span>
      </label>
      {files === null ? <p className="text-xs text-muted-foreground">The two files are not loaded, so there is nothing to save yet.</p> : null}
      {parts.map(([label, name, text]) => (
        <div key={name} className="flex flex-col gap-2">
          <p className="break-all font-mono text-xs text-muted-foreground">{name}</p>
          <pre className={PRE}>{visible(text)}</pre>
          <Button size="sm" className="self-start" onClick={() => saveText(name, text)}>
            {label}
          </Button>
        </div>
      ))}
    </div>
  );
}
