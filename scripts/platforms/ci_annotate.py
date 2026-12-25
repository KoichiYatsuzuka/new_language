"""CI（.github/workflows/platforms.yml）の結果を、GitHub の注釈（annotation）に出す（full_compile_plan.md 7-8）。

GitHub Actions のログと成果物は、公開のリポジトリでもサインインしないと読めない。注釈は公開の API
（`check-runs/<ジョブ>/annotations`）で読めるので、落ちたものを読むのに要るものだけを注釈にする。
使い方: python -X utf8 scripts/platforms/ci_annotate.py <ビルドのログ> <試験のログ> <report_*.txt のフォルダ>
（リポジトリの根で走らせる。標準出力が GitHub への命令になる）

- 試験まで進まなかったとき: ビルドのログの、エラーの所と末尾。
- 試験が走ったとき: 試験のログの末尾（件数）と、report_<部分>.txt の FAIL の行と理由。
"""
import glob
import os
import re
import sys

# GitHub の上限: 1 つの注釈は 64 KB、1 つの手順で種類ごとに 10 個。日本語は 1 文字 3 バイト
CHUNK = 20000
MAX_CHUNKS = 9


def read(path):
    try:
        with open(path, encoding="utf-8", errors="replace") as f:
            return re.sub(r"\x1b\[[0-9;]*m", "", f.read())
    except FileNotFoundError:
        return ""


def emit(kind, title, text):
    text = text.replace("%", "%25").replace("\r", "").replace("\n", "%0A")
    print(f"::{kind} title={title}::{text}")


def build_errors(log):
    """`error` で始まる行から 25 行ずつと、末尾の 60 行。"""
    lines = log.split("\n")
    keep = set(range(max(0, len(lines) - 60), len(lines)))
    for i, line in enumerate(lines):
        if re.match(r"\s*error(\[E\d+\])?:", line):
            keep.update(range(i, min(i + 25, len(lines))))
    return "\n".join(lines[i][:1500] for i in sorted(keep))


def failures(folder):
    out = []
    for path in sorted(glob.glob(os.path.join(folder, "report_*.txt"))):
        keep = False
        for line in read(path).split("\n"):
            if not line.startswith("    "):
                keep = line.startswith("FAIL")
            if keep and line:
                out.append((os.path.basename(path)[7:-4] + " " if not line.startswith("    ") else "") + line)
    return "\n".join(out)


def main():
    build, gate, folder = sys.argv[1:4]
    gate_log = read(gate)
    if not gate_log:
        emit("error", "build", build_errors(read(build))[:CHUNK * 2] or "no build log")
        return
    emit("notice", "result", "\n".join(gate_log.strip().split("\n")[-25:])[:CHUNK])
    text = failures(folder)
    chunks = [text[i:i + CHUNK] for i in range(0, len(text), CHUNK)]
    for i, c in enumerate(chunks[:MAX_CHUNKS]):
        emit("error", f"failures {i + 1} of {len(chunks)}", c)
    if len(chunks) > MAX_CHUNKS:
        emit("notice", "truncated", f"{len(chunks) - MAX_CHUNKS} more part(s) are only in the artifact")


if __name__ == "__main__":
    main()
