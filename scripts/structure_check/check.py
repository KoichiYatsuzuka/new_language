"""structure_check.ps1 の本体: ソースの大きさ・重複・ディレクトリ間の結合を数え、上限と照らす（structure_plan.md 1-2）。

数えるもの（上限を超えたものは exceptions.json に「上限と理由」が要る。例外の値が上限より増えたら失敗）:
  file   … 1 ファイルの行数（src/・crates/*/src・vscode-extension/src の .rs / .ts。テストを含む）       上限 1000
  fn     … 1 関数の行数（.rs。`fn` の行から閉じ括弧まで。テストを含む）                                 上限 200
  type   … 型の定義と、テストでない全部の `impl` の行数の合計（.rs。`impl Trait for T` は T に数える）   上限 500
  dup    … 8 行以上続けて同じ行（ファイルごとの行数。空行・コメント・括弧だけの行は除き、文字列の中身は見ない）  上限 0
  cycle  … ディレクトリ（src/ の直下の名前）の間の参照が作る循環。例外の辺を除いて循環が無いこと
  refs   … ほかのディレクトリ（src/X/ があるもの）への参照の総数（dirs）と、src/interpreter/ の中のディレクトリの間の参照の
           総数（interpreter）。1 ファイルだけの共有のモジュール（ast・token.rs …）への参照は上限に入れず、数だけ出す

⚠ 構文解析器ではなく、文字列とコメントを空白にした字面を見る。マクロが作るコードと、`pub use` を通した間接の参照は見えない。
"""
import collections
import glob
import json
import os
import re
import sys

# ディレクトリに分けてあるが、どこからでも参照する共有のモジュール（1 ファイルだったときと同じ数え方をする）
SHARED = {"ast"}
LIMITS = {"file": 1000, "fn": 200, "type": 500, "dup": 0}
DUP_WINDOW = 8       # 続けて同じ行の数
DUP_MIN_CHARS = 120  # 窓の中の英数字の数（短い行だけの並びは数えない）
HERE = os.path.dirname(os.path.abspath(__file__))
EXC_PATH = os.path.join(HERE, "exceptions.json")

RAW_STR = re.compile(r'b?r(#*)"')
CHAR_LIT = re.compile(r"'(\\u\{[^}]*\}|\\x..|\\.|[^\\'\n])'")


def blank(s):
    """文字列・文字・コメントの中身を空白にする（改行と長さは保つ）。"""
    out, i, n = [], 0, len(s)

    def put(j):
        out.append(re.sub(r"[^\n]", " ", s[i:j]))
        return j

    while i < n:
        c = s[i]
        if c == "/" and s.startswith("//", i):
            j = s.find("\n", i)
            i = put(n if j < 0 else j)
        elif c == "/" and s.startswith("/*", i):
            depth, j = 1, i + 2
            while j < n and depth:
                if s.startswith("/*", j):
                    depth, j = depth + 1, j + 2
                elif s.startswith("*/", j):
                    depth, j = depth - 1, j + 2
                else:
                    j += 1
            i = put(j)
        elif c in "rb" and not (i and (s[i - 1].isalnum() or s[i - 1] == "_")) and RAW_STR.match(s, i):
            m = RAW_STR.match(s, i)
            end = '"' + m.group(1)
            j = s.find(end, m.end())
            i = put(n if j < 0 else j + len(end))
        elif c == '"':
            j = i + 1
            while j < n and s[j] != '"':
                j += 2 if s[j] == "\\" else 1
            i = put(min(j + 1, n))
        elif c == "'" and CHAR_LIT.match(s, i):
            i = put(CHAR_LIT.match(s, i).end())
        else:
            out.append(c)
            i += 1
    return "".join(out)


BRACE = re.compile(r"[{}]")


def close(s, start):
    """`start` の `{` に対応する `}` の位置。"""
    depth = 0
    for m in BRACE.finditer(s, start):
        depth += 1 if m.group() == "{" else -1
        if depth == 0:
            return m.start()
    raise SystemExit("brace mismatch (check.py の字句の処理の不具合)")


def is_test(p):
    return bool(re.search(r"(^|/)(tests|\w+_tests)(/|\.rs$)|/tests\.rs$", p))


def strip_test_mods(s):
    """`#[cfg(test)] mod x { … }` を空白にする。"""
    for m in reversed(list(re.finditer(r"#\[cfg\(test\)\]\s*(?:pub(?:\([^)]*\))? )?mod \w+\s*\{", s))):
        e = close(s, m.end() - 1) + 1
        s = s[: m.start()] + re.sub(r"[^\n]", " ", s[m.start():e]) + s[e:]
    return s


def load():
    src = {}
    for pat in ("src/**/*.rs", "crates/*/src/**/*.rs"):
        for p in glob.glob(pat, recursive=True):
            with open(p, encoding="utf-8-sig") as f:
                raw = f.read()
            src[p.replace(os.sep, "/")] = (raw.count("\n"), blank(raw))
    ts = {}
    for p in glob.glob("vscode-extension/src/**/*.ts", recursive=True):
        with open(p, encoding="utf-8-sig") as f:
            ts[p.replace(os.sep, "/")] = f.read().count("\n")
    return src, ts


def span(s, a, b):
    return s.count("\n", a, b) + 1


SIG_END = re.compile(r"[;{]")


def functions(path, s):
    out = collections.Counter()
    for m in re.finditer(r"\bfn\s+(\w+)", s):
        a = SIG_END.search(s, m.end())
        while a and a.group() == ";" and s.count("[", m.end(), a.start()) > s.count("]", m.end(), a.start()):
            a = SIG_END.search(s, a.end())  # シグネチャの中の `[T; N]`
        if a and a.group() == "{":
            key = f"{path}::{m.group(1)}"
            out[key] = max(out[key], span(s, m.start(), close(s, a.start())))
    return out


def impl_target(head):
    """`impl` の見出しから、対象の型の名前（`Trait for T` は T）。"""
    if " for " in head and not re.match(r"\s*for<", head):
        head = head.split(" for ")[-1]
    else:
        h, depth = head.lstrip(), 0
        if h.startswith("<"):
            for i, c in enumerate(h):
                depth += (c == "<") - (c == ">" and h[i - 1] != "-")
                if depth == 0:
                    h = h[i + 1:]
                    break
        head = h
    m = re.match(r"\s*&?\s*(?:'\w+\s+)?(?:mut\s+|dyn\s+)?(?:\w+::)*(\w+)", head)
    return m and m.group(1)


def types(src):
    total = collections.Counter()
    for p, (_, s) in src.items():
        if is_test(p) or not p.startswith("src/"):
            continue
        s = strip_test_mods(s)
        for m in re.finditer(r"^[ \t]*(?:unsafe )?impl\b([^{;]*)\{", s, re.M):
            t = impl_target(m.group(1))
            if t:
                total[t] += span(s, m.start(), close(s, m.end() - 1))
        for m in re.finditer(r"\b(?:struct|enum|trait|union)\s+(\w+)[^;{(]*\{", s):
            total[m.group(1)] += span(s, m.start(), close(s, m.end() - 1))
    return total


def duplicates(src):
    """ファイルごとの重複した行の数と、重複の組（報告用）。"""
    lines = {}
    for p, (_, s) in src.items():
        if is_test(p):
            continue
        keep = []
        for i, l in enumerate(strip_test_mods(s).split("\n")):
            t = " ".join(l.split())
            if re.search(r"\w", t):
                keep.append((i + 1, t))
        lines[p] = keep
    index = collections.defaultdict(list)
    for p, ls in lines.items():
        for i in range(len(ls) - DUP_WINDOW + 1):
            key = "\n".join(t for _, t in ls[i: i + DUP_WINDOW])
            if len(re.sub(r"\W", "", key)) >= DUP_MIN_CHARS:
                index[key].append((p, i))
    dup, pairs, seen = collections.defaultdict(set), [], set()
    for places in index.values():
        if len(places) < 2:
            continue
        for p, i in places:
            dup[p] |= {n for n, _ in lines[p][i: i + DUP_WINDOW]}
        (p, i), (q, j) = places[0], places[1]
        if (p, i, q, j) in seen:
            continue
        k = 0
        while i + k < len(lines[p]) and j + k < len(lines[q]) and lines[p][i + k][1] == lines[q][j + k][1]:
            seen.add((p, i + k, q, j + k))
            k += 1
        pairs.append((k, f"{p}:{lines[p][i][0]}", f"{q}:{lines[q][j][0]}"))
    return {p: len(v) for p, v in dup.items()}, sorted(pairs, reverse=True)


def use_tree(t):
    """`a::{b, c::d}` を道の一覧に開く。"""
    t = re.sub(r"\s+as\s+\w+", "", t.strip())
    m = re.search(r"\{", t)
    if not m:
        return [t.replace(" ", "")] if t else []
    head, body, items, depth, cur = t[: m.start()], t[m.end(): t.rindex("}")], [], 0, ""
    for c in body:
        if c == "," and depth == 0:
            items.append(cur)
            cur = ""
            continue
        depth += (c == "{") - (c == "}")
        cur += c
    return [head.replace(" ", "") + x for it in items + [cur] for x in use_tree(it)]


def references(src):
    """テストでないコードの `crate::..` / `super::..` を絶対の道に直す。[(ファイル, [道の要素])]"""
    out = []
    for p, (_, s) in src.items():
        if is_test(p) or not p.startswith("src/"):
            continue
        s = strip_test_mods(s)
        me = p[4:-3].split("/")
        if me[-1] in ("mod", "main", "lib"):
            me = me[:-1]
        paths = []

        def take(m):
            paths.extend(use_tree(m.group(1)))
            return " "

        rest = re.sub(r"\buse\s+([^;]+);", take, s)
        paths += [m.group(0) for m in re.finditer(r"\b(?:crate|super)(?:::\w+)+", rest)]
        for path in paths:
            seg = [x for x in path.split("::") if x]
            if not seg or seg[0] not in ("crate", "super", "self"):
                continue
            base = [] if seg[0] == "crate" else list(me)
            while seg and seg[0] in ("crate", "super", "self"):
                if seg[0] == "super" and base:
                    base.pop()
                seg = seg[1:]
            out.append((p, base + seg))
    return out


def coupling(src):
    top = {p[4:].split("/")[0].removesuffix(".rs") for p in src if p.startswith("src/")}
    inner = {p.split("/")[2].removesuffix(".rs") for p in src if p.startswith("src/interpreter/")}
    edges, inner_refs = collections.Counter(), 0
    where = collections.defaultdict(list)
    for p, path in references(src):
        a = p[4:].split("/")[0].removesuffix(".rs")
        if path and path[0] in top and path[0] != a:
            edges[a, path[0]] += 1
            where[a, path[0]].append(f"{p}: {'::'.join(path)}")
        if p.startswith("src/interpreter/") and len(path) > 1 and path[0] == "interpreter":
            if path[1] in inner and path[1] != p.split("/")[2].removesuffix(".rs"):
                inner_refs += 1
    return edges, inner_refs, where


def cycles(edges):
    graph = collections.defaultdict(set)
    for a, b in edges:
        graph[a].add(b)

    def reach(x):
        seen, stack = set(), [x]
        while stack:
            for z in graph.get(stack.pop(), ()):
                if z not in seen:
                    seen.add(z)
                    stack.append(z)
        return seen

    r = {x: reach(x) for x in list(graph)}
    return sorted({tuple(sorted(y for y in r[x] if x in r.get(y, ()))) for x in r if x in r[x]})


def main():
    args = sys.argv[1:]
    src, ts = load()
    now = {
        "file": {**{p: n for p, (n, _) in src.items()}, **ts},
        "fn": {k: v for p, (_, s) in src.items() for k, v in functions(p, s).items()},
        "type": types(src),
    }
    now["dup"], pairs = duplicates(src)
    edges, inner, where = coupling(src)
    dirs = {p.split("/")[1] for p in src if p.startswith("src/") and p.count("/") > 1} - SHARED
    now["refs"] = {"dirs": sum(n for (_, b), n in edges.items() if b in dirs), "interpreter": inner}

    exc = {"cycle": {}, "refs": {}}
    if os.path.exists(EXC_PATH):
        with open(EXC_PATH, encoding="utf-8") as f:
            exc = json.load(f)

    if "--pairs" in args:
        for k, a, b in pairs:
            print(f"{k:4} {a}  {b}")
        return 0
    if "--edges" in args:
        want = args[args.index("--edges") + 1:]
        for (a, b), n in edges.most_common():
            if not want or [a, b] == want[:2]:
                print(f"{n:4} {a} -> {b}")
                if want:
                    print("\n".join("       " + w for w in where[a, b]))
        return 0

    bad, lower, summary = [], [], []
    for kind, limit in LIMITS.items():
        table = exc.get(kind, {})
        over = {k: v for k, v in now[kind].items() if v > limit}
        for k, v in sorted(over.items(), key=lambda x: -x[1]):
            e = table.get(k)
            if e is None:
                bad.append(f"{kind}: {k} = {v}（上限 {limit}）")
            elif not e.get("reason"):
                bad.append(f"{kind}: {k} の例外に理由が無い")
            elif v > e["max"]:
                bad.append(f"{kind}: {k} = {v}（例外の上限 {e['max']} より増えた）")
            elif v < e["max"]:
                lower.append((kind, k, v))
        lower += [(kind, k, None) for k in table if k not in over]
        summary.append(f"{kind} >{limit}: {len(over)}（計 {sum(over.values())}）")
    allowed = {tuple(k.split(" -> ")) for k in exc["cycle"]}
    left = cycles([e for e in edges if e not in allowed])
    bad += [f"cycle: {' / '.join(c)}" for c in left]
    lower += [("cycle", k, None) for k in exc["cycle"] if tuple(k.split(" -> ")) not in edges]
    for k, v in now["refs"].items():
        cap = exc["refs"].get(k)
        if cap is None or v > cap:
            bad.append(f"refs: {k} = {v}（上限 {cap}）")
        elif v < cap:
            lower.append(("refs", k, v))
    summary.append(f"cycle: 例外の辺 {len(allowed)}・残りの循環 {len(left)}")
    summary.append(f"refs: ディレクトリへ {now['refs']['dirs']}・interpreter の中 {inner}（共有のファイルへ {sum(edges.values()) - now['refs']['dirs']}）")

    if "--update" in args:
        # ⚠ 上限を下げる・要らない例外を消すだけ。新しい例外と、上限を上げることは手で書く
        for kind, k, v in lower:
            if v is None:
                del exc[kind][k]
            elif kind == "refs":
                exc[kind][k] = v
            else:
                exc[kind][k]["max"] = v
        with open(EXC_PATH, "w", encoding="utf-8", newline="\n") as f:
            json.dump(exc, f, ensure_ascii=False, indent=1)
            f.write("\n")
        print(f"下げた上限・消した例外: {len(lower)}")
    elif lower:
        print(f"上限より減ったもの: {len(lower)} 件（-Update で上限を下げる）")
    print("\n".join(summary))
    print("\n".join(bad))
    print("STRUCTURE-CHECK: " + ("FAILED" if bad else "OK"))
    return 1 if bad else 0


if __name__ == "__main__":
    sys.stdout.reconfigure(encoding="utf-8")
    sys.exit(main())
