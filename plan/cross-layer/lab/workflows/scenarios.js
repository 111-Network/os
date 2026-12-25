export const meta = {
  name: 'lab-scenarios',
  description: 'Author lab scenarios against real installed nodes, run each until its result is true, review it adversarially and fix what the review finds; product defects come back as data, never worked around',
  phases: [{ title: 'Author' }, { title: 'Review' }, { title: 'Fix' }],
}
// args: { sp, tree, lanes: [[{ id, file, brief, start: 'author'|'refix', report, findings }]], facts }: scenarios of one inner list run one after another, the lists side by
// side; start 'refix' (authored and reviewed in an earlier session): report and findings are given, or say which file holds them
const a = args || {}, SP = a.sp, W = a.tree
const CTX = `YOUR TREE IS ${W}, a git worktree of the 111network mesh OS; two or three scenario authors share it, each writing its own files. Read AGENTS.md, the root README.md
(the owner's vision, never edited), plan/cross-layer/lab/design.md (binding: isolation, the world, the scenarios) and verify/lab/README.md (how to run, how to add a
scenario, the API), then verify/lab/scenarios/s2_mesh.py as the model of style and density, and verify/lab/lab111/ for what exists.
WHAT YOU WRITE: verify/lab/scenarios/<your file>, and its one [[check]] in verify/checks.toml (as S1 and S2 have theirs; 'python3 -I -B verify/run.py --lint' stays LINT
GREEN). The library may grow by a small additive helper several scenarios would use; never change what an existing helper does. A new image or companion pin goes through
images/pins.toml and lab.py images. Unit tests of a pure helper go to verify/tests/test_lab.py.
WHAT A SCENARIO IS: a story a person or another node could live through, on nodes installed by the one command, observed at the API, the wire, the CLI or the disk after a
crash; never an internal. Every claim that could pass on a broken product has a control that shows it can fail (a capture that must see traffic sees some; an attacker's
request that must be refused is accepted when made properly). Exact counts, not "some". Every wait has a deadline and says what it last saw. What is not built yet is a SKIPPED
line naming the board row, never a pass. Stay under about 250 lines and 10 minutes of run time.
A PRODUCT DEFECT IS THE POINT: do not work around one, do not soften the check. Keep the check that shows it, trace the cause in the product's code to file:line, and return it.
A scenario may therefore end RED: say which reds are the product's. Do not edit the product.
${a.facts || ''}
RULES: security first; the design's isolation rules are hard. Remove only what carries your run's lab label (other authors' worlds run beside yours). Python: python3 -I -B, standard
library only, -W error clean. Scratch under ${SP}/tmp/lab-<id>/, deleted at the end. No attribution line, no model name anywhere. Keep each command under 2 minutes, longer ones in
the background. At most five machines at once; the box has 4 CPUs and 15 GB shared with builds: a slow box is no product defect, so give deadlines room.
COMMIT in the tree as "wip lab <ID>: <what>" (git add only your files; if the index is locked, wait and retry; never push, never rebase).`
const DEFECTS = { type: 'array', items: { type: 'object', required: ['severity', 'title', 'evidence', 'cause', 'fix'], properties: {
  severity: { type: 'string', enum: ['high', 'medium', 'low'] }, title: { type: 'string' }, evidence: { type: 'string' }, cause: { type: 'string' }, fix: { type: 'string' } } } }
const DONE = { type: 'object', required: ['result', 'tail', 'defects', 'notes'], properties: {
  result: { type: 'string', enum: ['GREEN', 'RED', 'NOT RUN'] }, tail: { type: 'string' }, defects: DEFECTS, notes: { type: 'string' } } }
const FINDINGS = { type: 'object', required: ['findings', 'sound'], properties: { findings: { type: 'array', items: { type: 'object',
  required: ['severity', 'where', 'defect', 'fix'], properties: { severity: { type: 'string' }, where: { type: 'string' }, defect: { type: 'string' }, fix: { type: 'string' } } } },
  sound: { type: 'array', items: { type: 'string' } } } }
const one = async (s) => {
  const did = s.start === 'refix' ? s.report : await agent(`Author and run lab scenario ${s.id}.\n${CTX}\n\nTHE SCENARIO ${s.id} (${s.file}):\n${s.brief}\n\nRun it for real, repeatedly if a result surprises you, until every line it
prints is true. RETURN: result (the last full run), tail (its output's last 25 lines), defects (each product defect with evidence: the FAIL line, log lines, file:line of the cause, the
smallest right fix), notes (files, commit, what it could not show, library changes; under 250 words).`, { label: s.id, phase: 'Author', model: s.model || 'opus', schema: DONE })
  if (!did) return { id: s.id, error: 'the author died' }
  const rv = s.start === 'refix' ? { findings: s.findings, sound: [] } : await agent(`You are a read-only adversarial reviewer. Tree: ${W}; the change: the commits titled "wip lab ${s.id}:" (git log, git show). Do not edit, commit or start a machine.
The brief given to the author:\n${s.brief}\nThe author's result: ${JSON.stringify(did).slice(0, 9000)}
(1) Hunt in the scenario for: a check that passes on a broken product (an empty answer accepted, no control, a swallowed exception, a timeout into a pass); a promise of the brief not
tested and not said; flakiness; an isolation rule of plan/cross-layer/lab/design.md broken; a leak on a crash. (2) For each product defect claimed: trace it in the product's code and say
in 'defect' whether it is real (start with "PRODUCT:" and give your verdict and file:line). Most severe first; only what you can trace.`, { label: `${s.id} review`, phase: 'Review', schema: FINDINGS, model: 'fable' })
  if (!rv || !rv.findings.length) return { id: s.id, did, review: rv }
  const fix = await agent(`${CTX}\n\nScenario ${s.id} (${s.file}) is authored (commits "wip lab ${s.id}:"). Its brief:\n${s.brief}\nThe author's result:\n${JSON.stringify(did).slice(0, 8000)}\nA reviewer
reports:\n${JSON.stringify(rv.findings).slice(0, 20000)}\nVerify each finding; fix the real ones in the scenario; rebut the wrong ones in notes with evidence. Run it again. RETURN the final result, its
tail, the final list of product defects (corrected by the review), and notes.`, { label: `${s.id} fix`, phase: 'Fix', model: s.model || 'opus', schema: DONE })
  return { id: s.id, did: fix || did, review: rv }
}
const out = await parallel((a.lanes || []).map((l) => async () => { const r = []; for (const s of l) r.push(await one(s)); return r }))
return { scenarios: out.filter(Boolean).flat() }
