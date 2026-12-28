"""cli_errors.py — ファイルを作るコマンド（`--compile`・`--standalone` など）が、だめな引数と足りない部品を断るかを確かめる（full_compile_plan.md 8-9）。

    python scripts/platforms/cli_errors.py --bin target/release

- 一覧は gate/cli/build_errors.txt（形はその先頭）。`arrow` だけを写した一時フォルダで 1 つずつ走らせる: 終了コードが 1 で、エラーの文が
  標準エラー出力にあり、標準出力が空で、ファイルが増えても変わってもいないこと。
- 「毎回」のゲート（scripts/gates_every_time.ps1）と platform_gate.py（`--parts cli`・Linux と macOS でも）が使う。Python 3.8 以降の標準ライブラリだけを使う。
- 最後の行は `CLI-ERRORS: a/b`。落ちたものがあれば exit 1。
"""
import argparse
import os
import platform
import shutil
import subprocess
import sys
import tempfile

REPO = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
CASES = os.path.join(REPO, "gate", "cli", "build_errors.txt")
EXE = "arrow.exe" if os.name == "nt" else "arrow"
HELLO = "hello.ar"


def other_target():
    """この機械ではない相手の名前"""
    here_is_riscv = sys.platform == "linux" and platform.machine() == "riscv64"
    return "linux-aarch64" if here_is_riscv else "linux-riscv64"


def cases():
    """[(arrow の引数, [表示に入る文])]"""
    found = []
    with open(CASES, encoding="utf-8") as f:
        for number, line in enumerate(f, 1):
            line = line.strip().replace("{other}", other_target())
            if not line or line.startswith("#"):
                continue
            args, arrow, texts = line.partition(" => ")
            if not arrow or not texts:
                raise SystemExit(f"{CASES}:{number}: expected `<arguments> => <text>`")
            found.append((args, [t.strip() for t in texts.split(" | ")]))
    return found


def files_under(folder):
    """{フォルダの中のパス: 中身の大きさと時刻}（フォルダは None）"""
    found = {}
    for base, dirs, files in os.walk(folder):
        for d in dirs:
            found[os.path.relpath(os.path.join(base, d), folder)] = None
        for f in files:
            path = os.path.join(base, f)
            state = os.stat(path)
            found[os.path.relpath(path, folder)] = (state.st_size, state.st_mtime_ns)
    return found


def check(folder, args, texts):
    """1 つ走らせて、だめな理由の一覧を返す"""
    before = files_under(folder)
    command = [os.path.join(folder, EXE), *args.split()]
    r = subprocess.run(command, cwd=folder, stdin=subprocess.DEVNULL, capture_output=True, timeout=60)
    out, err = r.stdout.decode("utf-8", "replace"), r.stderr.decode("utf-8", "replace")
    why = []
    if r.returncode != 1:
        why.append(f"exit {r.returncode}, expected 1")
    why += [f"the error does not say `{t}`: {err.strip()[:300]}" for t in texts if t not in err]
    if out:
        why.append(f"stdout is not empty: {out.strip()[:200]}")
    after = files_under(folder)
    changed = sorted(p for p in before.keys() | after.keys() if before.get(p, "none") != after.get(p, "none"))
    if changed:
        why.append(f"files were written or changed: {', '.join(changed)}")
    return why


def run_cases(arrow):
    """`arrow` で全部を走らせる。[(引数, だめな理由の一覧)]"""
    with tempfile.TemporaryDirectory(prefix="arrow_cli_errors_") as folder:
        shutil.copyfile(arrow, os.path.join(folder, EXE))
        os.chmod(os.path.join(folder, EXE), 0o755)
        with open(os.path.join(folder, HELLO), "w", encoding="utf-8") as f:
            f.write('print("hello")\n')
        return [(args, check(folder, args, texts)) for args, texts in cases()]


def main():
    ap = argparse.ArgumentParser(formatter_class=argparse.RawDescriptionHelpFormatter, description=__doc__)
    ap.add_argument("--bin", required=True, help="arrow のあるフォルダ")
    a = ap.parse_args()
    results = run_cases(os.path.join(os.path.abspath(os.path.expanduser(a.bin)), EXE))
    bad = [(args, why) for args, why in results if why]
    for args, why in bad:
        print(f"FAIL  arrow {args}")
        for w in why:
            print(f"      {w}")
    print(f"CLI-ERRORS: {len(results) - len(bad)}/{len(results)}")
    return 1 if bad or not results else 0


if __name__ == "__main__":
    sys.exit(main())
