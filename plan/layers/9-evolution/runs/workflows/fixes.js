export const meta = {
  name: 'fix-findings',
  description: 'Fix confirmed review findings in isolated worktrees: one group of findings per lane (author with a failing test first, independent read-only review, one fix pass); every fix is its own commit in the lane, the lead lands them',
  phases: [{ title: 'Fix', detail: 'one author per group of findings' }, { title: 'Review', detail: 'read-only, adversarial' }, { title: 'Second pass', detail: 'what the review found' }],
}
// args: { groups: [{ name, lane, model, file | findings: [...], note, start: 'review', report }], facts, sp, repo }; start 'review': the fixes are committed in
// the lane already (an earlier session's author), report is its report or where to read it
const a = args || {}
const SP = a.sp, REPO = a.repo || '/home/user/os'
const ctx = (g) => `YOUR TREE IS ${SP}/wt/${g.lane}, a git worktree of the 111network mesh OS that only you write (a detached HEAD at the branch head). Never touch
${REPO} or another lane under ${SP}/wt/. Read AGENTS.md there first (the Raspberry Pi floor, hygiene), then the spec sections each finding names. The root
README.md is the owner's vision and is never edited; a locked spec changes only where a finding's fix asks for an as-built note, and then additively.
Contract: 4-interface/api/openapi.yaml, binding for every route and shape. File:line references were taken at a slightly earlier head: re-read before you edit.
${a.facts || ''}
SECURITY AND SAFETY FIRST: foreign bytes untrusted, sizes checked before parse, secrets never logged, every write route refuses the agent's bearer, a consent
cannot be skipped, no data loss on a crash between any two steps, never a panic on input. No new dependency, resident process, timer or poll.
HOUSE RULES: Rust 2021, typed errors, doc comments citing the spec section, rustfmt and clippy --all-targets -D warnings clean (the 4 manifest
unused_dependencies warnings of node111 are known); shell shellcheck clean; UI as 4-interface/ui's conventions (pnpm check; \`pnpm install --frozen-lockfile
--prefer-offline\` first); no model name in any file. The smallest change that closes the hole; match the neighbouring code; do not over-comment.
BOX: 4 CPUs shared. Cargo ONLY through \`${SP}/bin/cg ${g.lane} <node111|mesh111|agent111|id111> <cargo args>\` (it waits for a free slot; warm target dir).
Iterate narrowly; at the end the touched crates' whole module tests, clippy and fmt. A netns or verify harness ONLY as \`${SP}/bin/harness <cmd>\`. Python:
python3 -I -B. The box runs as root: eight node111 tests are known root-only failures (1-bootstrap/scripts/check.sh names them). Scratch only under
${SP}/tmp/fix-${g.name}/, deleted at the end; nothing of yours keeps running. A command over 2 minutes runs in the background.
COMMIT each finding's fix on its own in your tree: "wip fix ${g.name}:<finding number>: <what>" (no attribution line of any kind). Never push, never rebase.
Never touch plan/, a TASKS.md board or INDEX.md: name in your report the one-line note each needs.`
const FINDINGS = { type: 'object', required: ['findings', 'sound'], properties: {
  findings: { type: 'array', items: { type: 'object', required: ['severity', 'verdict', 'where', 'defect', 'scenario', 'fix'], properties: {
    severity: { type: 'string', enum: ['high', 'medium', 'low'] }, verdict: { type: 'string', enum: ['CONFIRMED', 'PLAUSIBLE'] },
    where: { type: 'string' }, defect: { type: 'string' }, scenario: { type: 'string' }, fix: { type: 'string' } } } },
  sound: { type: 'array', items: { type: 'string' } } } }
// `file`: a JSON list of findings on disk ({n, severity, where, defect, scenario, fix, check}), read by the agents themselves
const list = (g) => (g.file ? `Read them whole, first: ${g.file}` : g.findings.map((f) => `#${f.n} ${JSON.stringify(f)}`).join('\n\n'))
// One lane has one writer: the groups of a lane run one after another, the lanes in parallel.
const lanes = {}
for (const g of a.groups || []) (lanes[g.lane] = lanes[g.lane] || []).push(g)
const run = (g) => pipeline([g],
  (g) => g.start === 'review' ? (g.report || '(its report is lost: judge the code alone)') : agent(`You fix CONFIRMED findings of an integrated review.\n${ctx(g)}\n\n${g.note ? `LEAD NOTE: ${g.note}\n\n` : ''}THE FINDINGS (each verified by a second reader,
whose \`check.fix\` corrects the first proposal: prefer it):\n${list(g)}\n\nFor each: re-trace it in the code; write the test that fails today; fix; see it pass; commit. A finding you can
refute with evidence: do not change code, say why. RETURN under 900 words: per finding FIXED (test name, file:line, commit) or REBUTTED (evidence); gates with
their result lines; files changed; what the board or spec needs in one line each; open questions.`, { label: `fix:${g.name}`, phase: 'Fix', model: g.model || 'opus' }),
  async (report, g) => {
    if (!report) return { group: g.name, error: 'the author died' }
    const rv = await agent(`You are a read-only adversarial reviewer. The tree is ${SP}/wt/${g.lane}. Do NOT build, edit, start or commit anything. Review the commits titled
"wip fix ${g.name}:" (git -C ${SP}/wt/${g.lane} log --oneline -20, then git show each) against these findings:\n${list(g).slice(0, 30000)}\n\nThe author's report:\n<<<${String(report).slice(0, 8000)}>>>
Hunt for: a finding not really closed (another path reaches the same defect); a regression or a new hole the fix opens; a deadlock, a wait without a bound or a
double effect; a crash window; a contract or locked-spec mismatch; a resident timer or poll added; a test that passes without its fix. CONFIRMED when traced end
to end, PLAUSIBLE otherwise; most severe first; only what survives your own scrutiny.`, { label: `review:${g.name}`, phase: 'Review', schema: FINDINGS, model: 'fable' })
    return { group: g.name, report, review: rv }
  },
  async (r, g) => {
    if (!r || r.error || !r.review || !r.review.findings.length) return r
    const fix = await agent(`${ctx(g)}\n\nThe fixes titled "wip fix ${g.name}:" are in your tree. Their report:\n<<<${String(r.report).slice(0, 7000)}>>>\nAn independent reviewer reports:
${JSON.stringify(r.review.findings).slice(0, 24000)}\nVerify each against the code; fix the real ones, each with a test that fails without it; rebut the wrong ones with evidence. Re-run the gates;
commit. RETURN per finding FIXED / REBUTTED with evidence, gates, files changed, open questions; under 700 words.`, { label: `second:${g.name}`, phase: 'Second pass', model: g.model || 'opus' })
    return { ...r, fix }
  }).then((r) => r[0])
const out = await parallel(Object.values(lanes).map((gs) => async () => {
  const done = []
  for (const g of gs) done.push(await run(g))
  return done
}))
return { groups: out.filter(Boolean).flat() }
