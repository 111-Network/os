// Texts for the markdown parser's own tests: seeded nonsense dense in the syntax it reads, so a failing text comes back on the next run.

export type Rand = () => number;

/** mulberry32. */
export function seeded(seed: number): Rand {
  let s = seed | 0;
  return () => {
    s = (s + 0x6d2b79f5) | 0;
    let t = Math.imul(s ^ (s >>> 15), 1 | s);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

const pick = <T>(r: Rand, from: readonly T[]): T => from[Math.floor(r() * from.length)] as T;
const upTo = (r: Rand, n: number): number => Math.floor(r() * (n + 1));
const many = (r: Rand, n: number, one: () => string): string => Array.from({ length: upTo(r, n) }, one).join("");

// U+2028 and a lone \r are whitespace that `.` does not cross and that does not split a line: where a rewritten expression goes wrong.
const SPACE = [" ", " ", " ", "  ", "   ", "     ", "\t", "\u2028", "\u2029", "\r", "\u00a0", "\ufeff", "\v"];
const WORD = ["a", "b", "word", "h", "x1", "_", "é", "\u{1f600}", "0", "\u0001"];
const MARK = ["*", "*", "**", "**", "***", "****", "`", "``", "```", "[", "]", "[[", "]]", "[[", "]]", "(", ")", "](", "](", "\\", "\\", "|", "<", ">", "!", "~", "#", "##", "-", "+", "1.", "<!--", "-->", '"', "'", ' "t"', " 't'", ":", ".", ",", "..", "?", "/"];
const LINK = ["http://", "https://", "http://a.b", "https://a.b/c", "-http://a@", "http://u:p@h/", "http://a.b..", "(http://x\\", "HTTP://a", "javascript:", "data:", "a.md", "b.MD", "../c.md", "../../d.md", "e.md#f", "g.md?h#i", "[k](l.md)", "[m](https://n.o)", "[p](<q.md>)", '[r](s.md "t")', "[[u]]", "[[v|w]]", "[[y/z.md]]", "*e*", "*f g*", "**i**", "*j **k** l*", "`m *n*`", "[o](p?q\u2028r.md?s)"];
const OPEN = ["#", "##", "######", "#######", "-", "*", "+", "-", "1.", "1)", "2.", "123456789.", "1234567890.", ">", ">", "> >", "> > > > >", "```", "```sh", "````", "~~~", "~~~~~", "~~~x", "---", "***", "- - -", "_ _ _ _", "<!--", "<!-- a -->", "<!-->", "-->"];
const FRONT = ["title:", "title: a", "status:x", "k-1 : ", "tags: [a, 'b', \"c\"]", "n: |", "  - ", "\t-", " -", "#", "# c", "k: 'q'", "- z", "--- ", "9:", " - a\u2028b", "k: a\u2028b"];
const EOL = ["\n", "\n", "\n", "\n", "\n\n", "\r\n", "\r", "\u2028"];
/** Lengths around the parser's own limits: a wikilink (200), a label (500), a target and a URL (2000). */
const LIMITS = [190, 199, 200, 205, 495, 501, 1985, 1995, 2001, 2010];

function inline(r: Rand): string {
  return many(r, 10, () => {
    const k = r();
    if (k < 0.24) return pick(r, SPACE).repeat(1 + upTo(r, 2));
    if (k < 0.44) return pick(r, WORD);
    if (k < 0.8) return pick(r, MARK).repeat(r() < 0.1 ? 1 + upTo(r, 4) : 1);
    if (k < 0.996) return pick(r, LINK);
    if (r() < 0.3) return ` http://a@-https://b/${"x".repeat(1975 + upTo(r, 25))} `; // the second one is a link up to 2000 characters
    return pick(r, ["x", "[", "?", ".", " x"]).repeat(pick(r, LIMITS));
  });
}

const gap = (r: Rand, often: number): string => (r() < often ? many(r, 3, () => pick(r, SPACE)) : "");

function line(r: Rand): string {
  const open = r() < 0.7 ? gap(r, 0.4) + pick(r, OPEN) + (r() < 0.7 ? " " : "") + gap(r, 0.4) : gap(r, 0.3);
  return open + (r() < 0.85 ? inline(r) : "") + (r() < 0.2 ? pick(r, ["#", " #", " ##  ", "`", "\u2028", " "]) : "");
}

export function markdownText(r: Rand): string {
  const lines = (n: number, one: (r: Rand) => string): string => many(r, n, () => one(r) + pick(r, EOL));
  if (r() < 0.05) return inline(r) + inline(r) + inline(r);
  let text = r() < 0.25 ? `${pick(r, ["---", "---  ", "\ufeff---"])}\n${lines(6, (q) => (q() < 0.8 ? pick(q, FRONT) + gap(q, 0.6) + (q() < 0.5 ? inline(q) : "") : line(q)))}---\n` : "";
  text += lines(9, line);
  if (r() < 0.1) text += `${pick(r, ["`", "~"]).repeat(3 + upTo(r, 2))}sh\n${lines(3, line)}${pick(r, ["`", "~"]).repeat(3 + upTo(r, 2))}\n${lines(2, line)}`;
  // A comment that closes about 200 lines further down (the reader gives up there), with openers in between.
  if (r() < 0.03) text += `<!-- a\n${pick(r, ["b\n", "\n", "<!--\n"]).repeat(195 + upTo(r, 6))}${pick(r, ["c -->", "c -->", "--> c", "<!-- -->"])}\nafter`;
  return text;
}

/** Lines of an index as `buildSlugIndex` reads it, whole and broken. */
export const indexText = (r: Rand): string => many(r, 14, () => pick(r, ["](", "](", ")", "a", "a.md", "b/a.md", ".md", ".md)", "](c.md)", "](d/e.md)", ".MD", "]", "(", " ", "\n", "../", "/", "\u2028"]));
