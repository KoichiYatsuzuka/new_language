"""macos_parts.py — macOS 向けのプログラムのリンクに要るもの（部品の `lib/`・full_compile_plan.md 8-7）を作る。`cross_build.py` が使う。

    lib/libSystem.tbd      OS の C のライブラリ（libSystem）の、名前の表。中身（コード）は無い
    lib/python_data.tbd    CPython のデータの名前を書いた、どこにも無いライブラリ（build/py_macho.rs・7-10）

- macOS SDK も Mac も要らないようにする（D-28）。`.tbd` は「この名前は、このライブラリにある」とだけ書いたテキストで、ld64.lld も Apple のリンカーも読む。
- プログラムの始まり（Linux・Windows の `start.o`）は要らない: OS のローダーが `main` を呼び、C のライブラリもローダーが始める。
- AArch64 の macOS は、署名の無い実行ファイルと共有ライブラリを動かさない。ld64.lld が、証明書の要らない署名（ad-hoc）を付ける。`check_signature` が確かめる。
- `libSystem` の名前と、部品（mimalloc）のコンパイルに要る C のヘッダは、Zig のソースに入っているものを使う（部品を作るこの処理だけ。配らない）。
"""
import hashlib
import os
import re
import struct
import subprocess

import windows_parts

SYSTEM = "/usr/lib/libSystem.B.dylib"
# build/py_macho.rs の NOWHERE と同じ
NOWHERE = "/arrow/python-is-loaded-on-first-use.dylib"
# CPU → `.tbd` の中の名前。OS のライブラリの AArch64 の側は arm64e（番地に署名を付ける形）で書いてあるが、名前は arm64 と同じ
CPUS = {"x86_64": ("x86_64-macos",), "aarch64": ("arm64-macos", "arm64e-macos")}
KINDS = ("symbols", "weak-symbols", "thread-local-symbols")


def words(text):
    return [w.strip().strip("'\"") for w in text.replace("\n", " ").split(",") if w.strip()]


def system_names(text, cpu):
    """`libSystem.tbd` の中身 `text` の、種類（KINDS）→ 名前。libSystem は中の小さいライブラリの名前を全部公開するので、1 つにまとめる"""
    parts, found = {}, {k: set() for k in KINDS}
    for doc in text.split("--- !tapi-tbd")[1:]:
        # 行の先頭から始まる項目ごとに分ける
        fields = dict(re.findall(r"^([a-z-]+):(.*?)(?=^[a-z.]|\Z)", doc, re.M | re.S))
        parts[words(fields["install-name"])[0]] = fields
    inside = {lib for libs in re.findall(r"libraries:\s*\[([^]]*)\]", parts[SYSTEM]["reexported-libraries"]) for lib in words(libs)}
    if set(parts) != inside | {SYSTEM}:
        raise SystemExit(f"libSystem.tbd: the libraries do not match the re-exported ones: {sorted(set(parts) ^ inside ^ {SYSTEM})}")
    for fields in parts.values():
        for row in re.finditer(r"- targets:\s*\[([^]]*)\]((?:\s+[a-z-]+:\s*\[[^]]*\])+)", fields.get("exports", "") + fields.get("reexports", "")):
            if not set(words(row[1])) & set(CPUS[cpu]):
                continue
            for kind, names in re.findall(r"([a-z-]+):\s*\[([^]]*)\]", row[2]):
                if kind in found:
                    # `_` で始まらないものは、リンカーへの指示（`$ld$..`）と OS の内輪の名前。`dyld_stub_binder` だけは、リンカーが
                    # 関数の入口を作るときに使う
                    found[kind].update(n for n in words(names) if n.startswith("_") or n == "dyld_stub_binder")
    if "_malloc" not in found["symbols"]:
        raise SystemExit(f"libSystem.tbd: no names for {cpu}")
    return found


def write_tbd(path, cpu, install_name, names):
    """名前だけのライブラリの記述（`.tbd` の版 4）"""
    target = CPUS[cpu][0]
    body = f"--- !tapi-tbd\ntbd-version:     4\ntargets:         [ {target} ]\ninstall-name:    '{install_name}'\n"
    rows = [f"    {kind + ':':<17}[ " + ",\n                       ".join(f"'{n}'" for n in sorted(found)) + " ]\n" for kind, found in names.items() if found]
    if rows:
        body += f"exports:\n  - targets:         [ {target} ]\n" + "".join(rows)
    with open(path, "w", encoding="utf-8", newline="\n") as f:
        f.write(body + "...\n")


def build_libs(cpu, system_tbd, out):
    """rustc が部品をリンクするときに探すライブラリ（SDK の usr/lib の代わり）。`-lc`・`-lm` は SDK でも libSystem の別名"""
    with open(system_tbd, encoding="utf-8") as f:
        names = system_names(f.read(), cpu)
    os.makedirs(out, exist_ok=True)
    for name in ("libSystem.tbd", "libc.tbd", "libm.tbd"):
        write_tbd(os.path.join(out, name), cpu, SYSTEM, names)
    # Rust の libc クレートがいつもリンクする。使う関数は無い
    write_tbd(os.path.join(out, "libiconv.tbd"), cpu, "/usr/lib/libiconv.2.dylib", {})


def macos_libs(cpu, system_tbd, static_lib, out):
    """`out`（部品の lib/）に、`static_lib`（arrow の静的ライブラリ）とのリンクに要るものを作る"""
    with open(system_tbd, encoding="utf-8") as f:
        names = system_names(f.read(), cpu)
    nm = lambda which: set(windows_parts.run(["llvm-nm", which, "--format=just-symbols", static_lib]).split())
    wanted = nm("--undefined-only") - nm("--defined-only") - set().union(*names.values())
    # C の名前には `_` が付く: `_PyExc_ValueError`・`__Py_NoneStruct`
    data = {n for n in wanted if re.match(r"_(Py|_Py)", n)}
    wanted -= data | {"___dso_handle"}  # リンカーが作る
    if wanted or not data:
        raise SystemExit(f"{static_lib}: {len(wanted)} name(s) are neither in it nor in libSystem: {sorted(wanted)[:20]} ({len(data)} of Python's data)")
    os.makedirs(out, exist_ok=True)
    write_tbd(os.path.join(out, "libSystem.tbd"), cpu, SYSTEM, names)
    write_tbd(os.path.join(out, "python_data.tbd"), cpu, NOWHERE, {"symbols": data})


def check_built(path, cpu):
    """ビルドしたもの（静的ライブラリのほか）が、OS のライブラリだけに頼り、AArch64 では正しい署名を持つか"""
    if path.endswith(".a"):
        return
    # 1 行目はファイルの名前。共有ライブラリの、自分の名前（crates/arrow-runtime/build.rs）は除く
    lines = windows_parts.run(["llvm-objdump", "--macho", "--dylibs-used", path]).splitlines()[1:]
    needs = [line.split(" (compat")[0].strip() for line in lines]
    bad = [n for n in needs if n not in (SYSTEM, NOWHERE, "/usr/lib/libiconv.2.dylib", "@rpath/" + os.path.basename(path))]
    if bad:
        raise SystemExit(f"{path} needs {bad}")
    if cpu == "aarch64":
        check_signature(path)


def check_signature(path):
    """AArch64 の macOS が起動のときに見る署名（コードの 1 ページごとの SHA-256）が、ファイルの中身と合うか"""
    with open(path, "rb") as f:
        data = f.read()
    at, blob = 32, None
    for _ in range(struct.unpack_from("<I", data, 16)[0]):
        kind, size, where = struct.unpack_from("<III", data, at)
        if kind == 0x1D:  # LC_CODE_SIGNATURE
            blob = where
        at += size
    if blob is None:
        raise SystemExit(f"{path} has no signature; macOS on AArch64 would not start it")
    # SuperBlob: 印・大きさ・数、続けて（種類, 場所）。種類 0 が CodeDirectory
    for i in range(struct.unpack_from(">I", data, blob + 8)[0]):
        kind, where = struct.unpack_from(">II", data, blob + 12 + 8 * i)
        if kind == 0:
            break
    else:
        raise SystemExit(f"{path}: the signature has no code directory")
    d = blob + where
    hashes, _, _, slots, limit = struct.unpack_from(">IIIII", data, d + 16)
    size, algorithm, _, page = struct.unpack_from(">BBBB", data, d + 36)
    if (size, algorithm) != (32, 2) or limit != blob:
        raise SystemExit(f"{path}: this script cannot read the signature (hash {algorithm}, limit {limit})")
    for i in range(slots):
        part = data[i << page:min((i + 1) << page, limit)]
        if hashlib.sha256(part).digest() != data[d + hashes + 32 * i:d + hashes + 32 * i + 32]:
            raise SystemExit(f"{path}: the signature does not match the file (page {i} of {slots})")
