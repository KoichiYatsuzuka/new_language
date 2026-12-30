# %%
"""convert.py — メタ関数の旧構文で書いた .ar / .in を、新しい構文に書き換える（metafn_syntax_plan.md の 3-2・3-3）。

    python scripts/metafn_syntax/convert.py <ファイルかフォルダ> ..           # 書き換えて、変えたコメントと残りを表示する
    python scripts/metafn_syntax/convert.py --check <ファイルかフォルダ> ..   # 書かずに表示だけする

字句に分けて置き換えるので、文字列の中は変えない。コメントは形が決まっているものだけを変え、`# expect:` と `# wants:` の期待は変えない。
終わったあとに旧構文が残ったファイルは `LEFT` に出る（手で直す）。最後の行は `CONVERT: <変えたファイルの数> file(s), <残りの数> left`。
"""
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
# 旧構文のエラーを確かめるテスト
GUIDES = re.compile(r"scripts/metafn_syntax/old/|(gate/lang/metafn|examples/basics)/metafn_old_\w+_error\.ar$")
# メタ情報から読む名前。`^p.Engine.fields` は、ここに無い名前までが対象（`p.Engine`）
PROJECTIONS = set(
    """access base_type bases class_info code conditions constraints declared_at decorators default fields gen_methods
    has_default has_field has_method implements is_abstract is_class_method is_static kind methods mutable name owner params
    return_type static_fields template_params type value_params variadic variants""".split()
)
TOKEN = re.compile(
    r"""(?P<comment>\#[^\n]*)
    |(?P<string>[rRbBfFuUm]{0,2}(?:\"\"\"(?:\\.|[^\\])*?\"\"\"|'''(?:\\.|[^\\])*?'''|"(?:\\.|[^"\\\n])*"|'(?:\\.|[^'\\\n])*'))
    |(?P<newline>\n)
    |(?P<space>[ \t\r\ufeff]+)
    |(?P<name>[^\W\d]\w*)
    |(?P<number>\d[\w.]*)
    |(?P<op><!|!>|<\||\|>|!=|->|=>|<-|\^\^|\^=|.)""",
    re.X | re.S,
)
# 式の途中でも、後ろに値が続く語（後の `^` は前置）
BEFORE_VALUE = {"return", "in", "is", "not", "and", "or", "if", "elif", "else", "quote", "yield", "while", "match", "case"}


def tokenize(text):
    tokens = []
    for m in TOKEN.finditer(text):
        tokens.append([m.lastgroup, m.group()])
    assert "".join(t[1] for t in tokens) == text
    return tokens


def convert_comment(comment):
    split = re.search(r"# *(expect|expect-file|wants):", comment)
    kept = comment[split.start():] if split else ""
    text = comment[: split.start()] if split else comment
    text = re.sub(r"exprconst\s*!\s*fn\b", "meta", text)
    text = re.sub(r"exprconst\s+fn\b", "pre", text)
    text = re.sub(r"(?<![A-Za-z0-9_<!])!(?=\[?[A-Za-z_]|\[(?:\.\.)?\]|装飾子|式)", "@", text)
    text = text.replace("`!`", "`@`").replace("`^`", "`reflect(..)`")
    while True:
        caret = re.search(r"(?<![A-Za-z0-9_)\]^])\^(?=[A-Za-z_])|(?<=`)\^(?=[^\W\d])", text)
        if not caret:
            return text + kept
        rest = tokenize(text[caret.end():])
        end = operand_end(rest, 0)
        target = "".join(t[1] for t in rest[:end])
        text = f"{text[: caret.start()]}reflect({target}){text[caret.end() + len(target):]}"


def operand_end(tokens, i):
    """`tokens[i]` の名前から始まる、`^` の対象の終わり（名前・モジュールの道筋・`[型引数]`・`<|値|>`）。"""
    i += 1
    while i + 1 < len(tokens) and tokens[i][1] == "." and tokens[i + 1][0] == "name" and tokens[i + 1][1] not in PROJECTIONS:
        i += 2
    for opener, closer in (("[", "]"), ("<|", "|>")):
        if i < len(tokens) and tokens[i][1] == opener:
            depth = 0
            while True:
                depth += (tokens[i][1] == opener) - (tokens[i][1] == closer)
                i += 1
                if depth == 0:
                    break
    return i


def convert(text):
    tokens = tokenize(text)
    out = []
    comments = []
    previous = None  # 直前の、空白とコメントのほかの字句
    line_start = True
    indent = 0
    brackets = 0
    metafns = []  # 囲むメタ関数の (字下げ, `pre` か)
    i = 0
    while i < len(tokens):
        kind, value = tokens[i]
        if kind == "newline":
            line_start = line_start or brackets == 0
            indent = 0
        elif kind == "space":
            if line_start:
                indent = len(value.strip("\r\ufeff"))
        elif kind == "comment":
            new = convert_comment(value)
            if new != value:
                comments.append((value, new))
            value = new
        else:
            first = line_start and brackets == 0
            if first:
                while metafns and metafns[-1][0] >= indent:
                    metafns.pop()
            line_start = False
            if first and value == "exprconst":
                ahead = [j for j in range(i + 1, min(i + 8, len(tokens))) if tokens[j][0] != "space"]
                words = [tokens[j][1] for j in ahead]
                placing = words[0] == "!"
                if words[int(placing)] == "fn":
                    metafns.append((indent, not placing))
                    out.append("meta" if placing else "pre")
                    previous = ["name", out[-1]]
                    i = ahead[int(placing)] + 1
                    continue
            elif first and value == "quote" and metafns and metafns[-1][1]:
                value = "return"
            elif first and value == "!":
                value = "@"
            elif value == "^" and tokens[i + 1][0] == "name" and starts_value(previous):
                end = operand_end(tokens, i + 1)
                target = "".join(t[1] for t in tokens[i + 1:end])
                out.append(f"reflect({target})")
                previous = ["op", ")"]
                i = end
                continue
            brackets += (value in ("(", "[", "{")) - (value in (")", "]", "}"))
            previous = tokens[i]
        out.append(value)
        i += 1
    joined = "".join(out)
    # `(^V<|n|>).fields` の括弧は、対象と読む名前を分けるためのものだった
    return re.sub(r"(?<![\w)\]])\((reflect\([^()]*\))\)(?=\.)", r"\1", joined), comments


def starts_value(previous):
    if previous is None or previous[0] == "op":
        return previous is None or previous[1] not in (")", "]", "}", "|>")
    return previous[0] == "name" and previous[1] in BEFORE_VALUE


def old_syntax(text):
    """旧構文の残る行を、コードとコメントに分けて返す。文字列は除く。"""
    left = []
    left_comments = []
    for number, line in enumerate(text.split("\n"), 1):
        parts = [t for t in tokenize(line) if t[0] not in ("string", "space")]
        code = [t[1] for t in parts if t[0] != "comment"]
        comment = re.split(r"# *(?:expect|expect-file|wants):", "".join(t[1] for t in parts if t[0] == "comment"))[0]
        caret = any(t in ("^", "^^") and starts_value(parts[k - 1] if k else None) for k, t in enumerate(code))
        if "exprconst" in code or code[:1] == ["!"] or caret:
            left.append((number, line.strip()))
        elif re.search(r"exprconst|`\^|`!(?!=)|(?<![A-Za-z0-9_)\]])\^[A-Za-z^]", comment):
            left_comments.append((number, line.strip()))
    return left, left_comments


# %% 書き換える
if __name__ == "__main__":
    arguments = [a for a in sys.argv[1:] if a != "--check"]
    files = []
    for argument in arguments:
        path = Path(argument).resolve()
        files += sorted(p for p in path.rglob("*") if p.suffix in (".ar", ".in")) if path.is_dir() else [path]
    changed = left_files = 0
    for path in files:
        rel = path.relative_to(ROOT).as_posix()
        raw = path.read_bytes().decode("utf-8")
        # コードに旧構文の無いファイルは、書き換え済みか、メタ関数と関係の無い `^` や `!`
        if GUIDES.search(rel) or not old_syntax(raw)[0]:
            continue
        new, comments = convert(raw)
        if new != raw:
            changed += 1
            if "--check" not in sys.argv:
                path.write_bytes(new.encode("utf-8"))
        for old_text, new_text in comments:
            print(f"{rel}: {old_text.strip()}\n{'':8}=> {new_text.strip()}")
        left = sum(old_syntax(new), [])
        left_files += bool(left)
        for number, line in left:
            print(f"LEFT {rel}:{number}: {line}")
    print(f"CONVERT: {changed} file(s), {left_files} left")
