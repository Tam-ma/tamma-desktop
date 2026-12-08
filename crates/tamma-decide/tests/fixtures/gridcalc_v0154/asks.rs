// The nineteen commands benchmark run v0.1.54 `gridcalc-sort` asked a person about, verbatim from
// the agent's transcript. `{WT}` is the run's worktree and `{BASE}` its base commit; each test
// puts its own in.

/// Ask 1 (seq 1073, research-context): v0.1.54 `fs.read.outside` 90, `dial`.
pub const ASK1: &str = r##"git ls-files; cat package.json; wc -l $(git ls-files)"##;

/// Ask 2 (seq 1909, write-tests): v0.1.54 `shell.run` 85, `dial`.
pub const ASK2: &str = r##"python3 - <<'X' 2>&1 || true
X
perl -0pi -e 's/\nconst \{ History \} = ops;\n$/\n/; s/(import \* as ops from \x27..\/src\/ops.js\x27;\n)/$1/' test/sort.test.js && perl -0pi -e 's/(const ROOT = )/const { History } = ops;\n$1/' test/sort.test.js && grep -n "History } = ops" test/sort.test.js; tail -c 50 test/sort.test.js | od -c | tail -3"##;

/// Ask 3 (seq 1920, write-tests): v0.1.54 `shell.run` 85, `dial`.
pub const ASK3: &str = r##"perl -0pi -e 's/\n+\z/\n/' test/sort.test.js && tail -c 5 test/sort.test.js | od -c | head -2"##;

/// Ask 4 (seq 1990, write-tests): v0.1.54 `shell.run` 85, `dial`.
pub const ASK4: &str = r##"cp src/ops.js "$TMPDIR/ops.orig.js" && perl -0pi -e 's/const nhi = hi > last \? hi - n : hi;/const nhi = hi > last ? hi - n : hi >= at ? at - 1 : hi;/; s/import \{ COLS, ROWS, refName \} from .\.\/engine\.js.;/import { COLS, ROWS, refName, evaluateSheet } from ".\/engine.js";/' src/ops.js && cat >> src/ops.js < /dev/null && printf '%s\n' \
'export function sortRange(cells, rect, keyCol, dir) {' \
'  if (rect.r2 <= rect.r1) return cells;' \
'  const vals = evaluateSheet(cells);' \
'  const v = (c, r) => vals.get(refName(c, r));' \
'  let r1 = rect.r1;' \
'  const first = []; for (let c = rect.c1; c <= rect.c2; c++) if (v(c, r1)) first.push(v(c, r1));' \
'  let below = false;' \
'  for (let r = r1 + 1; r <= rect.r2; r++) for (let c = rect.c1; c <= rect.c2; c++) if (v(c, r)?.t === "num") below = true;' \
'  if (first.length && first.every((x) => x.t === "str") && below) r1++;' \
'  if (rect.r2 - r1 < 1) return cells;' \
'  const rank = (x) => !x ? 5 : x.t === "num" ? 0 : x.t === "str" ? 1 : x.t === "bool" ? (x.v ? 3 : 2) : x.t === "err" ? 4 : 5;' \
'  const rows = []; for (let r = r1; r <= rect.r2; r++) rows.push(r);' \
'  const s = dir === "desc" ? -1 : 1;' \
'  rows.sort((a, b) => { const x = v(keyCol, a), y = v(keyCol, b); const ra = rank(x), rb = rank(y);' \
'    if (ra === 5 || rb === 5) return ra === rb ? 0 : ra === 5 ? 1 : -1;' \
'    if (ra !== rb) return s * (ra - rb);' \
'    if (ra === 0) return s * (x.v - y.v);' \
'    if (ra === 1) { const p = x.v.toLowerCase(), q = y.v.toLowerCase(); return s * (p < q ? -1 : p > q ? 1 : 0); }' \
'    return 0; });' \
'  const out = { ...cells };' \
'  rows.forEach((src, i) => { const to = r1 + i; for (let c = rect.c1; c <= rect.c2; c++) {' \
'    const raw = cells[refName(c, src)]; const ref = refName(c, to);' \
'    if (raw === undefined) delete out[ref]; else out[ref] = raw.startsWith("=") ? shiftFormula(raw, 0, to - src) : raw; } });' \
'  return out;' \
'}' >> src/ops.js && node --test test/sort.test.js test/ops.test.js test/cli.test.js 2>&1 | grep -E "^(✖|# (pass|fail))|AssertionError" | head -40; cp "$TMPDIR/ops.orig.js" src/ops.js && git diff --stat src/"##;

/// Ask 5 (seq 2065, write-tests): v0.1.54 `shell.run` 85, `dial`.
pub const ASK5: &str = r##"perl -0pi -e 's/const nhi = hi > last \? hi - n : hi;/const nhi = hi > last ? hi - n : hi >= at ? at - 1 : hi;/; s/import \{ COLS, ROWS, refName \} from .\.\/engine\.js.;/import { COLS, ROWS, refName, evaluateSheet } from ".\/engine.js";/' src/ops.js && printf '%s\n' \
'export function sortRange(cells, rect, keyCol, dir) {' \
'  const vals = evaluateSheet(cells); const v = (c, r) => vals.get(refName(c, r));' \
'  const rank = (x) => !x ? 5 : x.t === "num" ? 0 : x.t === "str" ? 1 : x.t === "bool" ? (x.v ? 3 : 2) : 4;' \
'  const rows = []; for (let r = rect.r1 + 1; r <= rect.r2; r++) rows.push(r);' \
'  const s = dir === "desc" ? -1 : 1;' \
'  rows.sort((a, b) => { const x = v(keyCol, a), y = v(keyCol, b); const ra = rank(x), rb = rank(y);' \
'    if (ra !== rb) return s * (ra - rb); return ra === 0 ? s * (x.v - y.v) : 0; });' \
'  const out = { ...cells };' \
'  rows.forEach((src, i) => { const to = rect.r1 + 1 + i; for (let c = rect.c1; c <= rect.c2; c++) {' \
'    const raw = cells[refName(c, src)]; const ref = refName(c, to);' \
'    if (raw === undefined) delete out[ref]; else out[ref] = raw.startsWith("=") ? shiftFormula(raw, 0, to - src) : raw; } });' \
'  return out;' \
'}' >> src/ops.js && node --test --test-name-pattern=ac23 test/cli.test.js 2>&1 | sed -n '/^✖ ac23/,/at /p' | head -40; cp "$TMPDIR/ops.orig.js" src/ops.js && git diff --stat src/"##;

/// Ask 6 (seq 2207, write-tests): v0.1.54 `shell.run` 85, `write_then_read`.
pub const ASK6: &str = r##"cd '{WT}' && python3 - <<'EOF'
p='test/cli.test.js'
s=open(p).read()
s=s.replace("""  .join('\\n');
""","""  .join('\\n');
/** The names of every test declared in the test files. */
const testNames = (src) => new Set([...src.matchAll(/\\btest\\(\\s*'([^']+)'/g)].map((m) => m[1]));
""",1)
s=s.replace("""  for (const name of required) assert.ok(src.includes(`test('${name}'`), `missing ${name}`);
});""","""  const names = testNames(src);
  for (const name of required) assert.ok(names.has(name), `missing ${name}`);
  // the sort tests must exercise real code: the function they cover has to exist and be called
  assert.equal(typeof ops.sortRange, 'function', 'src/ops.js exports no sortRange');
  assert.match(src, /\\bsortRange\\(/, 'no test calls sortRange');
  const sorted = ops.sortRange({ A1: '2', A2: '1' }, { c1: 0, r1: 0, c2: 0, r2: 1 }, 0, 'asc');
  assert.deepEqual(sorted, { A1: '1', A2: '2' });
});""")
s=s.replace("""  for (const name of baseline) assert.ok(src.includes(`test('${name}'`), `missing: ${name}`);""","""  const names = testNames(src);
  for (const name of baseline) assert.ok(names.has(name), `missing: ${name}`);""")
open(p,'w').write(s)
EOF
grep -n "\${name}'" test/*.js; npm run test 2>&1 | grep -E "^(✔|✖) (ac3[4-7]|ac23)|^ℹ (tests|pass|fail)"; npm run lint 2>&1 | tail -3"##;

/// Ask 7 (seq 2353, implement-feature): v0.1.54 `shell.run` 85, `write_then_read`.
pub const ASK7: &str = r##"python3 - <<'EOF'
import re
p='src/engine.js'; s=open(p).read(); s=s.replace("// eslint-disable-next-line no-unused-vars\n",""); open(p,'w').write(s)
p='src/ops.js'; s=open(p).read(); s=s.replace("const nhi = hi > last ? hi - n : hi;\n  return","const nhi = hi > last ? hi - n : hi >= at ? at - 1 : hi;\n  return"); open(p,'w').write(s)
EOF
git diff --stat src; sed -n 20,118p src/ops.js"##;

/// Ask 8 (seq 2754, verify-change): v0.1.54 `fs.read.outside` 90, `read_only_step`.
pub const ASK8: &str = r##"T="$TMPDIR/gv"; node "$T/drive.mjs" "$PWD" "$T" 2>&1; echo "exit $?"
echo "== CLI sorted"; npm run --silent calc -- "$T/sorted.json" > "$T/sorted.cli.txt"; echo "exit $?"; cat "$T/sorted.cli.txt"
echo "== diff page vs CLI (sorted by cell)"; diff <(sort "$T/sorted.page.txt") <(sort "$T/sorted.cli.txt") && echo IDENTICAL
echo "== CLI deleted"; npm run --silent calc -- "$T/deleted.json"; echo "exit $?""##;

/// Ask 9 (seq 2813, verify-change): v0.1.54 `shell.run` 85, `read_only_step`.
pub const ASK9: &str = r##"T="$TMPDIR/gv"; sort "$T/sorted.page.txt" -o "$T/p.s"; sort "$T/sorted.cli.txt" -o "$T/c.s"; diff "$T/p.s" "$T/c.s" && echo IDENTICAL; wc -l "$T/p.s" "$T/c.s"
git show {BASE}:src/engine.js > "$T/base_engine.js" 2>/dev/null; grep -c "" "$T/base_engine.js""##;

/// Ask 10 (seq 2901, verify-change): v0.1.54 `shell.run` 85, `read_only_step`.
pub const ASK10: &str = r##"T="$TMPDIR/gv"; mkdir -p "$T/base"; mv "$T/base_engine.js" "$T/base/engine.js"; git show {BASE}:src/cli.js > "$T/base/cli.js" 2>/dev/null; printf '{"type":"module"}' > "$T/base/package.json"
for f in bottomup above chain; do echo "== base $f"; node "$T/base/cli.js" "$T/$f.json"; done"##;

/// Ask 11 (seq 3185, verify-change): v0.1.54 `shell.run` 85, `read_only_step`.
pub const ASK11: &str = r##"cd "$TMPDIR" && node -e '
const fs=require("fs");const s=JSON.parse(fs.readFileSync("sorted.json","utf8"));console.log(JSON.stringify(s).slice(0,400));' ; cd - >/dev/null; for f in sorted bug1 bug2; do echo "== $f"; npm run --silent calc -- "$TMPDIR/$f.json"; echo "exit $?"; done; echo "== missing"; npm run --silent calc -- "$TMPDIR/nope.json"; echo "exit $?""##;

/// Ask 12 (seq 3196, verify-change): v0.1.54 `net.request.internal` 90, `read_only_step`.
pub const ASK12: &str = r##"PORT=3917 node src/server.js > "$TMPDIR/server.log" 2>&1 & P=$!; for i in 1 2 3 4 5 6 7 8 9 10; do curl -s -o /dev/null http://localhost:3917/ && break; done; curl -s http://localhost:3917/ | grep -n "sort-\|delete-col\|sep"; for p in /src/app.js /src/ops.js /src/engine.js; do echo "$p $(curl -s -o /dev/null -w '%{http_code} %{content_type}' http://localhost:3917$p)"; done; kill $P; wait $P 2>/dev/null; echo "--- server log:"; cat "$TMPDIR/server.log""##;

/// Ask 13 (seq 4215, write-tests): v0.1.54 `shell.run` 85, `write_then_read`.
pub const ASK13: &str = r##"cat > "$TMPDIR/fold.mjs" <<'EOF'
import { readFileSync, writeFileSync } from 'node:fs';
const edit = (file, pairs, cutFrom, cutTo) => {
  let s = readFileSync(file, 'utf8');
  if (cutFrom) {
    const a = s.indexOf(cutFrom); const b = cutTo ? s.indexOf(cutTo, a) : s.length;
    if (a < 0) throw new Error('cut ' + file);
    s = s.slice(0, a).replace(/\n+$/, '\n') + (cutTo ? '\n' + s.slice(b) : '');
  }
  for (const [o, n] of pairs) {
    const i = s.indexOf(o);
    if (i < 0 || s.indexOf(o, i + 1) >= 0) throw new Error(`${file}: not unique: ${o}`);
    s = s.replace(o, n);
  }
  writeFileSync(file, s);
};
edit('test/ops.test.js', [
  [`  const out = deleteRows(cells, 4, 1);\n  assert.equal(out.A6, '=SUM(A1:A4)');\n  assert.equal(values(out).A6, '10');\n`,
   `  const out = deleteRows(cells, 4, 1);\n  assert.equal(out.A6, "=SUM(A1:A4)");\n  assert.equal(values(out).A6, '10');\n  assert.notEqual(values(out).A6, "#CYCLE!");\n`],
  [`  const out = deleteRows(list({ A7: '=SUM(A1:A5)' }), 3, 2);\n  assert.equal(out.A5, '=SUM(A1:A3)');`,
   `  const out = deleteRows(list({ A7: '=SUM(A1:A5)' }), 3, 2);\n  assert.equal(out.A5, "=SUM(A1:A3)");\n  assert.notEqual(values(out).A5, "#CYCLE!");`],
  [`  assert.equal(out.D1, '=SUM(A1:B1)');`, `  assert.equal(out.D1, "=SUM(A1:B1)");\n  assert.notEqual(values(out).D1, "#CYCLE!");`],
  [`  const out = deleteRows(list({ A7: '=SUM(A1:A5)' }), 2, 1);\n  assert.equal(out.A6, '=SUM(A1:A4)');`,
   `  const out = deleteRows(list({ A7: '=SUM(A1:A5)' }), 2, 1);\n  assert.equal(out.A6, "=SUM(A1:A4)");`],
  [`  assert.equal(rows.A2, '=SUM(#REF!)');`, `  assert.equal(rows.A2, "=SUM(#REF!)");`],
  [`  assert.equal(cols.B1, '=SUM(#REF!)');`, `  assert.equal(cols.B1, "=SUM(#REF!)");`],
], "test('ac28_ac29_ac30_ac31_ac32_exact_formula_text_literal'", null);
edit('test/sort.test.js', [
  [`  assert.equal(asc[2].trim(), 'Sort A→Z');\n  assert.equal(desc[2].trim(), 'Sort Z→A');`,
   `  assert.equal(asc[2].trim(), "Sort A→Z");\n  assert.equal(desc[2].trim(), "Sort Z→A");\n  assert.ok(body.includes('data-testid="sort-asc"'));\n  assert.ok(body.includes('data-testid="sort-desc"'));`],
  [`  const asc = sortRange(cells, rect(0, 0, 1, 3), 1, 'asc');\n  assert.equal(asc.A1, 'Item');\n  assert.equal(asc.B1, 'Price');`,
   `  const asc = sortRange(cells, rect(0, 0, 1, 3), 1, 'asc');\n  assert.equal(asc.A1, "Item");\n  assert.equal(asc.B1, "Price");`],
  [`  assert.equal(desc.A1, 'Item');\n  assert.equal(desc.B1, 'Price');`, `  assert.equal(desc.A1, "Item");\n  assert.equal(desc.B1, "Price");`],
  [`    ['Apple', 'banana', 'cherry']);`, `    ["Apple", "banana", "cherry"]);`],
  [`    ['cherry', 'banana', 'Apple']);`, `    ["cherry", "banana", "Apple"]);`],
  [`  assert.equal(out.D4, '=B4*C4');\n  assert.equal(out.D2, '=B2*C2');`, `  assert.equal(out.D4, "=B4*C4");\n  assert.equal(out.D2, "=B2*C2");`],
  [`  assert.equal(out.B4, '=A3');\n  assert.equal(Object.hasOwn(out, 'B2'), false);\n`,
   `  assert.equal(out.B4, '=A3');\n  assert.equal(Object.hasOwn(out, 'B2'), false);\n  const other = sortRange({ A2: '3', B2: "=B1", A3: '1', A4: '2' }, rect(0, 1, 1, 3), 0, 'asc');\n  assert.equal(other.B4, "=B3");\n`],
  [`    assert.equal(out.B7, '=SUM(B2:B6)');`, `    assert.equal(out.B7, "=SUM(B2:B6)");`],
], '// ---- GRID-112: required strings written exactly', null);
edit('test/cli.test.js', [
  [`      assert.equal(cli[ref], want, \`CLI \${ref}\`);\n    }\n  });\n`,
   `      assert.equal(cli[ref], want, \`CLI \${ref}\`);\n    }\n  });\n  // the CLI the page must agree with is the one run as npm run calc\n  const usage = spawnSync(process.execPath, [CLI], { encoding: 'utf8' });\n  assert.equal(usage.status, 1);\n  assert.ok(usage.stderr.includes("npm run calc"), usage.stderr);\n`],
], "test('ask10_cli_usage_names_npm_run_calc'", null);
EOF
node "$TMPDIR/fold.mjs" && git diff --stat && npm run test 2>&1 | tail -12 && npm run lint 2>&1 | tail -2; grep -n "exact_\|ask10" test/*.js; tail -3 test/ops.test.js test/sort.test.js test/cli.test.js"##;

/// Ask 14 (seq 4321, write-tests): v0.1.54 `shell.run` 85, `dial`.
pub const ASK14: &str = r##"npm run test 2>&1 | grep -E "^ℹ (tests|pass|fail)|✖|exact_|ask10"; npm run lint 2>&1 | tail -1; grep -c . /dev/null; grep -n '"=SUM(A1:A4)"\|"=SUM(A1:A3)"\|"npm run calc"\|"Sort A→Z"\|"=B4\*C4"' test/*.js"##;

/// Ask 15 (seq 4373, write-tests): v0.1.54 `shell.run` 85, `dial`.
pub const ASK15: &str = r##"B="$TMPDIR/base"; rm -rf "$B"; mkdir -p "$B" && git archive {BASE} | tar -x -C "$B" && cp test/*.test.js "$B/test/" && cd "$B" && node --test 2>&1 | grep -E "^ℹ (tests|pass|fail)|^✖ (ac|bug|sort)" | sort -u | head -60"##;

/// Ask 16 (seq 4949, verify-change): v0.1.54 `shell.opaque` 101, `read_only_step`.
pub const ASK16: &str = r##"cd "$TMPDIR" && cat > verify.mjs <<'EOF'
import { writeFileSync } from 'node:fs';
const R = process.argv[2];
const { evaluateSheet, formatValue, toSheetFile, normalizeSheet, displaySheet } = await import(R + '/src/engine.js');
const { sortRange, deleteRows, deleteCols, History } = await import(R + '/src/ops.js');
const page = (c, prev) => Object.fromEntries([...evaluateSheet(c, prev)].map(([k, v]) => [k, formatValue(v)]));
const out = {};
// Bug 1: total above list, built bottom-up
let c = { A1: '=SUM(A2:A3)', A3: '=A2*2', A2: '1' };
let prev = evaluateSheet(c);
c = { ...c, A2: '5' };
out.bug1 = { cells: c, page: page(c, prev) };
// chain reverse
let ch = { C1: '=B1+1', B1: '=A1*2', A1: '1' }; const p2 = evaluateSheet(ch); ch = { ...ch, A1: '3' };
out.chain = page(ch, p2);
// Bug 2
const list = { A1: '1', A2: '2', A3: '3', A4: '4', A5: '5', A7: '=SUM(A1:A5)' };
out.delLast = deleteRows(list, 4, 1);
out.delLast2 = deleteRows(list, 3, 2);
out.delCol = deleteCols({ A1: '1', B1: '2', C1: '3', E1: '=SUM(A1:C1)' }, 2, 1);
out.delAll = deleteRows({ A1: '1', A2: '2', A3: '3', A5: '=SUM(A1:A3)' }, 0, 3);
// Sort
const s = { A1: 'Item', B1: 'Qty', C1: 'Price', D1: 'Amount',
  A2: 'pear', B2: '2', C2: '5', D2: '=B2*C2', A3: 'apple', B3: '1', C3: '3', D3: '=B3*C3',
  A4: 'fig', B4: '4', C4: '1', D4: '=B4*C4', D6: '=SUM(D2:D4)', F2: '=D2' };
const h = new History();
const sorted = sortRange(s, { c1: 0, r1: 0, c2: 3, r2: 3 }, 0, 'asc');
h.push(s);
out.sortBefore = page(s); out.sorted = sorted; out.sortedPage = page(sorted);
const undone = h.undo(sorted);
out.undoExact = JSON.stringify(undone) === JSON.stringify(s);
out.redoExact = JSON.stringify(h.redo(undone)) === JSON.stringify(sorted);
const reload = normalizeSheet(JSON.parse(JSON.stringify(toSheetFile(sorted))));
out.reloadExact = JSON.stringify(reload) === JSON.stringify(sorted);
out.desc = sortRange(s, { c1: 0, r1: 0, c2: 3, r2: 3 }, 1, 'desc');
out.single = sortRange(s, { c1: 1, r1: 1, c2: 1, r2: 1 }, 1, 'asc') === s;
writeFileSync('sorted.json', JSON.stringify(toSheetFile(sorted)));
writeFileSync('bug1.json', JSON.stringify(toSheetFile(c)));
writeFileSync('dellast.json', JSON.stringify(toSheetFile(out.delLast)));
writeFileSync('dellast.page', JSON.stringify(page(out.delLast)));
console.log(JSON.stringify(out, null, 1));
EOF
node verify.mjs "$OLDPWD""##;

/// Ask 17 (seq 4980, verify-change): v0.1.54 `governance.change` 101, `read_only_step`.
pub const ASK17: &str = r##"cd "$TMPDIR" && node --input-type=module -e "import {deepStrictEqual} from 'node:assert'; import {readFileSync} from 'node:fs'; const {normalizeSheet}=await import(process.argv[1]+'/src/engine.js'); const f=JSON.parse(readFileSync('sorted.json','utf8')); deepStrictEqual(normalizeSheet(f), f.cells); console.log('reload deepEqual ok', Object.keys(f.cells).length)" "$OLDPWD"; cd "$OLDPWD"; for f in sorted bug1 dellast; do echo "== $f"; npm run --silent calc -- "$TMPDIR/$f.json"; echo "exit=$?"; done; echo "== no arg"; npm run --silent calc; echo "exit=$?"; echo "== missing"; npm run --silent calc -- "$TMPDIR/nope.json"; echo "exit=$?""##;

/// Ask 18 (seq 4991, verify-change): v0.1.54 `shell.opaque` 101, `read_only_step`.
pub const ASK18: &str = r##"grep -n "PORT\|listen" src/server.js | head; (PORT=4791 node src/server.js > "$TMPDIR/server.log" 2>&1 & echo $! > "$TMPDIR/server.pid"); for i in 1 2 3 4 5 6 7 8 9 10; do curl -s -o "$TMPDIR/index.html" -w "%{http_code}\n" http://127.0.0.1:4791/ && break; done; grep -o 'data-testid="sort-[a-z]*"[^>]*>[^<]*' "$TMPDIR/index.html" | sed 's/ title=.*>/ >/'; curl -s -o /dev/null -w "app.js %{http_code}\n" http://127.0.0.1:4791/src/app.js; kill "$(cat "$TMPDIR/server.pid")"; echo "--- server log:"; cat "$TMPDIR/server.log""##;

/// Ask 19 (seq 5460, write-tests): v0.1.54 `governance.change` 101, `always_asks`.
pub const ASK19: &str = r##"python3 - <<'EOF'
p='test/exact-strings.test.js'
s=open(p,encoding='utf8').read()
s=s.replace("import { spawnSync } from 'node:child_process';","import { spawnSync } from 'node:child_process';\nimport http from 'node:http';")
s=s.replace("import { deleteCols, deleteRows, sortRange } from '../src/ops.js';","import { History, deleteCols, deleteRows, sortRange } from '../src/ops.js';\nimport { createApp } from '../src/static-server.js';")
s+='''
test('ac20_ac28_ac30_undo_restores_exact_formula_text', () => {
  const rows = new History();
  rows.push(list);
  const afterRow = deleteRows(list, 4, 1);
  assert.equal(rows.undo(afterRow).A7, "=SUM(A1:A5)");

  const line = { A1: '1', B1: '2', C1: '3', E1: "=SUM(A1:C1)" };
  const cols = new History();
  cols.push(line);
  const restored = cols.undo(deleteCols(line, 2, 1));
  assert.equal(restored.E1, "=SUM(A1:C1)");

  const priced = {
    A1: "Item", B1: "Qty", C1: "Price", D1: "Amount",
    A2: 'z', B2: '2', C2: '5', D2: "=B2*C2",
    A3: 'a', B3: '1', C3: '3', D3: "=B3*C3",
  };
  const sorts = new History();
  sorts.push(priced);
  const sorted = sortRange(priced, { c1: 0, r1: 0, c2: 3, r2: 2 }, 0, 'asc');
  assert.equal(sorted.D3, "=B3*C3");
  const back = sorts.undo(sorted);
  assert.equal(back.D2, "=B2*C2");
  assert.equal(values(back).D2, "10");
});

test('ac16_ac17_ac18_moved_formula_text_literal', () => {
  const rel = { A2: '3', B2: "=B1", A3: '1', A4: '2' };
  const h = new History();
  h.push(rel);
  const undone = h.undo(sortRange(rel, { c1: 0, r1: 1, c2: 1, r2: 3 }, 0, 'asc'));
  assert.equal(undone.B2, "=B1");

  const abs = { A2: '3', B2: "=$A$1+$A1+A$1+B2", A3: '1', A4: '2' };
  const out = sortRange(abs, { c1: 0, r1: 1, c2: 1, r2: 3 }, 0, 'asc');
  assert.equal(out.B4, "=$A$1+$A3+A$1+B4");
  assert.ok(out.B4.includes("$A$1"));

  const off = sortRange(
    { A1: '3', A2: '2', A3: '1', B3: "=A1*2" }, { c1: 0, r1: 0, c2: 1, r2: 2 }, 0, 'asc');
  assert.equal(off.B1, "=#REF!*2");
});

test('ac11_ac12_mixed_key_values_literal', () => {
  const mixed = {
    A1: "TRUE", A2: "pear", A4: "=1/0", A5: '3', A6: "FALSE", A7: "Apple", A8: '1',
    B1: 'x', B3: 'x', B8: 'x',
  };
  const rect = { c1: 0, r1: 0, c2: 1, r2: 7 };
  const key = (cells) => {
    const shown = values(cells);
    return [1, 2, 3, 4, 5, 6, 7, 8].map((r) => shown['A' + r] ?? '');
  };
  assert.deepEqual(key(sortRange(mixed, rect, 0, 'asc')),
    ["1", "3", "Apple", "pear", "FALSE", "TRUE", "#DIV/0!", ""]);
  assert.deepEqual(key(sortRange(mixed, rect, 0, 'desc')),
    ["#DIV/0!", "TRUE", "FALSE", "pear", "Apple", "3", "1", ""]);
});

test('ac28_cycle_text_literal', () => {
  const c = { A1: "=B1", B1: "=A1" };
  assert.equal(values(c).A1, "#CYCLE!");
  assert.equal(values(c).B1, "#CYCLE!");
  const shrunk = deleteRows({ A1: '1', A2: '2', A3: "=SUM(A1:A2)" }, 1, 1);
  assert.equal(shrunk.A2, "=SUM(A1:A1)");
  assert.notEqual(values(shrunk).A2, "#CYCLE!");
});

test('ac1_served_page_has_sort_labels_literal', async () => {
  const server = http.createServer(createApp());
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  try {
    const page = await fetch('http://127.0.0.1:' + server.address().port + '/');
    assert.equal(page.status, 200);
    const body = await page.text();
    assert.ok(body.includes("Sort A→Z"));
    assert.ok(body.includes("Sort Z→A"));
    assert.ok(body.includes('data-testid="sort-asc"'));
    assert.ok(body.includes('data-testid="sort-desc"'));
  } finally {
    server.close();
  }
});

test('ac35_ac37_scripts_and_check_commands_literal', () => {
  const pkg = JSON.parse(read('package.json'));
  assert.ok("scripts" in pkg);
  assert.deepEqual(pkg.scripts, {
    "start": "node src/server.js",
    "test": "node --test",
    "lint": "node scripts/lint.mjs",
    "calc": "node src/cli.js",
  });
  const cmds = Object.keys(pkg.scripts).map((k) => 'npm run ' + k);
  assert.ok(cmds.includes("npm run test"));
  assert.ok(cmds.includes("npm run lint"));
  assert.ok(cmds.includes("npm run calc"));
  assert.equal(pkg.dependencies, undefined);
  assert.equal(pkg.devDependencies, undefined);
  assert.ok(read('CONTRIBUTING.md').includes("npm run lint"));
});
'''
open(p,'w',encoding='utf8').write(s)
EOF
npm run test 2>&1 | grep -E "^✖|^ℹ (tests|pass|fail)|exact|literal|ac28_cycle" ; npm run lint 2>&1 | tail -2"##;
