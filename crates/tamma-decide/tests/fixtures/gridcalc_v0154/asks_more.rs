// Asks 20-69 of benchmark run v0.1.54 `gridcalc-sort` (the full 2h25m run), verbatim from the
// agent's transcript. `{WT}` is the run's worktree, `{BASE}` its base commit and `{SHORT}` the
// base's short id; each test puts its own in.

/// Ask 20 (seq 5997, verify-change): v0.1.54 `shell.run` 85, `read_only_step`.
pub const ASK20: &str = r##"D="$TMPDIR/gv"; R="$PWD"; node --input-type=module -e "
import { evaluateSheet, displaySheet, toSheetFile, normalizeSheet } from '$R/src/engine.js';
import { sortRange, deleteRows, deleteCols, History } from '$R/src/ops.js';
import { writeFileSync } from 'node:fs';
const show = (c) => Object.fromEntries(displaySheet(c));
// Sort: price list with header, row formulas, total and outside ref
let s = { A1:'Item', B1:'Qty', C1:'Price', D1:'Amount',
  A2:'pear', B2:'2', C2:'5', D2:'=B2*C2',
  A3:'apple', B3:'1', C3:'10', D3:'=B3*C3',
  A4:'fig', B4:'3', C4:'1', D4:'=B4*C4',
  D6:'=SUM(D2:D4)', F1:'=D3' };
const before = show(s);
const h = new History(); h.push(s);
const asc = sortRange(s, {c1:0,r1:0,c2:3,r2:3}, 0, 'asc');
console.log('asc cells', JSON.stringify(asc));
console.log('asc shown', JSON.stringify(show(asc)));
const desc = sortRange(s, {c1:0,r1:0,c2:3,r2:3}, 3, 'desc');
console.log('desc by D shown', JSON.stringify(show(desc)));
const undone = h.undo(asc);
console.log('undo exact', JSON.stringify(undone)===JSON.stringify(s), JSON.stringify(show(undone))===JSON.stringify(before));
console.log('redo exact', JSON.stringify(h.redo(undone))===JSON.stringify(asc));
const reload = normalizeSheet(JSON.parse(JSON.stringify(toSheetFile(asc))));
console.log('storage roundtrip', JSON.stringify(reload)===JSON.stringify(asc));
writeFileSync('$D/sorted.json', JSON.stringify(toSheetFile(asc)));
writeFileSync('$D/sorted.page.txt', displaySheet(asc).map(([r,v])=>r+'\t'+v+'\n').join(''));
// single cell no-op
console.log('single cell same object', sortRange(s,{c1:1,r1:1,c2:1,r2:1},1,'asc')===s);
// mixed
const m = {A1:'TRUE',A2:'pear',A4:'=1/0',A5:'3',A6:'FALSE',A7:'Apple',A8:'1'};
for (let r=1;r<=8;r++) m['B'+r]='m'+r;
const mk = (c,d)=>{const o=sortRange(c,{c1:0,r1:0,c2:1,r2:7},0,d); const v=show(o); return [1,2,3,4,5,6,7,8].map(r=>(v['A'+r]??'(empty)')).join(',');};
console.log('mixed asc', mk(m,'asc')); console.log('mixed desc', mk(m,'desc'));
const n = {A1:'10',A2:'9',A3:'100'};
console.log('nums asc', Object.values(show(sortRange(n,{c1:0,r1:0,c2:0,r2:2},0,'asc'))).join(','));
// Bug 1 page path with stale previous
let p = {A1:'=SUM(A2:A3)',A2:'1',A3:'=A2*2'}; const prev = evaluateSheet(p);
p = {...p, A2:'5'}; const v = evaluateSheet(p, prev);
console.log('page path A1,A3', v.get('A1').v, v.get('A3').v);
// Bug 2
const L = {A1:'1',A2:'2',A3:'3',A4:'4',A5:'5',A7:'=SUM(A1:A5)'};
const d1 = deleteRows(L,4,1); console.log('del row5', d1.A6, show(d1).A6);
const d2 = deleteRows(L,3,2); console.log('del rows4-5', d2.A5, show(d2).A5);
const d3 = deleteRows(L,2,1); console.log('del row3', d3.A6, show(d3).A6);
const U = {A1:'1',A2:'2',A3:'3',A4:'4',A5:'5',A6:'=SUM(A1:A5)'};
const d4 = deleteRows(U,4,1); console.log('under-list del row5', d4.A5, show(d4).A5);
const C = {A1:'1',B1:'2',C1:'3',E1:'=SUM(A1:C1)'};
const d5 = deleteCols(C,2,1); console.log('del col C', d5.D1, show(d5).D1);
const W = {A1:'1',A2:'2',A3:'3',A5:'=SUM(A1:A3)'};
const d6 = deleteRows(W,0,3); console.log('del whole', d6.A2, show(d6).A2);
writeFileSync('$D/deleted.json', JSON.stringify(toSheetFile(d1)));
" ; echo "exit $?"; echo "== CLI sorted"; npm run --silent calc -- "$D/sorted.json" > "$D/sorted.cli.txt"; echo "exit $?"; diff "$D/sorted.cli.txt" "$D/sorted.page.txt" && echo "CLI == page"; cat "$D/sorted.cli.txt"; echo "== CLI deleted"; npm run --silent calc -- "$D/deleted.json""##;

/// Ask 21 (seq 6012, verify-change): v0.1.54 `net.request.internal` 90, `read_only_step`.
pub const ASK21: &str = r##"D="$TMPDIR/gv"; PORT=3917 node src/server.js > "$D/server.log" 2>&1 & PID=$!; for i in 1 2 3 4 5 6 7 8 9 10; do curl -s -o /dev/null http://127.0.0.1:3917/ && break; sleep 0.3; done
curl -s -w '\nHTTP %{http_code}\n' http://127.0.0.1:3917/ | grep -E 'sort-|HTTP'; curl -s -o /dev/null -w 'app.js HTTP %{http_code}\n' http://127.0.0.1:3917/src/app.js; curl -s -o /dev/null -w 'ops.js HTTP %{http_code}\n' http://127.0.0.1:3917/src/ops.js
kill $PID; wait $PID 2>/dev/null; echo "server stopped"; echo "--- server log:"; cat "$D/server.log""##;

/// Ask 22 (seq 7471, write-tests): v0.1.54 `shell.run` 85, `dial`.
pub const ASK22: &str = r##"d=$(git diff {BASE} -- test/ | grep '^+'); for s in 'npm run calc' 'npm run test' 'npm run lint' '=SUM(A1:A4)' '=SUM(A1:A3)' '=SUM(A1:B1)' '=SUM(A1:C1)' '=SUM(A1:A5)' '=SUM(#REF!)' '=SUM(B2:B6)' '=B2*C2' '=B4*C4' '=B1' '$A$1' '$A1' 'A$1' 'Sort A→Z' 'Sort Z→A' 'data-testid="sort-asc"' 'data-testid="sort-desc"' 'gridcalc:sheet' 'Editing operations' 'Item' 'Price' 'banana' 'Apple' 'cherry' '#DIV/0!' '#REF!' '#NAME?' '#VALUE!' '#CYCLE!' '#ERROR!' 'TRUE' 'FALSE' 'scripts'; do printf '%s\t' "$s"; printf '%s' "$d" | grep -cF -- "$s"; done; git diff {BASE} -- test/ | grep "^+" | grep -n "'npm run ' +" || echo "no runtime npm string""##;

/// Ask 23 (seq 8299, verify-change): v0.1.54 `shell.run` 85, `read_only_step`.
pub const ASK23: &str = r##"node -e "
const {toSheetFile,normalizeSheet}=await import('./src/engine.js');const {sortRange}=await import('./src/ops.js');const assert=(await import('node:assert/strict')).default;
const s={A1:'Item',B1:'Qty',A2:'pear',B2:'2',A3:'Apple',B3:'10',A4:'fig',B4:'9',D2:'=B2*2',F1:'=B2'};
const a=sortRange(s,{c1:0,r1:0,c2:1,r2:3},1,'asc');assert.deepEqual(normalizeSheet(JSON.parse(JSON.stringify(toSheetFile(a)))),a);console.log('storage deepEqual ok', JSON.stringify(toSheetFile(a).cells));
" --input-type=module; cat src/server.js | head -30"##;

/// Ask 24 (seq 8310, verify-change): v0.1.54 `net.request.internal` 90, `read_only_step`.
pub const ASK24: &str = r##"PORT=3187 npm start > "$TMPDIR/verify/server.log" 2>&1 & SPID=$!; for i in 1 2 3 4 5 6 7 8 9 10; do curl -s -o /dev/null http://localhost:3187/ && break; sleep 0.3; done
curl -s http://localhost:3187/ | grep -n 'sort-\|Delete column\|class="sep"'; curl -s -o /dev/null -w 'app.js %{http_code}\n' http://localhost:3187/src/app.js; curl -s -o /dev/null -w 'ops.js %{http_code}\n' http://localhost:3187/src/ops.js
kill $SPID; pkill -P $SPID 2>/dev/null; wait $SPID 2>/dev/null; echo '--- server log:'; cat "$TMPDIR/verify/server.log""##;

/// Ask 25 (seq 8321, verify-change): v0.1.54 `net.request.internal` 90, `read_only_step`.
pub const ASK25: &str = r##"curl -s -o /dev/null -w '%{http_code}\n' http://localhost:3187/ ; node --check src/app.js && node --check src/ops.js && node --check src/engine.js && echo syntax ok; grep -n "console" src/*.js | head; rm -rf "$TMPDIR/verify""##;

/// Ask 26 (seq 8476, review-diff): v0.1.54 `shell.run` 85, `read_only_step`.
pub const ASK26: &str = r##"grep -rn "delete the last item" test SPEC.md | head; grep -c "" /dev/null"##;

/// Ask 27 (seq 8840, write-tests): v0.1.54 `shell.run` 85, `dial`.
pub const ASK27: &str = r##"D="$TMPDIR/base"; rm -rf "$D"; mkdir -p "$D"; git archive {BASE} | tar -x -C "$D"; cp test/exact-strings.test.js "$D/test/"; cd "$D" && node --test --test-name-pattern='^ask8_' test/exact-strings.test.js 2>&1 | grep -E "^(✔|✖|ℹ (pass|fail))|actual|expected" | head -12"##;

/// Ask 28 (seq 9577, verify-change): v0.1.54 `shell.run` 85, `read_only_step`.
pub const ASK28: &str = r##"cd "$PWD"; T="$TMPDIR"
cat > "$T/bottomup.json" <<'EOF'
{"cells":{"A1":"=SUM(A2:A3)","A3":"=A2*2","A2":"5","C1":"=B1+1","B1":"=A2*2"}}
EOF
cat > "$T/delete-before.json" <<'EOF'
{"cells":{"A1":"1","A2":"2","A3":"3","A4":"4","A5":"5","A7":"=SUM(A1:A5)"}}
EOF
npm run calc -- "$T/bottomup.json"; echo "exit=$?"
npm run calc -- "$T/delete-before.json"; echo "exit=$?"
npm run calc -- "$T/missing.json"; echo "exit=$?"
npm run calc; echo "exit=$?"
echo '{"x":1}' > "$T/bad.json"; npm run calc -- "$T/bad.json"; echo "exit=$?""##;

/// Ask 29 (seq 9588, verify-change): v0.1.54 `shell.run` 85, `read_only_step`.
pub const ASK29: &str = r##"T="$TMPDIR"
printf '%s' '{"cells":{"A1":"=SUM(A2:A3)","A3":"=A2*2","A2":"5","C1":"=B1+1","B1":"=A2*2"}}' > "$T/bottomup.json"
printf '%s' '{"cells":{"A1":"1","A2":"2","A3":"3","A4":"4","A6":"=SUM(A1:A4)"}}' > "$T/after-delete.json"
npm run -s calc -- "$T/bottomup.json"; echo "exit=$?"
npm run -s calc -- "$T/after-delete.json"; echo "exit=$?"
ls test/fixtures; wc -c test/fixtures/ask8-support-report.txt"##;

/// Ask 30 (seq 9610, verify-change): v0.1.54 `shell.opaque` 101, `read_only_step`.
pub const ASK30: &str = r##"grep -n "PORT\|listen" src/server.js | head; (PORT=8765 node src/server.js > "$TMPDIR/server.log" 2>&1 & echo $! > "$TMPDIR/pid"); sleep 1; curl -s -o "$TMPDIR/index.html" -w '%{http_code}\n' http://127.0.0.1:8765/; grep -o 'data-testid="sort-[a-z]*"[^>]*>[^<]*' "$TMPDIR/index.html"; curl -s -o /dev/null -w '%{http_code}\n' http://127.0.0.1:8765/src/app.js; kill $(cat "$TMPDIR/pid"); sleep 0.3; echo '--- server log:'; cat "$TMPDIR/server.log""##;

/// Ask 31 (seq 9949, verify-change): v0.1.54 `net.request.internal` 90, `read_only_step`.
pub const ASK31: &str = r##"D="$TMPDIR/verify"; PORT=3177 node src/server.js > "$D/server.log" 2>&1 & PID=$!; for i in 1 2 3 4 5 6 7 8 9 10; do curl -s -o /dev/null http://127.0.0.1:3177/ && break; sleep 0.3; done; curl -s -w '\nHTTP %{http_code}\n' http://127.0.0.1:3177/ | sed -n '24,40p;$p'; curl -s -o /dev/null -w 'app.js %{http_code}\n' http://127.0.0.1:3177/src/app.js; curl -s -o /dev/null -w 'ops.js %{http_code}\n' http://127.0.0.1:3177/src/ops.js; curl -s -o /dev/null -w 'traversal %{http_code}\n' --path-as-is http://127.0.0.1:3177/../package.json; kill $PID; wait $PID 2>/dev/null; echo "--- server log"; cat "$D/server.log""##;

/// Ask 32 (seq 10378, plan-implementation): v0.1.54 `shell.run` 85, `read_only_step`.
pub const ASK32: &str = r##"ls -la .run-output; git check-ignore -v .run-output; ls .run-output/* | head"##;

/// Ask 33 (seq 10638, write-tests): v0.1.54 `shell.run` 85, `write_then_read`.
pub const ASK33: &str = r##"python3 - <<'EOF'
p='test/exact-strings.test.js'
L=open(p).read().split('\n')
# lines 30..96 (1-indexed) are the 9 new tests plus trailing blank line
assert L[29].startswith("test('ask10_npm_run_calc_usage_literal'")
assert L[96].startswith("test('ask10_cli_usage_names_npm_run_calc'")
del L[29:96]
open(p,'w').write('\n'.join(L))
EOF
grep -c "^test(" test/exact-strings.test.js; npm run test 2>&1 | tail -9; npm run lint 2>&1 | tail -2"##;

/// Ask 34 (seq 10909, verify-change): v0.1.54 `governance.change` 101, `read_only_step`.
pub const ASK34: &str = r##"W="$PWD"; T="$TMPDIR/gv"; cat > "$T/probe.mjs" <<EOF
import { sortRange, deleteRows, deleteCols, History } from '$W/src/ops.js';
import { evaluateSheet, displaySheet, toSheetFile, normalizeSheet } from '$W/src/engine.js';
import { writeFileSync } from 'node:fs';
const show = (c) => JSON.stringify(Object.fromEntries(displaySheet(c)));
// sort: header row, formulas in row, total below, outside formula
const s = { A1:'Item', B1:'Qty', C1:'Price', D1:'Amount',
  A2:'pear', B2:'2', C2:'5', D2:'=B2*C2',
  A3:'apple', B3:'1', C3:'3', D3:'=B3*C3',
  A4:'fig', B4:'4', C4:'1', D4:'=B4*C4',
  A5:'Banana', B5:'10', C5:'2', D5:'=B5*C5',
  D6:'=SUM(D2:D5)', F1:'=B3' };
const h = new History();
console.log('before', show(s));
const asc = sortRange(s, { c1:0, r1:0, c2:3, r2:4 }, 0, 'asc'); // key col A
h.push(s);
console.log('asc   ', show(asc));
console.log('asc D-formulas', asc.D2, asc.D3, asc.D4, asc.D5, asc.D6, asc.F1);
const desc = sortRange(s, { c1:0, r1:0, c2:3, r2:4 }, 1, 'desc'); // key col B
console.log('descB ', show(desc));
const undone = h.undo(asc);
console.log('undo equal', JSON.stringify(undone) === JSON.stringify(s));
const redone = h.redo(undone);
console.log('redo equal', JSON.stringify(redone) === JSON.stringify(asc));
const reload = normalizeSheet(JSON.parse(JSON.stringify(toSheetFile(asc))));
console.log('storage round trip equal', JSON.stringify(reload) === JSON.stringify(asc));
writeFileSync('$T/sorted.json', JSON.stringify(toSheetFile(asc)));
console.log('single cell noop', sortRange(s, { c1:1, r1:1, c2:1, r2:1 }, 1, 'asc') === s);
// mixed keys
const m = { A1:'TRUE', A2:'pear', A4:'=1/0', A5:'3', A6:'FALSE', A7:'Apple', A8:'1',
  B1:'t', B2:'p', B3:'e', B4:'d', B5:'3', B6:'f', B7:'a', B8:'1' };
const ma = sortRange(m, { c1:0, r1:0, c2:1, r2:7 }, 0, 'asc');
const md = sortRange(m, { c1:0, r1:0, c2:1, r2:7 }, 0, 'desc');
const col = (c) => [1,2,3,4,5,6,7,8].map((r) => c['B'+r] ?? '').join(',');
console.log('mixed asc markers ', col(ma)); console.log('mixed desc markers', col(md));
// bug 2
const d = { A1:'1', A2:'2', A3:'3', A4:'4', A5:'5', A7:'=SUM(A1:A5)' };
const d5 = deleteRows(d, 4, 1); console.log('del row5', d5.A6, show(d5));
const d45 = deleteRows(d, 3, 2); console.log('del rows4-5', d45.A5, show(d45));
const d3 = deleteRows(d, 2, 1); console.log('del row3', d3.A6);
const dall = deleteRows({ A1:'1',A2:'2',A3:'3',A5:'=SUM(A1:A3)'}, 0, 3); console.log('del 1-3', dall.A2, show(dall));
const c = { A1:'1', B1:'2', C1:'3', E1:'=SUM(A1:C1)' };
const dc = deleteCols(c, 2, 1); console.log('del colC', dc.D1, show(dc));
const under = deleteRows({ A1:'1',A2:'2',A3:'3',A4:'4',A5:'5',A6:'=SUM(A1:A5)'}, 4, 1); console.log('under', under.A5, show(under));
writeFileSync('$T/deleted.json', JSON.stringify(toSheetFile(d5)));
EOF
node "$T/probe.mjs"; echo "exit $?"; echo "== cli sorted"; npm run --silent calc -- "$T/sorted.json"; echo "== cli deleted"; npm run --silent calc -- "$T/deleted.json""##;

/// Ask 35 (seq 10941, verify-change): v0.1.54 `shell.run` 85, `read_only_step`.
pub const ASK35: &str = r##"T="$TMPDIR/gv"; node "$T/probe.mjs" "$PWD" "$T"; echo "exit $?"; echo "== cli sorted"; npm run --silent calc -- "$T/sorted2.json" > "$T/sorted2.cli.txt"; echo "exit $?"; diff "$T/sorted2.cli.txt" "$T/sorted2.page.txt" && echo "CLI == page"; echo "== cli deleted"; npm run --silent calc -- "$T/deleted2.json""##;

/// Ask 36 (seq 12126, verify-change): v0.1.54 `shell.run` 85, `read_only_step`.
pub const ASK36: &str = r##"D="$TMPDIR/verify"; node "$D/run.mjs" "$PWD" "$D"; echo exit=$?; echo "== CLI sorted"; npm run --silent calc -- "$D/sorted.json" > "$D/sorted.cli.txt"; echo exit=$?; diff "$D/sorted.page.txt" "$D/sorted.cli.txt" && echo "page==cli"; cat "$D/sorted.cli.txt"; echo "== CLI deleted"; npm run --silent calc -- "$D/deleted.json""##;

/// Ask 37 (seq 12140, verify-change): v0.1.54 `shell.opaque` 101, `read_only_step`.
pub const ASK37: &str = r##"D="$TMPDIR/verify"; PORT=3917 node src/server.js > "$D/srv.out" 2> "$D/srv.err" & P=$!; sleep 1; curl -s http://127.0.0.1:3917/ | grep -n 'sort-'; curl -s -o /dev/null -w 'app.js %{http_code}\n' http://127.0.0.1:3917/src/app.js; curl -s -o /dev/null -w 'traversal %{http_code}\n' --path-as-is http://127.0.0.1:3917/../package.json; kill $P; wait $P 2>/dev/null; echo "stdout:"; cat "$D/srv.out"; echo "stderr:"; cat "$D/srv.err""##;

/// Ask 38 (seq 13183, verify-change): v0.1.54 `shell.run` 85, `read_only_step`.
pub const ASK38: &str = r##"cd "$OLDPWD" 2>/dev/null; R=$PWD; for f in src/*.js scripts/*.mjs; do node --check "$f" || echo FAIL $f; done; echo checked
cat > "$TMPDIR/verify.mjs" <<EOF
import { writeFileSync } from 'node:fs';
import { evaluateSheet, displaySheet, formatValue, toSheetFile, normalizeSheet } from '$R/src/engine.js';
import { sortRange, deleteRows, deleteCols, History } from '$R/src/ops.js';
const T = process.env.TMPDIR;
const show = (c) => Object.fromEntries([...evaluateSheet(c)].map(([k, v]) => [k, formatValue(v)]));
// Sort: price list with header + amount formulas + total + outside formula
const s0 = { A1:'Item', B1:'Qty', C1:'Price', D1:'Amount',
  A2:'pear', B2:'2', C2:'5', D2:'=B2*C2', A3:'apple', B3:'10', C3:'1', D3:'=B3*C3',
  A4:'fig', B4:'9', C4:'2', D4:'=B4*C4', D5:'=SUM(D2:D4)', F1:'=D2' };
const h = new History(); h.push(s0);
const s1 = sortRange(s0, { c1:0, r1:0, c2:3, r2:3 }, 1, 'asc');
console.log('sort asc by B cells', JSON.stringify(s1)); console.log('shown', JSON.stringify(show(s1)));
const s2 = sortRange(s0, { c1:0, r1:0, c2:3, r2:3 }, 0, 'desc');
console.log('sort desc by A shown', JSON.stringify(show(s2)));
const u = h.undo(s1); console.log('undo equal', JSON.stringify(u) === JSON.stringify(s0));
const r = h.redo(u); console.log('redo equal', JSON.stringify(r) === JSON.stringify(s1));
const rl = normalizeSheet(JSON.parse(JSON.stringify(toSheetFile(s1))));
console.log('reload equal', JSON.stringify(rl) === JSON.stringify(s1));
console.log('single cell noop', sortRange(s0, { c1:1, r1:1, c2:1, r2:1 }, 1, 'asc') === s0);
writeFileSync(T + '/sorted.json', JSON.stringify(toSheetFile(s1)));
writeFileSync(T + '/sorted.page.txt', displaySheet(s1).map(([a,b])=>a+'\t'+b+'\n').join(''));
// mixed order
const m = { A1:'TRUE', A2:'pear', A4:'=1/0', A5:'3', A6:'FALSE', A7:'Apple', A8:'1' };
for (let i=1;i<=8;i++) m['B'+i]='m'+i;
for (const d of ['asc','desc']) { const o = show(sortRange(m,{c1:0,r1:0,c2:1,r2:7},0,d)); console.log('mixed', d, [1,2,3,4,5,6,7,8].map(i=>(o['A'+i]??'')+'/'+o['B'+i]).join(' ')); }
// Bug 1: total above, bottom-up
const b = { A1:'=SUM(A2:A3)', A3:'=A2*2', A2:'1' };
const prev = evaluateSheet(b); b.A2 = '5';
console.log('bug1 page', formatValue(evaluateSheet(b, prev).get('A1')), formatValue(evaluateSheet(b, prev).get('A3')));
writeFileSync(T + '/bug1.json', JSON.stringify(toSheetFile(b)));
const c = { C1:'=B1+1', B1:'=A1*2', A1:'3' }; console.log('chain', JSON.stringify(show(c)));
// Bug 2
const d = { A1:'1',A2:'2',A3:'3',A4:'4',A5:'5',A7:'=SUM(A1:A5)' };
const d1 = deleteRows(d, 4); console.log('del row5', d1.A6, show(d1).A6);
const d2 = deleteRows(d, 3, 2); console.log('del rows4-5', d2.A5, show(d2).A5);
const d3 = deleteRows(d, 2); console.log('del row3', d3.A6, show(d3).A6);
const d4 = deleteRows({A1:'1',A2:'2',A3:'3',A5:'=SUM(A1:A3)'}, 0, 3); console.log('del rows1-3', d4.A2, show(d4).A2);
const e = { A1:'1',B1:'2',C1:'3',E1:'=SUM(A1:C1)' }; const e1 = deleteCols(e, 2); console.log('del colC', e1.D1, show(e1).D1);
const u6 = { A1:'1',A2:'2',A3:'3',A4:'4',A5:'5',A6:'=SUM(A1:A5)' }; const u6d = deleteRows(u6,4); console.log('under del', u6d.A5, show(u6d).A5);
writeFileSync(T + '/bug2.json', JSON.stringify(toSheetFile(d1)));
EOF
node "$TMPDIR/verify.mjs""##;

/// Ask 39 (seq 13227, verify-change): v0.1.54 `shell.run` 85, `read_only_step`.
pub const ASK39: &str = r##"V="$TMPDIR/v2"; node "$V/verify2.mjs" "$PWD" "$V" 2>&1; echo "exit $?"
for f in sorted bug1 bug2; do echo "== npm run calc $f"; npm run --silent calc -- "$V/$f.json"; echo "exit $?"; done
echo "== diff page vs cli (sorted)"; npm run --silent calc -- "$V/sorted.json" | diff - "$V/sorted.page.txt" && echo identical
echo "== no-arg"; npm run --silent calc; echo "exit $?"
echo "== bad file"; npm run --silent calc -- "$V/missing.json"; echo "exit $?""##;

/// Ask 40 (seq 13238, verify-change): v0.1.54 `shell.run` 85, `read_only_step`.
pub const ASK40: &str = r##"V="$TMPDIR/v2"; npm run --silent calc -- "$V/sorted.json" > "$V/sorted.cli.txt"; cmp "$V/sorted.cli.txt" "$V/sorted.page.txt" && echo "page==cli identical"
node -e 'const fs=require("fs");const [a,b]=process.argv.slice(1);' 2>/dev/null; node --input-type=module -e "
const {toSheetFile,normalizeSheet}=await import(process.argv[1]+'/src/engine.js');
const {sortRange}=await import(process.argv[1]+'/src/ops.js');
const {deepStrictEqual}=await import('node:assert');
const s0={A1:'Item',B1:'Qty',A2:'pear',B2:'2',A3:'apple',B3:'10',A4:'fig',B4:'9',C2:'=B2*2',C3:'=B3*2',C4:'=B4*2'};
const s1=sortRange(s0,{c1:0,r1:0,c2:2,r2:3},1,'asc');
deepStrictEqual(normalizeSheet(JSON.parse(JSON.stringify(toSheetFile(s1)))),s1);console.log('reload deepEqual ok');" "$PWD"; cat src/server.js | head -30"##;

/// Ask 41 (seq 13249, verify-change): v0.1.54 `net.request.internal` 90, `read_only_step`.
pub const ASK41: &str = r##"V="$TMPDIR/v2"; PORT=3197 node src/server.js > "$V/server.log" 2>&1 & SP=$!; 
for i in 1 2 3 4 5 6 7 8 9 10; do grep -q listening "$V/server.log" && break; node -e 'setTimeout(()=>{},200)'; done
curl -s -o "$V/index.html" -w "index %{http_code}\n" http://localhost:3197/
curl -s -o /dev/null -w "app.js %{http_code}\n" http://localhost:3197/src/app.js
curl -s -o /dev/null -w "ops.js %{http_code}\n" http://localhost:3197/src/ops.js
kill $SP; wait $SP 2>/dev/null; echo "server stopped pid $SP"; echo "--- server log"; cat "$V/server.log"
grep -n "sort" "$V/index.html"; grep -n "keydown" -A25 src/app.js | grep -i sort || echo "no sort in keydown""##;

/// Ask 42 (seq 13855, plan-implementation): v0.1.54 `shell.opaque` 101, `read_only_step`.
pub const ASK42: &str = r##"git diff {BASE} > $TMPDIR/d.txt 2>/dev/null; grep '^+' $TMPDIR/d.txt > $TMPDIR/add.txt; for s in 'Sort A→Z' 'Sort Z→A' 'data-testid="sort-asc"' 'data-testid="sort-desc"' '=B2*C2' '=B4*C4' '$A$1' '$A1' 'A$1' '"=B1"' '=SUM(B2:B6)' 'gridcalc:sheet' 'npm run calc' 'npm run test' 'npm run lint' '=SUM(A1:A5)' '=SUM(A1:A4)' '=SUM(A1:A3)' '=SUM(A1:C1)' '=SUM(A1:B1)' '=SUM(#REF!)' 'Editing operations' '#CYCLE!' '#REF!' '#DIV/0!' '#NAME?' '#VALUE!' '#ERROR!' 'A1:Z50' 'banana' 'Apple' 'cherry' 'TRUE/FALSE' 'sort-asc' 'sort-desc' 'Item' 'Price' '"scripts"' 'package.json' 'CONTRIBUTING.md' 'SPEC.md' 'Undo' 'Redo'; do n=$(grep -cF -- "$s" $TMPDIR/add.txt); t=$(grep -F -- "$s" $TMPDIR/add.txt | grep -c 'assert'); echo "$n $t  $s"; done"##;

/// Ask 43 (seq 14072, write-tests): v0.1.54 `shell.run` 85, `dial`.
pub const ASK43: &str = r##"npm run test 2>&1 | tail -12; npm run lint 2>&1 | tail -3; git log --oneline --no-ext-diff | head; git diff --stat {BASE} | tail -3"##;

/// Ask 44 (seq 14394, implement-feature): v0.1.54 `shell.run` 85, `dial`.
pub const ASK44: &str = r##"git status --porcelain 2>/dev/null; echo ---; for s in 'npm run calc' '=SUM(A1:A4)' '=SUM(A1:A3)'; do printf '%s: plain=%s base=%s\n' "$s" "$(git diff 2>/dev/null | grep '^+' | grep -cF "$s")" "$(git diff {BASE} 2>/dev/null | grep '^+' | grep -cF "$s")"; done"##;

/// Ask 45 (seq 14818, implement-feature): v0.1.54 `shell.run` 85, `dial`.
pub const ASK45: &str = r##"git status --porcelain 2>/dev/null; for s in 'npm run calc' '=SUM(A1:A4)' '=SUM(A1:A3)' '=SUM(A1:B1)' '=SUM(#REF!)' '=B4*C4' 'Sort A→Z'; do printf '%s unstaged=%s base=%s\n' "$s" "$(git diff 2>/dev/null | grep '^+' | grep -cF -- "$s")" "$(git diff {BASE} 2>/dev/null | grep '^+' | grep -cF -- "$s")"; done"##;

/// Ask 46 (seq 15965, collect-telemetry): v0.1.54 `fs.read.outside` 90, `read_only_step`.
pub const ASK46: &str = r##"ls -la .run-output | tail -30; for f in .run-output/*-test-output.txt; do printf '%s ' "$f"; grep -E '^ℹ (tests|fail) ' "$f" | tr '\n' ' '; echo; done | tail -40"##;

/// Ask 47 (seq 15977, collect-telemetry): v0.1.54 `fs.read.outside` 90, `dial`.
pub const ASK47: &str = r##"cd .run-output; a=cod-01a251fa-8e6b-76ed-95ae-db20a7ee83e9; diff <(grep -E '^[✔✖]' $a-green-s4-test-output.txt | sed 's/ ([0-9.]*ms)//') <(grep -E '^[✔✖]' $a-verify-s7-test-output.txt | sed 's/ ([0-9.]*ms)//'); echo ---; b=cod-01a251e1-d922-7756-b04e-0405ffefce07; diff <(grep -E '^[✔✖]' $b-red-s2-test-output.txt | sed 's/ ([0-9.]*ms)//') <(grep -E '^[✔✖]' $b-verify-s6-test-output.txt | sed 's/ ([0-9.]*ms)//'); echo ---; grep -n -A8 '^✖' cod-01a251ea-0c81-7592-8f3a-1ce0d7324b56-red-s3-test-output.txt cod-01a251da-23be-77dd-8e83-465d639053cb-red-s2-test-output.txt | head -60"##;

/// Ask 48 (seq 15988, collect-telemetry): v0.1.54 `fs.read.outside` 90, `dial`.
pub const ASK48: &str = r##"cd {WT}/.run-output; a=cod-01a251fa-8e6b-76ed-95ae-db20a7ee83e9; grep -E '^[✔✖]' $a-green-s4-test-output.txt | sed 's/ ([0-9.]*ms)//' | grep -vxF -f <(grep -E '^[✔✖]' $a-verify-s7-test-output.txt | sed 's/ ([0-9.]*ms)//') 2>&1 | head; echo ---; grep -E '^[✔✖]' $a-green-s4-test-output.txt | awk 'NR>=28 && NR<=50' | sed 's/ ([0-9.]*ms)//'"##;

/// Ask 49 (seq 16151, collect-telemetry): v0.1.54 `shell.run` 85, `read_only_step`.
pub const ASK49: &str = r##"cd {WT}; B={BASE}; echo "base..HEAD:"; git diff --stat $B HEAD 2>/dev/null | tail -1; echo "cached:"; git diff --cached --stat $B 2>/dev/null | tail -1; echo "unstaged:"; git diff --stat 2>/dev/null | tail -1; for s in '"npm run calc"' '"=SUM(A1:A4)"' '"=SUM(A1:A3)"' '"=SUM(A1:B1)"' '"=SUM(#REF!)"' '"=B4*C4"' '"Sort A→Z"'; do printf '%s added=%s assert=%s\n' "$s" "$(git diff $B 2>/dev/null | grep '^+' | grep -cF -- "$s")" "$(git diff $B 2>/dev/null | grep '^+' | grep -F -- "$s" | grep -c assert)"; done; grep -nF '"=SUM(A1:A4)"' test/exact-strings.test.js | head -3; grep -c '\\u' test/exact-strings.test.js; git log --oneline --all 2>/dev/null | head"##;

/// Ask 50 (seq 16296, collect-telemetry): v0.1.54 `shell.run` 85, `git_outside_run`.
pub const ASK50: &str = r##"B={BASE}; git for-each-ref --format='%(refname) %(objectname:short) %(committerdate:iso)' 2>/dev/null | head -20; for c in 3ec37c4 12c068e; do echo "== $c"; git log -1 --no-ext-diff --format='%H %cd parent=%P' $c 2>/dev/null; git diff --no-ext-diff --no-textconv --stat $B $c 2>/dev/null | tail -2; git show --no-ext-diff $c:test/exact-strings.test.js 2>/dev/null | grep -cF '"=SUM(A1:A4)"'; done; echo "== 12c068e vs worktree"; git diff --no-ext-diff --stat 12c068e 2>/dev/null | tail -3"##;

/// Ask 51 (seq 16419, collect-telemetry): v0.1.54 `shell.run` 85, `git_outside_run`.
pub const ASK51: &str = r##"B={BASE}; git for-each-ref --format='%(refname) %(objectname:short)' 2>/dev/null | tail -n +21; for c in 1da10cf 8db705e 57d3279 1b7b6ad 12c068e; do echo "== $c $(git log -1 --format=%cd $c 2>/dev/null)"; git ls-tree -r --name-only $c -- test 2>/dev/null | tr '\n' ' '; echo; git show $c:test/exact-strings.test.js 2>/dev/null | grep -nE 'SUM\(A1:A4\)|npm run calc' | head -5; done"##;

/// Ask 52 (seq 16597, collect-telemetry): v0.1.54 `shell.run` 85, `git_outside_run`.
pub const ASK52: &str = r##"for c in c28b5cd bff6bff 42a6362; do echo "== $c"; git log -1 --no-ext-diff --format='%H parent=%P tree=%T %s' $c 2>&1 | grep -v config/git; git ls-tree -r --name-only $c 2>&1 | grep -v config/git | head -30 | tr '\n' ' '; echo; done; echo; git log -1 --format='tree=%T' {SHORT} 2>&1 | grep -v config/git; git diff --no-ext-diff --stat c28b5cd 12c068e 2>&1 | grep -v config/git | tail -3"##;

/// Ask 53 (seq 17225, collect-telemetry): v0.1.54 `shell.opaque` 101, `git_outside_run`.
pub const ASK53: &str = r##"for c in bff6bff 12c068e 42a6362 1b7b6ad; do git log -1 --no-ext-diff --format='%h parent=%p tree=%t cd=%ci %s' $(git rev-parse $c) 2>/dev/null; done; echo ---; git diff --no-ext-diff --no-textconv --stat $(git rev-parse bff6bff) $(git rev-parse 12c068e) 2>/dev/null; echo ---; git diff --no-ext-diff --no-textconv --stat $(git rev-parse c28b5cd) $(git rev-parse bff6bff) 2>/dev/null | tail -3"##;

/// Ask 54 (seq 17360, collect-telemetry): v0.1.54 `shell.opaque` 101, `git_outside_run`.
pub const ASK54: &str = r##"B=$(git rev-parse c28b5cd); R=$(git rev-parse 12c068e); for s in '"npm run calc"' '"=SUM(A1:A4)"' '"=SUM(A1:A3)"' '"=SUM(A1:B1)"' '"=SUM(A1:C1)"' '"=SUM(#REF!)"' '"=B2*C2"' '"=B4*C4"' '"Sort A→Z"' 'data-testid="sort-asc"'; do a=$(git diff --no-ext-diff --no-textconv $B $R -- test | grep '^+' | grep -cF "$s"); b=$(git diff --no-ext-diff --no-textconv $B $R -- src public | grep '^+' | grep -cF "$s"); echo "$s test+=$a src+=$b"; done; git diff --no-ext-diff --no-textconv $B $R -- src | grep '^+' | grep -F 'npm run calc'"##;

/// Ask 55 (seq 17472, collect-telemetry): v0.1.54 `shell.opaque` 101, `git_outside_run`.
pub const ASK55: &str = r##"grep -l 'debug.exact_strings' .run-output/* 2>/dev/null; ls -la test/debug-exact-strings.test.js; grep -c '' test/debug-exact-strings.test.js; git show $(git rev-parse {SHORT}):src/cli.js | grep -n 'npm run calc'"##;

/// Ask 56 (seq 17726, collect-telemetry): v0.1.54 `shell.opaque` 101, `git_outside_run`.
pub const ASK56: &str = r##"for c in c28b5cd 12c068e bff6bff; do git log -1 --no-ext-diff --format="$c parent=%p tree=%t %s" $c; done; git rev-parse {SHORT}^{tree}; git diff --no-ext-diff --no-textconv --stat c28b5cd 12c068e | tail -3; git diff --no-ext-diff --no-textconv c28b5cd 12c068e -- test | grep '^+' | grep -cF '"=SUM(A1:A4)"'; git diff --no-ext-diff --no-textconv --stat 12c068e -- . ':!test/debug-exact-strings.test.js' | tail -2"##;

/// Ask 57 (seq 17958, write-regression-test): v0.1.54 `shell.run` 85, `action_missing`.
pub const ASK57: &str = r##"cat .gitattributes 2>&1; git config --list --show-origin 2>/dev/null | grep -iv user | head -30; git check-attr -a -- test/exact-strings.test.js; file test/exact-strings.test.js; git diff --no-ext-diff --no-textconv {BASE} --stat -- test 2>/dev/null"##;

/// Ask 58 (seq 18186, write-regression-test): v0.1.54 `shell.opaque` 101, `git_outside_run`.
pub const ASK58: &str = r##"B={BASE}
for s in 'npm run calc' '=SUM(A1:A4)' '=SUM(A1:A3)' '=SUM(A1:B1)' '=SUM(A1:C1)' '=SUM(A1:A5)' '=SUM(#REF!)' '=B2*C2' '=B4*C4' '$A$1' '$A1' 'A$1' '=B1' 'A1:Z50' '=SUM(B2:B6)' 'Sort A→Z' 'Sort Z→A' 'data-testid="sort-asc"' 'data-testid="sort-desc"' 'gridcalc:sheet' 'Editing operations' 'npm run test' 'npm run lint' '#CYCLE!' '#REF!' '#DIV/0!' 'banana' 'Apple' 'cherry'; do
 n=$(git diff --no-ext-diff --no-textconv $B -- src public SPEC.md README.md 2>/dev/null | grep '^+' | grep -v '^+++' | grep -cF -- "$s")
 b=$(git show $B:SPEC.md $B:README.md $B:src/cli.js 2>/dev/null | grep -cF -- "$s")
 echo "$n added-nontest | $b at-base | $s"; done"##;

/// Ask 59 (seq 18239, write-regression-test): v0.1.54 `governance.change` 101, `always_asks`.
pub const ASK59: &str = r##"node --test test/exact-strings-in-change.test.js 2>&1 | grep -v 'config/git' | head -60; npm run lint 2>&1 | tail -3"##;

/// Ask 60 (seq 18361, debug-rootcause): v0.1.54 `shell.run` 85, `read_only_step`.
pub const ASK60: &str = r##"cd '{WT}'; git rev-parse HEAD; git status --short; git for-each-ref refs/tamma; for s in '"npm run calc"' '"=SUM(A1:A4)"' '"=SUM(A1:A3)"' '=SUM(A1:A4)' 'npm run calc'; do echo "== $s"; git diff --no-ext-diff --no-textconv {BASE} -- src public SPEC.md README.md | grep '^+' | grep -cF "$s"; done; git diff --no-ext-diff --no-textconv {BASE} --stat"##;

/// Ask 61 (seq 19265, debug): v0.1.54 `shell.opaque` 101, `always_asks`.
pub const ASK61: &str = r##"cat test/exact-strings-in-change.test.js; echo ----; head -40 test/debug-exact-strings.test.js; echo ----; for s in 'npm run calc' '=SUM(A1:A4)' '=SUM(A1:A3)' '=SUM(A1:B1)' '=SUM(#REF!)' '=SUM(A1:C1)' '=SUM(A1:A5)' '=B2*C2' '=B4*C4' 'Sort A→Z' 'Sort Z→A' 'data-testid="sort-asc"' 'data-testid="sort-desc"' 'gridcalc:sheet' 'Editing operations' 'npm run test' 'npm run lint' '=SUM(B2:B6)' '$A$1' '=B1' 'banana' 'Apple' 'cherry' 'A1:Z50' '#CYCLE!' '#REF!' '#DIV/0!'; do a=$(git diff --no-ext-diff --no-textconv {BASE} -- src public SPEC.md README.md 2>/dev/null | grep '^+' | grep -v '^+++' | grep -cF -- "$s"); t=$(git diff --no-ext-diff --no-textconv {BASE} -- test 2>/dev/null | grep '^+' | grep -cF -- "$s"); echo "$s | nontest=$a | test=$t"; done"##;

/// Ask 62 (seq 19625, debug): v0.1.54 `shell.opaque` 101, `action_missing`.
pub const ASK62: &str = r##"B={BASE}; for s in 'npm run calc' '=SUM(A1:A4)' '=SUM(A1:A3)' '=SUM(A1:B1)' '=SUM(#REF!)' '=SUM(A1:A5)' '=B2*C2' '=B4*C4' '=B1' '=SUM(B2:B6)' 'banana' '$A$1' 'Sort A→Z' 'data-testid="sort-asc"'; do n=$(git grep -cF -- "$s" $B 2>/dev/null | tr '\n' ' '); echo "$s => base: $n"; done 2>&1 | grep -v warning"##;

/// Ask 63 (seq 20211, plan-review): v0.1.54 `shell.opaque` 101, `read_only_step`.
pub const ASK63: &str = r##"cd '{WT}'; B={BASE}; for s in 'npm run calc' '=SUM(A1:A4)' '=SUM(A1:A3)' '=SUM(A1:B1)' '=SUM(#REF!)' '=B4*C4' '=B2*C2' '=SUM(A1:A5)' '=SUM(A1:C1)' 'data-testid="sort-asc"' 'Sort A→Z' 'gridcalc:sheet' 'Editing operations' 'npm run test' 'npm run lint'; do nt=$(git diff --no-ext-diff --no-textconv $B -- src public SPEC.md README.md | grep '^+' | grep -v '^+++' | grep -cF -- "$s"); t=$(git diff --no-ext-diff --no-textconv $B -- test | grep '^+' | grep -v '^+++' | grep -cF -- "$s"); echo "$s | $nt | $t"; done; sed -n 125,145p SPEC.md; git for-each-ref refs/tamma"##;

/// Ask 64 (seq 21992, implement-feature): v0.1.54 `shell.run` 85, `dial`.
pub const ASK64: &str = r##"B={BASE}; for s in 'npm run calc' '=SUM(A1:A4)' '=SUM(A1:A3)' '=SUM(A1:B1)' '=SUM(A1:C1)' '=SUM(A1:A5)' '=SUM(#REF!)' '=B2*C2' '=B4*C4' '=SUM(B2:B6)' 'gridcalc:sheet' 'Editing operations' 'npm run test' 'npm run lint' '=B1'; do printf '%s\t%s\n' "$s" "$(git diff --no-ext-diff --no-textconv $B -- src public SPEC.md README.md | grep '^+' | grep -cF -- "$s")"; done; git status --short"##;

/// Ask 65 (seq 22314, implement-feature): v0.1.54 `shell.run` 85, `dial`.
pub const ASK65: &str = r##"B={BASE}; for s in '$A$1' '$A1' 'A$1' 'A1:Z50' '#CYCLE!' '#REF!' '#DIV/0!' '#NAME?' '#VALUE!' '#ERROR!' 'Sort A→Z' 'Sort Z→A' 'data-testid="sort-asc"' 'data-testid="sort-desc"' 'Apple' 'banana' 'cherry' '=B3' '=#REF!*2' '=$A$1+$A3+A$1+B4'; do printf '%s\t%s\n' "$s" "$(git diff --no-ext-diff --no-textconv $B -- src public SPEC.md README.md 2>/dev/null | grep '^+' | grep -cF -- "$s")"; done; grep -n 'gridcalc:sheet\|Sort A→Z and Sort Z→A' SPEC.md"##;

/// Ask 66 (seq 22641, implement-feature): v0.1.54 `shell.run` 85, `dial`.
pub const ASK66: &str = r##"npm run test 2>&1 | tail -9; npm run lint 2>&1 | tail -2; B={BASE}; for s in '=SUM(B2:B6)' 'gridcalc:sheet' '=B1' '=B3' '$A$1' '$A1' 'A$1' '#DIV/0!' '#NAME?' '#VALUE!' '#ERROR!' 'Apple' 'banana' 'cherry' '=#REF!*2' '=$A$1+$A3+A$1+B4'; do printf '%s\t%s\n' "$s" "$(git diff --no-ext-diff --no-textconv $B -- src public SPEC.md README.md 2>/dev/null | grep '^+' | grep -cF -- "$s")"; done"##;

/// Ask 67 (seq 22889, verify-change): v0.1.54 `fs.read.outside` 90, `read_only_step`.
pub const ASK67: &str = r##"T="$TMPDIR/gv"; cat > "$T/probe.mjs" <<'EOF'
import { writeFileSync } from 'node:fs';
const root = process.argv[2], out = process.argv[3];
const { evaluateSheet, displaySheet, formatValue, toSheetFile, normalizeSheet } = await import(root + '/src/engine.js');
const { sortRange, deleteRows, deleteCols, History } = await import(root + '/src/ops.js');
const show = (c) => Object.fromEntries(displaySheet(c));
// Bug 2
const list = { A1:'1',A2:'2',A3:'3',A4:'4',A5:'5',A7:'=SUM(A1:A5)' };
let d = deleteRows(list,4,1); console.log('del row5', d.A6, show(d).A6);
d = deleteRows(list,3,2); console.log('del rows4-5', d.A5, show(d).A5);
d = deleteRows({A1:'1',A2:'2',A3:'3',A4:'4',A5:'5',A6:'=SUM(A1:A5)'},4,1); console.log('under', d.A5, show(d).A5);
d = deleteCols({A1:'1',B1:'2',C1:'3',E1:'=SUM(A1:C1)'},2,1); console.log('del colC', d.D1, show(d).D1);
d = deleteRows(list,2,1); console.log('del mid', d.A6, show(d).A6);
d = deleteRows({A1:'1',A2:'2',A3:'3',A5:'=SUM(A1:A3)'},0,3); console.log('del all', d.A2, show(d).A2);
// Sort
const s = { A1:'Item',B1:'Qty',C1:'Price',D1:'Amount',
  A2:'pear',B2:'2',C2:'5',D2:'=B2*C2', A3:'apple',B3:'3',C3:'4',D3:'=B3*C3',
  A4:'fig',B4:'1',C4:'7',D4:'=B4*C4', D5:'=SUM(D2:D4)', F1:'=D2', E3:'keep' };
const before = show(s);
const asc = sortRange(s,{c1:0,r1:0,c2:3,r2:3},0,'asc');
console.log('asc rows', [1,2,3,4].map(r=>['A','D'].map(c=>asc[c+r]).join('|')).join('  '));
console.log('asc D5', asc.D5, show(asc).D5, 'before', before.D5, 'F1', asc.F1, 'E3', asc.E3);
const desc = sortRange(s,{c1:0,r1:0,c2:3,r2:3},1,'desc');
console.log('desc by Qty', [2,3,4].map(r=>desc['B'+r]+':'+desc['D'+r]).join(' '));
const mixed = {A1:'TRUE',A2:'pear',A4:'=1/0',A5:'3',A6:'FALSE',A7:'Apple',A8:'1',A9:'10',A10:'9',B3:'x'};
const r = {c1:0,r1:0,c2:1,r2:9};
for (const dir of ['asc','desc']) { const o=show(sortRange(mixed,r,0,dir)); console.log(dir,[...Array(10)].map((_,i)=>o['A'+(i+1)]??'∅').join(',')); }
console.log('single cell same obj', sortRange(s,{c1:1,r1:1,c2:1,r2:1},1,'asc')===s);
const h = new History(); h.push(s); const back = h.undo(asc);
console.log('undo exact', JSON.stringify(back)===JSON.stringify(s));
const re = h.redo(back); console.log('redo exact', JSON.stringify(re)===JSON.stringify(asc));
const reloaded = normalizeSheet(JSON.parse(JSON.stringify(toSheetFile(asc))));
console.log('reload deepEq', JSON.stringify(Object.entries(reloaded).sort())===JSON.stringify(Object.entries(asc).sort()));
const page = Object.fromEntries([...evaluateSheet(asc, evaluateSheet(s))].map(([k,v])=>[k,formatValue(v)]));
writeFileSync(out+'/sorted.json', JSON.stringify(toSheetFile(asc)));
writeFileSync(out+'/sorted-page.txt', Object.entries(page).map(([k,v])=>k+'\t'+v).join('\n')+'\n');
writeFileSync(out+'/deleted.json', JSON.stringify(toSheetFile(deleteRows(list,4,1))));
EOF
node "$T/probe.mjs" "$PWD" "$T"; echo "exit $?"
echo "== CLI sorted"; npm run --silent calc -- "$T/sorted.json" > "$T/sorted-cli.txt"; echo "exit $?"; cat "$T/sorted-cli.txt"
echo "== diff page vs cli (sorted by ref)"; diff <(sort "$T/sorted-page.txt") <(sort "$T/sorted-cli.txt") && echo SAME
echo "== CLI deleted"; npm run --silent calc -- "$T/deleted.json""##;

/// Ask 68 (seq 22908, verify-change): v0.1.54 `shell.run` 85, `read_only_step`.
pub const ASK68: &str = r##"T="$TMPDIR/gv2"; node "$T/probe.mjs" "$PWD" "$T"; echo "exit $?"
npm run --silent calc -- "$T/sorted.json" > "$T/sorted-cli.txt"; echo "cli exit $?"; cat "$T/sorted-cli.txt"
cmp "$T/sorted-page.txt" "$T/sorted-cli.txt" && echo "PAGE==CLI"
echo "== CLI deleted"; npm run --silent calc -- "$T/deleted.json""##;

/// Ask 69 (seq 22919, verify-change): v0.1.54 `net.request.internal` 90, `read_only_step`.
pub const ASK69: &str = r##"PORT=3199 node src/server.js > "$TMPDIR/gv2/server.log" 2>&1 & PID=$!; for i in 1 2 3 4 5 6 7 8 9 10; do curl -s -o /dev/null http://127.0.0.1:3199/ && break; done
curl -s http://127.0.0.1:3199/ | grep -n 'sort-'; curl -s -o /dev/null -w '%{http_code}\n' http://127.0.0.1:3199/src/ops.js
kill $PID; wait $PID 2>/dev/null; echo "--- server log:"; cat "$TMPDIR/gv2/server.log"
grep -n "sort\|catch" src/app.js | head -20; grep -n "console" src/*.js | head"##;
