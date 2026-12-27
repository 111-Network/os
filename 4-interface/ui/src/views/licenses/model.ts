// Helpers for the Licenses page (`/settings/licenses`), without React: `os/LICENSE.md` and
// `os/THIRD-PARTY-NOTICES.md` are read as the text files the build puts beside the scripts, and described.

/** One of the dashboard's own text files. A page of the app that answers in its place is a failure, not a text. */
export async function readText(url: string): Promise<string> {
  const res = await fetch(url);
  const text = res.ok ? await res.text() : "";
  if (text === "" || /^\s*<!doctype/i.test(text)) throw new Error(`${url}: ${res.status}`);
  return text;
}

/** Lines as an editor counts them: a final newline does not start another line, and an empty text has none. */
export function countLines(text: string): number {
  if (text === "") return 0;
  const lines = text.split(/\r?\n/);
  if (lines[lines.length - 1] === "") lines.pop();
  return lines.length;
}

/** "1 line", "169 lines". */
export function linesText(n: number): string {
  return `${n} ${n === 1 ? "line" : "lines"}`;
}

/** Text of the first `# ` heading outside a fenced code block, or null. The view shows it above the document. */
export function firstHeading(text: string): string | null {
  let fence: string | null = null;
  for (const raw of text.split(/\r?\n/)) {
    const line = raw.trimStart();
    const mark = /^(`{3,}|~{3,})/.exec(line)?.[1];
    if (mark) {
      if (fence === null) fence = mark[0] as string;
      else if (mark[0] === fence) fence = null;
      continue;
    }
    if (fence !== null) continue;
    const h = /^#\s+(.+?)\s*#*\s*$/.exec(raw);
    if (h) return (h[1] as string).trim() || null;
  }
  return null;
}

/** "111network License · 169 lines": the document's own name (the page drops its leading `# Title`) and its size. */
export function describeDoc(text: string): string {
  return [firstHeading(text), linesText(countLines(text))].filter(Boolean).join(" · ");
}

/** Summary of the disclosure that holds the long notices file. */
export function noticesLabel(lines: number): string {
  return `Show all notices (${linesText(lines)})`;
}

/** What the page says while one of the two files ("license", "notices") is read, and when it could not be. */
export const textLoading = (what: string): string => `Reading the ${what}…`;
export const textFailed = (what: string): string => `The ${what} could not be loaded. Try again.`;
