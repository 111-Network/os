export const meta = {
  name: 'security-review',
  description: 'Read-only security review of a pinned tree: one finder per threat, then one skeptic per finder who tries to refute each finding; only what survives comes back',
  phases: [{ title: 'Find', detail: 'one reviewer per threat' }, { title: 'Verify', detail: 'one skeptic per reviewer' }],
}
// args: { sp, tree, base, model, skeptic, facts, lenses: [{ key, brief }] }: tree = a worktree nobody writes, base = the commit the reviewed work starts at
const a = args || {}
const SP = a.sp
const FIND = { type: 'object', required: ['findings', 'covered', 'not_covered'], properties: {
  findings: { type: 'array', items: { type: 'object', required: ['severity', 'where', 'defect', 'attacker', 'scenario', 'fix'], properties: {
    severity: { type: 'string', enum: ['critical', 'high', 'medium', 'low'] }, where: { type: 'string' }, defect: { type: 'string' },
    attacker: { type: 'string', description: 'who, and what they need to have' }, scenario: { type: 'string' }, fix: { type: 'string' } } } },
  covered: { type: 'array', items: { type: 'string' } }, not_covered: { type: 'array', items: { type: 'string' } } } }
const VERDICT = { type: 'object', required: ['verdicts'], properties: { verdicts: { type: 'array', items: { type: 'object',
  required: ['n', 'verdict', 'severity', 'why'], properties: { n: { type: 'integer' }, verdict: { type: 'string', enum: ['CONFIRMED', 'PLAUSIBLE', 'REFUTED'] },
    severity: { type: 'string', enum: ['critical', 'high', 'medium', 'low'] }, why: { type: 'string' }, fix: { type: 'string' } } } } } }
const ground = `THE TREE is ${a.tree}, a git worktree of the 111network mesh OS: an offline-first node (daemon 111d in 1-bootstrap/crates/node111, mesh in
5-messaging/crates/mesh111, identity in 2-identity/crates/id111, the local agent in 3-intelligence/crates/agent111, the dashboard in 4-interface/ui, the
root update helper and the units in 1-bootstrap). This is the owner's own project and this is a defensive review of it before a release. READ ONLY: you change
nothing in it, run no build and no test in it, start no daemon. Read AGENTS.md first. What is new since ${a.base} (git diff ${a.base} HEAD in that tree) is what
you review, with whatever older code it touches; Layers 7, 8 and 9 (7-relay, 8-storage, 9-evolution: the README.md of each is its locked spec and says what is
promised) are building, so a route or a module that nothing calls yet is not a defect, but a hole in it is.
WHO ATTACKS: a node in radio or LAN range; a paired hub gone bad; a member of a hub; a server that carries sealed items; a publisher of a dataset, a playbook
or a fix; a web page open in the owner's browser; text in a message or a log that a local model reads; a process of the unprivileged node user against root;
a power cut or a full disk at the worst moment. The floor is a Raspberry Pi: a few hundred bytes that cost a second of CPU or tens of MB count.
${a.facts || ''}
A probe of a claim (a tiny program, python3 -I -B) is welcome under ${SP}/tmp/sec-KEY/ and deleted at the end; at most one small build at a time.
Report only what you can point at with file:line and walk through step by step. No style, no missing tests, no "could be hardened".`
const LENSES = a.lenses
phase('Find')
const out = await pipeline(LENSES,
  l => agent(`You are a security reviewer with one threat to hunt: ${l.key}.\n${ground.replace('KEY', l.key)}\n\nYOUR THREAT\n${l.brief}\n
Work through the code itself, module by module; say in covered what you read whole and in not_covered what you did not reach. Most severe first.`,
    { label: `find:${l.key}`, phase: 'Find', model: a.model, schema: FIND }),
  (r, l) => !r ? { key: l.key, error: 'the reviewer died' } : !r.findings.length ? { key: l.key, ...r, verdicts: [] } :
    agent(`You are a skeptic. A reviewer of the threat "${l.key}" reports the findings below. Try to REFUTE each by reading the code: is the path reachable by that
attacker, does a check before or after it stop it, does the spec promise the opposite? CONFIRMED only when you walked every step yourself; PLAUSIBLE when
one step could not be settled by reading (name it); REFUTED with the file:line that stops it. Correct the severity to what an attacker really gets.
${ground.replace('KEY', 'v-' + l.key)}\n\nFINDINGS (n counts from 1)\n${r.findings.map((f, i) => `${i + 1}. ${JSON.stringify(f)}`).join('\n')}`,
      { label: `verify:${l.key}`, phase: 'Verify', model: a.skeptic || a.model, schema: VERDICT })
      .then(v => ({ key: l.key, ...r, verdicts: v ? v.verdicts : null })))
return out
