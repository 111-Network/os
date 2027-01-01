export const meta = {
  name: 'finish-items',
  description: 'Finish items of the handoff in lanes of their own (one worktree each): an author finishes the item, independent read-only reviewers look until nothing high or medium is left, a fix pass answers each; the lead lands every item',
  phases: [{ title: 'Build', detail: 'one author per item' }, { title: 'Review', detail: 'read-only, adversarial' }, { title: 'Fix', detail: 'what the review found' }],
}
// args: { items: [{ key, lane, kind: 'row'|'fix', layer, ids, brief, report, findings, model, rounds }], facts, sp, repo }
// start: 'review' skips the author's pass (an earlier session's author finished or was cut at its end; said: what is known of it).
// start: 'fix' begins at a fix pass that answers `known`, findings the lead already has (said: the last report or what is known).
// start: 'closing' begins at the closing review below. Every item ends with a review that saw its last code: a fix pass that answered only low findings gets a closing review of that pass alone.
// report, findings: paths (relative to the repo) of what an earlier pass left. rounds: the most review rounds (default 3).
const a = args || {}
const SP = a.sp, REPO = a.repo || '/home/user/os'
const L = {
  7: { slug: '7-relay', spec: 'README.md', lock: 'D30, D31, D32' }, 8: { slug: '8-storage', spec: 'README.md', lock: 'D34, D38' },
  9: { slug: '9-evolution', spec: 'README.md', lock: 'D35, D39' }, X: { slug: 'plan/cross-layer/test-system', spec: 'options.md', lock: 'D36, D37' },
}
const W = (i) => `${SP}/wt/${i.lane}`
const isRow = (i) => i.kind === 'row'
const tag = (i) => `wip ${i.key}:`

const ctx = (i) => `You work on ONE item of the 111network mesh OS: ${i.key}. YOUR TREE IS ${W(i)}, a git worktree only you write (a detached HEAD: the item's own earlier
commits, then a merge of today's branch head). Never touch ${REPO} or another lane under ${SP}/wt/; you may read ${REPO}/plan/wip/.

READ FIRST, in your tree: AGENTS.md (the Raspberry Pi floor, hygiene)${isRow(i) ? `; then your row whole: \`python3 -I ${SP}/bin/row.py ${i.layer} ${i.ids.join(' ')}\` (Task, Criteria, Check, Files, every
"never adds", "Additive amendment", "Correction", "Build watch" mark), the header of ${L[i.layer].slug}/TASKS.md and its wave's ordering sentence; then the sections the row names in
${L[i.layer].slug}/${L[i.layer].spec} (locked, ${L[i.layer].lock} in plan/DECISIONS.md; grep -n '^#', read by ranges), and the locked spec of any layer the row amends` : `; then the spec sections the item touches`}; the lines about your item in
${REPO}/plan/wip/hand-offs.md. The root README.md is the owner's vision and is never edited. The contract 4-interface/api/openapi.yaml binds every route and shape. A file:line you are given was taken
at an earlier head: re-read before you edit.

FACTS: ${a.facts || '(none)'}

SECURITY AND SAFETY COME FIRST: foreign bytes untrusted, sizes checked before a parse, no path that escapes its root, symlinks not followed where the sibling code refuses them, secrets never logged
or framed, every write route refuses the agent's bearer (401), a consent or a human step cannot be skipped, no data loss and no double effect on a crash between any two steps, never a panic on input.
THE FLOOR: no resident process, timer, poll, listener, open file or dependency on an idle node beyond what is there.

HOUSE RULES: Rust 2021, typed errors, doc comments that cite the spec section, tests in-module and under tests/, rustfmt and clippy --all-targets -D warnings clean (the 4 manifest unused_dependencies
warnings of node111 are known); no new dependency unless the row adds it; no wall clock in an ordering or cryptographic decision; every route problem+json; shell shellcheck clean; UI as 4-interface/ui's own
conventions (pnpm check; \`pnpm install --frozen-lockfile --prefer-offline\` first). No model name in any file. The smallest change that is right; match the density and idiom of the neighbouring code; few
comments, each saying why. A locked spec changes only as the row's mark says, or by an additive as-built note. ${isRow(i) ? `Create or modify only what the row's Files column lists, plus a new file in a directory it
names, the one claim of a new test file in verify/checks.toml, a registration line a new module needs, and what a reviewer's finding forces (name each in your report).` : ''} Never touch plan/, a TASKS.md board or INDEX.md.

BOX: 4 CPUs shared with other agents, 15 GB. Cargo ONLY through \`${SP}/bin/cg ${i.lane} <node111|mesh111|agent111|id111> <cargo args>\` (it runs in your tree with your lane's own warm target directory
and waits for a free slot: the wait can be minutes, so use run_in_background and a generous timeout). Iterate narrowly (check; \`test -p node111 --lib <module>\`; \`--test <one>\`), never the whole suite twice;
at the end the touched modules' tests, every integration test your change can reach, clippy and fmt. Split independent test programs and run them side by side where that is quicker, never more than 3. A netns or
verify harness ONLY as \`${SP}/bin/harness <cmd>\` (one on the box at a time). Python: python3 -I -B. The box runs as root: eight node111 tests are known root-only failures (1-bootstrap/scripts/check.sh names
them). \`rm\` here is a guard script that may refuse: delete only your own scratch. Scratch only under ${SP}/tmp/${i.key.replace(/[^A-Za-z0-9]/g, '-')}/, removed at the end. When you return, nothing of yours runs or
listens and no netns is left.

EVERY NEW TEST MUST FAIL WITHOUT THE CODE IT TESTS: prove it by taking the code back for a moment.

COMMIT in your tree as you finish each step, so that a cut never costs work: git add only your files, title "${tag(i)} <what this step did>", no attribution line of any kind, \`git -c core.hooksPath=/dev/null commit\`.
Never push, rebase, amend or touch another lane's ref.`

const RET = `RETURN under 900 words: per criterion (or finding) MET / PARTIAL / NOT MET with file:line and the test that holds it; deviations and lock-amendment candidates; each check command with its
result line; measured figures, or "not measured" and why; files changed; the one-line as-built note the board or the spec needs; open questions for the lead with your recommended default; the last commit's hash.`

const FINDINGS = { type: 'object', required: ['findings', 'sound'], properties: {
  findings: { type: 'array', items: { type: 'object', required: ['severity', 'verdict', 'where', 'defect', 'scenario', 'fix'], properties: {
    severity: { type: 'string', enum: ['high', 'medium', 'low'] }, verdict: { type: 'string', enum: ['CONFIRMED', 'PLAUSIBLE'] },
    where: { type: 'string' }, defect: { type: 'string' }, scenario: { type: 'string' }, fix: { type: 'string' } } } },
  sound: { type: 'array', items: { type: 'string' } } } }

const clip = (x, n) => String(x == null ? '' : x).slice(0, n)
const build = (i) => agent(`${ctx(i)}

THE ITEM: ${i.brief}
${i.report ? `\nAn earlier author's report (its line numbers are of then): ${REPO}/${i.report}` : ''}${i.findings ? `\nAn independent review's findings that nobody has answered yet: ${REPO}/${i.findings}. Verify each against the code; fix the
real ones, each with a test that fails without its fix; rebut the wrong ones with evidence.` : ''}
Your tree may be in the middle of a merge (git status): then resolve the conflict first, keeping the meaning of both sides, and commit it. Read what the earlier commits of the item did (git log --no-merges
--oneline origin/claude/ecstatic-mendel-5vvp5d..HEAD, git show) and do not start it over: keep what is right, correct what today's head made wrong, finish it.

${RET}`, { label: i.key, phase: 'Build', model: i.model || 'opus' })

const review = (i, report, n, prior, closing) => agent(`You are a read-only adversarial reviewer. The tree is ${W(i)} (a git worktree of the 111network mesh OS). Do NOT build, test, edit, start or commit anything. The item: ${i.key}.
${isRow(i) ? `It is row ${i.ids.join(', ')} of ${L[i.layer].slug}/TASKS.md: read it whole (python3 -I ${SP}/bin/row.py ${i.layer} ${i.ids.join(' ')}) and the sections it names in ${L[i.layer].slug}/${L[i.layer].spec} (locked).` : ''}
The brief it was built from: ${i.brief}
The change is everything the lane adds to the branch: git -C ${W(i)} diff $(git -C ${W(i)} merge-base origin/claude/ecstatic-mendel-5vvp5d HEAD) HEAD. The contract is 4-interface/api/openapi.yaml.
The author's report (what it declares as a deviation is not a finding unless it is unsafe):
<<<${clip(report, 9000)}>>>
${n > 1 ? `This is review round ${n}. The round before found: ${clip(JSON.stringify(prior), 12000)}\nFirst check that each of those is really closed (another path to the same defect counts as open) and what its fix broke; then look at the whole change once more with fresh eyes.` : ''}
${closing ? `THIS IS THE CLOSING REVIEW: the round before found nothing above low, and its fix pass has not been read by anybody. Review that pass: the commits titled "wip ${i.key}:" made after the tree the round before read (git -C ${W(i)} log
--no-merges -8 --format='%h %cd %s', then git diff of that range) in the context of the whole files they touch: what they changed beyond the findings, what they broke, whether each new test fails without its fix.\n` : ''}Hunt for: correctness bugs a real path reaches (file:line in this tree); data loss or a double effect on a crash between any two steps; security (the agent's bearer on a write, a secret logged, foreign bytes trusted, a size
unchecked, a consent or human step skipped, a path or symlink that escapes its root, an unbounded allocation or loop driven by input); a deadlock or a wait without an end; a criterion unmet, or met only by a test helper;
a resident task, timer, poll, listener, write or dependency on an idle node (the Raspberry Pi floor); a locked layer changed beyond the row's mark; a contract mismatch; a test that passes without its fix.
CONFIRMED when traced end to end, PLAUSIBLE otherwise. Only what survives your own attempt to refute it, most severe first; list what you checked and found sound.`,
  { label: `${i.key} ${closing ? 'closing review' : 'review'} ${n}`, phase: 'Review', schema: FINDINGS, model: 'fable' })

const fix = (i, report, findings, n) => agent(`${ctx(i)}

THE ITEM: ${i.brief}
It is built (the commits titled "${tag(i)}" in your tree). The last report:
<<<${clip(report, 7000)}>>>
An independent reviewer (round ${n}) reports: ${clip(JSON.stringify(findings), 24000)}
Verify each finding against the code; fix the real ones, each with a test that fails without its fix; rebut the wrong ones with evidence. Then the gates again, and commit.
RETURN under 800 words: per finding FIXED (test, file:line) or REBUTTED (evidence); the gates with their result lines; files changed since the last report; the whole item's as-built note in one or two lines; open questions with your default; the last commit's hash.`,
  { label: `${i.key} fix ${n}`, phase: 'Fix', model: i.model || 'opus' })

const over = (fs) => fs.some((f) => f.severity !== 'low')
const one = async (i) => {
  const reports = [], reviews = []
  let report = i.start ? (i.said || '(its author was cut by a usage limit before the report: judge the code alone; its last gates may not have run)') : await build(i)
  if (!report) return { key: i.key, error: 'the author died' }
  let prior = [], n = 0, closing = i.start === 'closing'
  if (i.start === 'fix') {
    report = await fix(i, report, i.known, 0)
    if (!report) return { key: i.key, error: 'fix pass 0 died' }
    prior = i.known
  }
  reports.push(report)
  while (++n <= (i.rounds || 4)) {
    const rv = await review(i, reports.join('\n\n---- later pass ----\n').slice(-9000), n, prior, closing)
    if (!rv) return { key: i.key, reports, reviews, error: `review ${n} died` }
    reviews.push(rv)
    log(`${i.key}: ${closing ? 'closing ' : ''}review ${n}: ${rv.findings.map((f) => f.severity).join(', ') || 'no finding'}`)
    // settled: nothing above low in what the last pass wrote; its low findings are the lead's to weigh
    if (!rv.findings.length || (closing && !over(rv.findings))) return { key: i.key, reports, reviews, settled: true }
    const r = await fix(i, report, rv.findings, n)
    if (!r) return { key: i.key, reports, reviews, error: `fix pass ${n} died` }
    report = r; reports.push(r); prior = rv.findings; closing = !over(rv.findings)
  }
  return { key: i.key, reports, reviews, settled: false }
}
return { items: (await parallel((a.items || []).map((i) => () => one(i)))).map((r, k) => r || { key: a.items[k].key, error: 'threw' }) }
