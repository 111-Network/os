export const meta = {
  name: 'board-lanes',
  description: 'Build rows of the Layer 7, 8 and 9 boards in isolated worktrees (one lane = one worktree with its own warm target dir); each row: author, independent read-only review, one fix pass; every pass commits in its lane, the lead lands each row on the branch',
  phases: [{ title: 'Rows', detail: 'author, review, fix per row' }],
}
// args: { rows: [{ id, layer, lane, model, after: ['L8:D6'], note, start: 'author'|'review'|'refix', report, findings, review: true }], facts, sp, repo }
// A bundle is one entry whose id joins rows of neighbouring files with '+' ('D10+D11'): one author builds them in order, one commit each, one review, one fix.
// A row whose `after` names a row of another lane needs that row landed first: the script refuses it. Rows of one lane run in order.
const a = args || {}
const REPO = a.repo || '/home/user/os'
const SP = a.sp
const ROWS = a.rows || []
const L = {
  7: { slug: '7-relay', name: 'Relay & Presence', lock: 'D30, D31, D32' },
  8: { slug: '8-storage', name: 'Storage & Shared State', lock: 'D34, D38' },
  9: { slug: '9-evolution', name: 'Self-Healing & Evolution', lock: 'D35, D39' },
  X: { slug: 'plan/cross-layer/test-system', name: 'the cross-layer test system', lock: 'D36, D37', spec: 'options.md' },
}
const key = (r) => `L${r.layer}:${r.id}`
const ids = (r) => r.id.split('+')
const many = (r) => ids(r).length > 1
const wt = (r) => `${SP}/wt/${r.lane}`

const ctx = (r) => {
  const l = L[r.layer], W = wt(r)
  return `You build ${many(r) ? `THE ${ids(r).length} ROWS ${ids(r).join(', ')}, in that order,` : 'ONE row'} of the Layer ${r.layer} (${l.name}) build board of the 111network mesh OS. YOUR TREE IS ${W}, a git worktree only you
write (a detached HEAD holding the branch head plus the rows landed before yours). Never touch ${REPO} or another lane under ${SP}/wt/.

READ FIRST, in ${W}: AGENTS.md (the Raspberry Pi floor, hygiene), then your row whole: \`python3 ${SP}/bin/row.py ${r.layer} ${ids(r).join(' ')}\` (Task, Criteria,
Check, Files, any "never adds", "Additive amendment", "Correction" or "Build watch" mark), the header of ${l.slug}/TASKS.md and the ordering sentence of
your row's wave. Then the sections your row names in ${l.slug}/${l.spec || 'README.md'} (locked, ${l.lock} in plan/DECISIONS.md): find them with grep -n '^#' and read with
sed -n ranges, plus the locked spec of any layer your row amends. The root README.md is the owner's vision and is never edited. Contract:
4-interface/api/openapi.yaml, binding for every route and shape. A file:line the row cites was pinned at an earlier head: re-read it before you edit. The
status cells of rows already built (✅) are as-built facts.

AS-BUILT FACTS FOR THIS RUN:
${a.facts || '(none)'}

FILES: create or modify only what your row's Files column lists, plus a new file inside a directory it names, the one claim of a new test file in
verify/checks.toml, and a tiny registration line a new module needs (name each in your report). A change needed elsewhere: do not make it, report it under
deviations. Never touch plan/, a TASKS.md board, INDEX.md, the root README.md or a spec, unless your row's Files names it. A locked layer changes only as
the row's mark says.

SECURITY AND SAFETY COME FIRST: foreign bytes untrusted, sizes checked before parse, no path that escapes its root, symlinks not followed where the
sibling code refuses them, secrets never logged or framed, every write route refuses the agent's bearer (401), a consent or human step cannot be skipped, no
data loss on a crash between any two steps, never a panic on input.

HOUSE RULES: Rust 2021, typed errors, doc comments citing "§x.y" of your layer's spec, unit tests in-module, integration tests under tests/, rustfmt and
clippy --all-targets -D warnings clean (the 4 manifest unused_dependencies warnings of node111 are known: ignore, never remove); no new dependency unless
your row adds it; no wall clock in an ordering or cryptographic decision; every route problem+json; shell: as the sibling scripts, shellcheck clean; UI as
4-interface/ui's own conventions (pnpm check); no model name in any file. Match the density and idiom of the neighbouring code. Do not over-comment.

BOX: 4 CPUs shared with other agents. Cargo ONLY through \`${SP}/bin/cg ${r.lane} <node111|mesh111|agent111|id111> <cargo args>\`: it runs in your tree with
your lane's warm target dir and waits for a free slot. Iterate narrowly (check; test -p node111 --lib <module>; --test <one>), run your row's full Check
once at the end with clippy and fmt. A netns or verify harness ONLY as \`${SP}/bin/harness <cmd>\` (one at a time on the box). Python: python3 -I -B. The box
runs as root: eight node111 tests are known root-only failures (1-bootstrap/scripts/check.sh names them). pnpm from your tree's 4-interface/ui
(\`pnpm install --frozen-lockfile --prefer-offline\` first). Scratch only under ${SP}/tmp/${r.layer}-${r.id}/, deleted at the end. When you return, nothing of
yours runs or listens and no netns is left. A command over 2 minutes: run it in the background and wait for it.

Every new test must fail without the code it tests: prove it by reverting temporarily.

COMMIT when your pass is done: in ${W}, git add only your files, then git commit titled "wip ${many(r) ? `L${r.layer}:<row id>: <what this pass did>" (ONE COMMIT PER ROW, each row finished and its Check run before the next begins; a review-fix pass: one commit titled "wip L${r.layer}:${ids(r)[ids(r).length - 1]}: review fixes of ${ids(r).join(', ')}` : `${key(r)}: <what this pass did>`}" (no attribution line of any
kind; the hook runs the knowledge-base check). Never push, never rebase, never amend another row's commit.`
}

const RET = `RETURN a report under 900 words (under 1,400 for a bundle): per criterion of each row MET / PARTIAL / NOT MET with file:line; deviations and lock-amendment candidates; the
Check commands with their result lines; measured figures or "not measured" and why; files changed; open questions for the lead; the commit hash.`

const FINDINGS = {
  type: 'object', required: ['findings', 'sound'],
  properties: {
    findings: { type: 'array', items: { type: 'object', required: ['severity', 'verdict', 'where', 'defect', 'scenario', 'fix'], properties: {
      severity: { type: 'string', enum: ['high', 'medium', 'low'] }, verdict: { type: 'string', enum: ['CONFIRMED', 'PLAUSIBLE'] },
      where: { type: 'string' }, defect: { type: 'string' }, scenario: { type: 'string' }, fix: { type: 'string' } } } },
    sound: { type: 'array', items: { type: 'string' } },
  },
}

const task = (r) => `TASK: row${many(r) ? 's' : ''} ${ids(r).join(', ')} of ${L[r.layer].slug}/TASKS.md.${r.note ? `\n\nLEAD NOTE (read first): ${r.note}` : ''}`

const author = (r) => agent(`${ctx(r)}\n\n${task(r)}\n\n${RET}`, { label: key(r), phase: 'Rows', model: r.model || 'opus' })

const review = (r, report) => agent(`You are a read-only adversarial reviewer. The tree is ${wt(r)} (a git worktree of the 111network mesh OS). Do NOT run
cargo, pnpm or any build, do NOT edit a file, do NOT start a process, do NOT commit. Review row${many(r) ? 's' : ''} ${ids(r).join(', ')} of ${L[r.layer].slug}/TASKS.md (read it whole:
python3 ${SP}/bin/row.py ${r.layer} ${ids(r).join(' ')}) against the spec sections it names (${L[r.layer].slug}/${L[r.layer].spec || 'README.md'}, locked) and the contract
(4-interface/api/openapi.yaml). The row's change is the commits titled ${ids(r).map((i) => `"wip L${r.layer}:${i}"`).join(', ')}: git -C ${wt(r)} log --oneline -12, then git show each.${r.note ? `
Lead note the author had: ${r.note}` : ''}
The author's report (a deviation it declares is not a finding unless it is unsafe; report what it did not declare):
<<<${String(report).slice(0, 9000)}>>>
Hunt for: correctness bugs reachable from a real path (cite file:line in this tree); data loss or a double effect on a crash between any two steps; security (the
agent's bearer on a write, a secret logged, foreign bytes trusted, a size unchecked, a consent or human step that can be skipped, a path or symlink that
escapes its root, an unbounded allocation or loop driven by input); a criterion unmet or met only by a test helper; the "never adds" clause broken (a
resident task, timer, poll, listener, file write, dependency on an idle node: the Raspberry Pi floor); a locked layer changed beyond the row's mark; a
contract mismatch; a test that passes without its fix. CONFIRMED when traced end to end, PLAUSIBLE otherwise. Report only what survives your own scrutiny,
most severe first; list what you checked and found sound.`,
  { label: `${key(r)} review`, phase: 'Rows', schema: FINDINGS, model: 'fable' })

const refix = (r, report, findings) => agent(`${ctx(r)}\n\n${task(r)}\n\nThe row is authored (the commits titled ${ids(r).map((i) => `"wip L${r.layer}:${i}"`).join(', ')} in your tree). Its report:
<<<${String(report).slice(0, 7000)}>>>
An independent reviewer reports: ${JSON.stringify(findings).slice(0, 24000)}
Verify each finding against the code; fix the real ones, each with a test that fails without its fix; rebut the wrong ones with evidence. Re-run the row's
Check, clippy and fmt; commit. RETURN per finding FIXED / REBUTTED with evidence, the gates with their result lines, files changed, open questions for the
lead, the commit hash; under 700 words.`, { label: `${key(r)} fix`, phase: 'Rows', model: r.model || 'opus' })

const done = {}, settle = {}
for (const r of ROWS) done[key(r)] = new Promise((res) => { settle[key(r)] = res })

const run = async (r, laneOut) => {
  for (const d of r.after || []) {
    const dep = ROWS.find((x) => key(x) === d)
    if (dep && dep.lane !== r.lane) return { row: key(r), error: `follows ${d} of another lane: land it first` }
  }
  if (laneOut.some((x) => x.error)) return { row: key(r), error: 'not started: an earlier row of its lane failed' }
  const start = r.start || 'author'
  const report = start === 'author' ? await author(r) : (r.report || '(authored in an earlier session; its report is lost: judge the code alone)')
  if (!report) return { row: key(r), error: 'the author died' }
  if (r.review === false) return { row: key(r), report }
  const rv = start === 'refix' ? { findings: r.findings || [], sound: [] } : await review(r, report)
  if (!rv) return { row: key(r), report, error: 'the reviewer died' }
  if (!rv.findings.length) { log(`${key(r)}: reviewed, no finding`); return { row: key(r), report, review: rv } }
  const fix = await refix(r, report, rv.findings)
  log(`${key(r)}: ${rv.findings.length} findings, fix pass ${fix ? 'done' : 'died'}`)
  return { row: key(r), report, review: rv, fix, ...(fix ? {} : { error: 'the fix pass died' }) }
}

phase('Rows')
const lanes = [...new Set(ROWS.map((r) => r.lane))]
const out = await parallel(lanes.map((n) => async () => {
  const laneOut = []
  for (const r of ROWS.filter((x) => x.lane === n)) laneOut.push(await run(r, laneOut))
  return laneOut
}))
return { rows: out.filter(Boolean).flat() }
