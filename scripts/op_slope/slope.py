"""Unit cost of one VM instruction, from the slope of loop time over the number of statements (call_speed_plan.md 4-1).

usage: python slope.py <ghz> <reps> <work_dir> <name=exe> [<name=exe> ...] [python]

For each kind of statement, a `while` loop holds k copies of it (k = 0, 4, 16, 32); the slope of the time per iteration
over k is the cost of one statement (each is two VM instructions, see STMTS). `mixed` interleaves the four kinds in a fixed
order (a longer sequence of dispatch targets: a gap against the uniform rows would point at branch prediction).
The executables run alternately, `reps` times; the cell is the median. The last argument `python` adds CPython
(the same statements; its unit is one bytecode pair as well, except that `acc += 1.0` / `y = i + 1` allocate a float /
an int there).
⚠ Cycles are ns x <ghz> (scripts/op_slope/ghz.rs, a chain of dependent adds), not counted by the CPU.
"""
import os
import statistics
import subprocess
import sys

ghz = float(sys.argv[1])
reps = int(sys.argv[2])
work = sys.argv[3]
impls = []
for a in sys.argv[4:]:
    if a == "python":
        impls.append(("cpython", None))
    else:
        name, exe = a.split("=", 1)
        impls.append((name, exe))
os.makedirs(work, exist_ok=True)

# statement -> what it compiles to in the VM (check with AR_VM_DUMP=1 after changing the compiler)
STMTS = {
    "load_pop": "x",  # LOAD_LOCAL; POP
    "load_store": "y = x",  # LOAD_LOCAL; STORE_LOCAL
    "fadd_store": "acc += 1.0",  # FBIN_LC; STORE_LOCAL
    "iadd_store": "y = i + 1",  # IBIN_LC; STORE_LOCAL
}
ORDER = ["load_pop", "fadd_store", "load_store", "iadd_store", "load_store", "load_pop", "iadd_store", "fadd_store"]
KS = [0, 4, 16, 32]
N = 2_000_000


def body(kind, k):
    if kind == "mixed":
        return [STMTS[ORDER[(j * 3 + j // 8) % len(ORDER)]] for j in range(k)]
    return [STMTS[kind]] * k


def arrow_src(lines):
    inner = "".join("        " + l + "\n" for l in lines)
    return (
        "import[py] time\n"
        "fn f(let n: int) -> float:\n"
        "    mut acc = 0.0\n"
        "    mut i = 0\n"
        "    mut y = 0\n"
        "    let x = 3\n"
        "    while i < n:\n" + inner +
        "        i += 1\n"
        "    return acc + float(y)\n"
        "let t = time.perf_counter()\n"
        f"let r = f({N})\n"
        f"print((time.perf_counter() - t) * 1000000000.0 / {N}.0)\n"
    )


def py_src(lines):
    inner = "".join("        " + l + "\n" for l in lines)
    return (
        "import time\n"
        "def f(n):\n"
        "    acc = 0.0\n"
        "    i = 0\n"
        "    y = 0\n"
        "    x = 3\n"
        "    while i < n:\n" + inner +
        "        i += 1\n"
        "    return acc + y\n"
        "t = time.perf_counter()\n"
        f"r = f({N})\n"
        f"print((time.perf_counter() - t) * 1e9 / {N})\n"
    )


def run(cmd):
    out = subprocess.run(cmd, capture_output=True, text=True, check=True, timeout=600).stdout.strip().splitlines()
    return float(out[-1])


kinds = list(STMTS) + ["mixed"]
for kind in kinds:
    for k in KS:
        lines = body(kind, k)
        open(os.path.join(work, f"{kind}_{k}.ar"), "w", encoding="utf-8").write(arrow_src(lines))
        open(os.path.join(work, f"{kind}_{k}.py"), "w", encoding="utf-8").write(py_src(lines))
res = {}
for r in range(reps):
    for kind in kinds:
        for k in KS:
            for name, exe in impls:
                if exe is None:
                    cmd = [sys.executable, os.path.join(work, f"{kind}_{k}.py")]
                else:
                    cmd = [exe, os.path.join(work, f"{kind}_{k}.ar")]
                res.setdefault((name, kind, k), []).append(run(cmd))
    print(f"round {r + 1}/{reps} done", flush=True)


def slope(xs, ys):
    mx, my = statistics.mean(xs), statistics.mean(ys)
    return sum((x - mx) * (y - my) for x, y in zip(xs, ys)) / sum((x - mx) ** 2 for x in xs)


print(f"\nGHz={ghz}  N={N}  reps={reps}  (ns per loop iteration, median; slope = ns per statement)")
print(f"{'kind':<12}{'impl':<10}" + "".join(f"{'k=' + str(k):>9}" for k in KS) + f"{'ns/stmt':>10}{'cyc/stmt':>10}")
for kind in kinds:
    for name, _ in impls:
        med = [statistics.median(res[(name, kind, k)]) for k in KS]
        s = slope(KS, med)
        print(f"{kind:<12}{name:<10}" + "".join(f"{m:9.1f}" for m in med) + f"{s:10.2f}{s * ghz:10.1f}")
print("OP-SLOPE-DONE")
