# Scratch only: two 4 s stalls of the test's own inside the timed append window (batches 50 and
# 150). The canary keeps finishing, so the gate must fail them as a storm, 0 excused.
p = "crates/tamma-store/tests/perf_gates.rs"
s = open(p, encoding="utf-8").read()
old = "        store.append(batch(b)).unwrap();\n        latencies.push(t.elapsed());"
assert s.count(old) == 1
new = "        store.append(batch(b)).unwrap();\n        if b == 50 || b == 150 {\n            std::thread::sleep(Duration::from_secs(4));\n        }\n        latencies.push(t.elapsed());"
open(p, "w", encoding="utf-8").write(s.replace(old, new))
