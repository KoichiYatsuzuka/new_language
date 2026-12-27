"""target_ir.py — 別の OS・CPU 向けの生成 IR が、相手の機械の arrow が作る IR と同じかを確かめる（full_compile_plan.md 8-2）。

    python scripts/platforms/target_ir.py dump --bin <arrow のフォルダ> --out <フォルダ> [--target linux-aarch64] [--only <正規表現>]
    python scripts/platforms/target_ir.py compare <フォルダ> <フォルダ>

- dump: gate/ の `.ar` の全部（`_error` を除く）を一時フォルダに写し、`--compile` の IR だけを書く（`AR_DUMP_LL`・clang は呼ばない）。
  `--target` は作る側の機械で使う（`arrow --compile` にそのまま渡す）。相手の機械では付けない。
- compare: 両方にある IR をバイト単位で比べる。片方にしか無いもの（その機械に外部言語の道具が無いなど）は数えて示す。違いが 1 つでも
  あるか、比べたものが無ければ exit 1。
- vm.py の仮想マシンの中では platform_gate.py の隣で走らせる。Python 3.8 以降の標準ライブラリだけを使う。
"""
import argparse
import os
import re
import sys
import tempfile

import platform_gate as gate


def dump(a):
    exe = os.path.join(os.path.abspath(os.path.expanduser(a.bin)), "arrow" + (".exe" if gate.WINDOWS else ""))
    out = os.path.abspath(a.out)
    if os.path.exists(out) and os.listdir(out):
        raise SystemExit(f"{out} is not empty")
    os.makedirs(out, exist_ok=True)
    env = {k: v for k, v in os.environ.items() if not k.startswith("AR_")}
    env["AR_DUMP_LL_ONLY"] = "1"
    target = ["--target", a.target] if a.target else []
    with tempfile.TemporaryDirectory(prefix="ar_target_ir_") as work, tempfile.TemporaryDirectory(prefix="ar_target_ir_log_") as logs:
        gate.copy_gate(os.path.join(work, "gate"))
        # 開発機の設定（この PC の `"os"` など）は使わない: どの機械でも同じ設定で比べる
        gate.write_config(work)
        files = []
        for base, dirs, names in os.walk(os.path.join(work, "gate")):
            dirs.sort()
            rel = os.path.relpath(base, work).replace(os.sep, "/")
            files += [f"{rel}/{n}" for n in sorted(names) if n.endswith(".ar") and not n.endswith("_error.ar")]
        files = [f for f in files if not a.only or re.search(a.only, f)]

        def one(rel):
            key = rel.replace("/", "__")
            ll = os.path.join(out, key + ".ll")
            r = gate.run([exe, "--compile", rel, *target], work, os.path.join(logs, key), env=dict(env, AR_DUMP_LL=ll), timeout=a.timeout)
            if os.path.exists(ll):
                os.remove(ll + ".cb.tsv")  # 隣に書かれるコールバックの数の表は比べない
                return None
            text = (gate.read(r.out) + gate.read(r.err)).strip()
            return f"{rel}: exit {r.exit}: {gate.one_line(text, 160)}"

        missed = [m for m in gate.parallel(files, a.jobs, one) if m]
    with open(os.path.join(out, "no_ir.txt"), "w", encoding="utf-8", newline="\n") as f:
        f.writelines(m + "\n" for m in missed)
    print(f"TARGET-IR: {len(files) - len(missed)} of {len(files)} module(s) dumped (the rest: no_ir.txt)")
    return 0 if len(missed) < len(files) else 1


def compare(a):
    names = [{n for n in os.listdir(d) if n.endswith(".ll")} for d in (a.a, a.b)]
    both = sorted(names[0] & names[1])
    for d, only in ((a.a, names[0] - names[1]), (a.b, names[1] - names[0])):
        for n in sorted(only):
            print(f"ONLY in {d}: {n}")
    differ = 0
    for n in both:
        x, y = (open(os.path.join(d, n), "rb").read() for d in (a.a, a.b))
        if x == y:
            continue
        differ += 1
        if differ <= a.show:
            lx, ly = x.split(b"\n"), y.split(b"\n")
            at = next((i for i, (p, q) in enumerate(zip(lx, ly)) if p != q), min(len(lx), len(ly)))
            print(f"DIFF {n} (line {at + 1})")
            for side in (lx, ly):
                print("  " + (side[at][:200].decode("utf-8", "replace") if at < len(side) else "<end>"))
    print(f"TARGET-IR: {len(both) - differ} of {len(both)} module(s) are the same (only on one side: {len(names[0] ^ names[1])})")
    return 1 if differ or not both else 0


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = ap.add_subparsers(dest="action", required=True)
    d = sub.add_parser("dump")
    d.add_argument("--bin", required=True)
    d.add_argument("--out", required=True)
    d.add_argument("--target", default="")
    d.add_argument("--only", default="")
    d.add_argument("--jobs", type=int, default=max(1, os.cpu_count() or 2))
    d.add_argument("--timeout", type=int, default=120)
    c = sub.add_parser("compare")
    c.add_argument("a")
    c.add_argument("b")
    c.add_argument("--show", type=int, default=10)
    a = ap.parse_args()
    return dump(a) if a.action == "dump" else compare(a)


if __name__ == "__main__":
    sys.exit(main())
