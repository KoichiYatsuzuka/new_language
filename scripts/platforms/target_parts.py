"""target_parts.py — 別の OS・CPU 向けのプログラムを作るのに要る部品一式（full_compile_plan.md 8-3）を作る。`cross_build.py --parts` が使う。

置き場は arrow の隣の `targets/<相手>/`（読む側は src/target_parts.rs）。どの機械で作るときも同じものを使う（D-28）:

    arrow_launcher・libarrow_runtime.so・libarrow_standalone_rt.a・arrow_standalone   相手向けの arrow のビルドがそのまま作るもの
    lib/start.o                       1 つの実行ファイルの始まり（linux_start.c）
    lib/libc.so・libm.so・libgcc_s.so・libld.so   名前だけのライブラリ
    third_party/                      入っているほかの人のソフトウェアのライセンス（部品で作ったプログラムを配る人も添える）

Windows 向けは arrow_launcher.exe などで、`lib/` は start.o と windows.lib（windows_parts.py・8-6）。macOS 向けは libarrow_runtime.dylib などで、`lib/` は
libSystem.tbd と python_data.tbd（macos_parts.py・8-7）。ここから下は Linux の `lib/`。

- 名前だけのライブラリ: リンカーが読むのは、OS のライブラリが持つ関数の名前・版（`GLIBC_2.34`）・種類・大きさだけ。それだけを書いたアセンブリから、
  中身の無い共有ライブラリを作る。glibc（LGPL）と libgcc（GPL + 例外）のコードは 1 つも入らないので、ソースを添えずに配れる。動かすときに
  読まれるのは、相手の機械の本物（D-26）。
- 名前は cross_build.py の sysroot（Ubuntu のパッケージ）の共有ライブラリから読む。glibc の名前は GLIBC_FLOOR までの版だけにする: リンカーは
  名前ごとにいちばん新しい版を選ぶので、限らないと、sysroot の glibc（2.39）より古い機械で動かない。それより新しい名前は無いものになり、
  Rust の標準ライブラリの「あれば使う」名前（`pidfd_spawnp`）は使われない。
"""
import glob
import hashlib
import json
import os
import re
import shutil
import struct
import subprocess
import sys

REPO = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
HERE = os.path.dirname(os.path.abspath(__file__))

# lib/ の中の名前 → 名前を読む共有ライブラリ。`{ld}` は CPU ごとのローダー（`__tls_get_addr` などを持つ）
LINUX_LIBS = {"libc.so": "libc.so.6", "libm.so": "libm.so.6", "libgcc_s.so": "libgcc_s.so.1", "libld.so": "{ld}"}
LOADERS = {"x86_64": "ld-linux-x86-64.so.2", "aarch64": "ld-linux-aarch64.so.1", "riscv64": "ld-linux-riscv64-lp64d.so.1"}
FUNC, OBJECT, IFUNC = 2, 1, 10
# 作ったプログラムが要る glibc の版。`__libc_start_main` と dlopen・スレッドが libc に移った版（Ubuntu 22.04・Debian 12・RHEL 9 が持つ）
GLIBC_FLOOR = "GLIBC_2.34"


class Elf:
    """64 bit リトルエンディアンの ELF の、節の表から引く所だけ"""

    def __init__(self, path):
        with open(path, "rb") as f:
            self.data = f.read()
        if self.data[:6] != b"\x7fELF\x02\x01":
            raise SystemExit(f"{path}: not a 64-bit little-endian ELF file")
        off, = struct.unpack_from("<Q", self.data, 0x28)
        size, count, names = struct.unpack_from("<HHH", self.data, 0x3A)
        rows = [struct.unpack_from("<IIQQQQIIQQ", self.data, off + i * size) for i in range(count)]
        table = rows[names]
        self.sections = {self.text(table[4] + r[0]): r for r in rows}

    def text(self, at):
        return self.data[at:self.data.index(b"\0", at)].decode()

    def body(self, name):
        s = self.sections.get(name)
        return b"" if s is None else self.data[s[4]:s[4] + s[5]]

    def dynstr(self, at):
        return self.text(self.sections[".dynstr"][4] + at)

    def soname(self):
        for tag, value in struct.iter_unpack("<qQ", self.body(".dynamic")):
            if tag == 14:
                return self.dynstr(value)
        raise SystemExit("the library has no soname")

    def versions(self):
        """版の番号 → 名前（.gnu.version_d。1 はファイル自身の名前なので除く）"""
        found, at, body = {}, 0, self.body(".gnu.version_d")
        while body:
            _, _, index, _, _, aux, step = struct.unpack_from("<HHHHIII", body, at)
            if index != 1:
                found[index] = self.dynstr(struct.unpack_from("<I", body, at + aux)[0])
            if step == 0:
                break
            at += step
        return found

    def exports(self):
        """公開の名前 → (版, 種類, 大きさ)。版は GLIBC_FLOOR までのいちばん新しいもの。glibc の内輪の名前・スレッドごとの変数は除く"""
        versions, found = self.versions(), {}
        index = [v for (v,) in struct.iter_unpack("<H", self.body(".gnu.version"))]
        for i, (name, info, _, section, _, size) in enumerate(struct.iter_unpack("<IBBHQQ", self.body(".dynsym"))):
            kind = info & 15
            if section == 0 or info >> 4 not in (1, 2) or kind not in (FUNC, OBJECT, IFUNC):
                continue
            version = versions.get(index[i] & 0x7FFF)
            if version is None or version == "GLIBC_PRIVATE" or (is_glibc(version) and version_key(version) > version_key(GLIBC_FLOOR)):
                continue
            name = self.dynstr(name)
            if name not in found or version_key(found[name][0]) < version_key(version):
                found[name] = (version, kind, size)
        return found

    def needs(self):
        """要る版の名前（.gnu.version_r）"""
        found, at, body = set(), 0, self.body(".gnu.version_r")
        while body:
            _, count, _, aux, step = struct.unpack_from("<HHIII", body, at)
            here = at + aux
            for _ in range(count):
                _, _, _, name, after = struct.unpack_from("<IHHII", body, here)
                found.add(self.dynstr(name))
                here += after
            if step == 0:
                break
            at += step
        return found


def version_key(name):
    return [int(n) for n in re.findall(r"\d+", name)]


def is_glibc(version):
    return re.fullmatch(r"GLIBC_[\d.]+", version) is not None


def newest_glibc(path):
    """`path` が要る glibc の版（いちばん新しいもの）"""
    return max((v for v in Elf(path).needs() if is_glibc(v)), key=version_key, default="none")


def clang(args):
    r = subprocess.run(["clang"] + args, capture_output=True, text=True, encoding="utf-8", errors="replace")
    if r.returncode != 0:
        raise SystemExit(f"clang failed: {' '.join(args)}\n{r.stderr}")


def name_only_library(source, out, flags):
    """共有ライブラリ `source` の名前だけを持つ共有ライブラリ `out`"""
    elf = Elf(source)
    names = elf.exports()
    if not names:
        raise SystemExit(f"{source}: no exported names")
    code, data = [], []
    for name, (_, kind, size) in sorted(names.items()):
        # 大きさは、データを exe に写す（copy relocation）リンクのときだけ使われる。arrow のプログラムは PIC なので写さないが、本物と揃える
        rows = data if kind == OBJECT else code
        rows.append(f'.globl "{name}"\n.type "{name}",{"@object" if kind == OBJECT else "@function"}\n"{name}":\n')
        if kind == OBJECT:
            rows.append(f'.size "{name}",{size}\n.zero {max(size, 1)}\n')
        else:
            rows.append(".byte 0\n")
    by_version = {}
    for name, (version, _, _) in names.items():
        by_version.setdefault(version, []).append(name)
    script = "".join(
        f"{v} {{ global: {' '.join(f'{json.dumps(n)};' for n in sorted(ns))} }};\n" for v, ns in sorted(by_version.items(), key=lambda kv: version_key(kv[0]))
    )
    with open(out + ".s", "w", encoding="utf-8", newline="\n") as f:
        f.write('.text\n' + "".join(code) + '.section .bss,"aw",@nobits\n' + "".join(data) + '.section .note.GNU-stack,"",@progbits\n')
    with open(out + ".map", "w", encoding="utf-8", newline="\n") as f:
        f.write(script)
    clang(flags + ["-shared", "-nostdlib", "-fuse-ld=lld", "-o", out, out + ".s", f"-Wl,--version-script={out}.map", f"-Wl,-soname,{elf.soname()}",
                   "-Wl,--build-id=none", "-Wl,-s"])
    os.remove(out + ".s")
    os.remove(out + ".map")
    made = Elf(out).exports()
    if {n: v[0] for n, v in made.items()} != {n: v[0] for n, v in names.items()}:
        raise SystemExit(f"{out}: the names differ from {source}")


def linux_libs(cpu, sysroot_lib, out):
    """`out`（部品の lib/）に、リンクに要るものを作る"""
    flags = [f"--target={cpu}-linux-gnu"] + (["-march=rv64gc", "-mabi=lp64d"] if cpu == "riscv64" else [])
    os.makedirs(out, exist_ok=True)
    for name, real in LINUX_LIBS.items():
        name_only_library(os.path.join(sysroot_lib, real.format(ld=LOADERS[cpu])), os.path.join(out, name), flags)
    clang(flags + ["-O2", "-fPIC", "-ffreestanding", "-fno-stack-protector", "-c", "-o", os.path.join(out, "start.o"), os.path.join(HERE, "linux_start.c")])


# ── ライセンス ────────────────────────────────────────────────────────────────


def linked_packages(triple):
    """相手向けの arrow・付属のファイルにリンクされるクレート（ビルドのときだけ使うもの・手続きマクロは入らないので除く）"""
    out = subprocess.run(["cargo", "metadata", "--format-version", "1", "--locked", "--filter-platform", triple], cwd=REPO, capture_output=True, check=True).stdout
    meta = json.loads(out)
    packages = {p["id"]: p for p in meta["packages"]}
    nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}
    ours = {"arrow", "arrow-core", "arrow-runtime", "arrow-launcher", "arrow-standalone"}
    todo = [i for i, p in packages.items() if p["name"] in ours and p["source"] is None]
    seen = set()
    while todo:
        i = todo.pop()
        if i in seen or any("proc-macro" in t["kind"] for t in packages[i]["targets"]):
            continue
        seen.add(i)
        todo += [d["pkg"] for d in nodes[i]["deps"] if any(k["kind"] is None for k in d["dep_kinds"])]
    return sorted((packages[i] for i in seen if packages[i]["source"] is not None), key=lambda p: (p["name"], p["version"]))


def license_texts(folder):
    """クレートの中のライセンスの文（C のソースを抱えるクレートは、その中のものも）"""
    found = []
    for path in sorted(glob.glob(os.path.join(glob.escape(folder), "**", "*"), recursive=True)):
        if re.match(r"(LICEN[SC]E|COPYING|COPYRIGHT|NOTICE|UNLICENSE)", os.path.basename(path), re.I) and os.path.isfile(path):
            with open(path, encoding="utf-8", errors="replace") as f:
                found.append((os.path.relpath(path, folder).replace("\\", "/"), f.read().replace("\r\n", "\n").strip()))
    return found


def third_party(triple):
    """third_party/ のファイルの名前 → 中身: 部品と、それで作ったプログラムに入る、ほかの人のソフトウェアとライセンスの文"""
    sysroot = subprocess.run(["rustc", "--print", "sysroot"], capture_output=True, text=True, check=True).stdout.strip()
    version = subprocess.run(["rustc", "--version"], capture_output=True, text=True, check=True).stdout.strip()
    # Rust の標準ライブラリは、配るときに添えるための 1 つのファイルを rustup が置いている
    with open(os.path.join(sysroot, "share", "doc", "rust", "COPYRIGHT-library.html"), encoding="utf-8") as f:
        rust = f.read()
    rows = [(f"Rust standard library ({version})", "MIT OR Apache-2.0, and others for parts of it: see COPYRIGHT-rust-library.html", None)]
    for p in linked_packages(triple):
        texts = license_texts(os.path.dirname(p["manifest_path"]))
        if not p["license"]:
            raise SystemExit(f"{p['name']} {p['version']} does not say its licence")
        rows.append((f"{p['name']} {p['version']}  {p['repository'] or ''}".rstrip(), p["license"], texts))
    with open(os.path.join(REPO, "stubs", "generated", "LICENSE-typeshed.txt"), encoding="utf-8") as f:
        rows.append(("typeshed (type information made from its stubs)  https://github.com/python/typeshed", "Apache-2.0", [("LICENSE", f.read().strip())]))
    with open(os.path.join(REPO, "LICENSE"), encoding="utf-8") as f:
        arrow = f.read()
    head = ["Arrow itself is under the MIT License (LICENSE-arrow.txt).", "",
            "Arrow and the parts it builds programs from contain the software below. Programs built with `arrow --standalone`, `--standalone-exe` or `--bundle` contain most of it too:",
            "when you distribute such a program, include this folder (or the same notices) with it.", ""]
    texts, body = {}, []
    for name, licence, found in rows:
        head.append(f"- {name}\n    {licence}" + ("  (its package has no licence file; see the repository)" if found == [] else ""))
        for file, text in found or []:
            key = hashlib.sha256(text.encode()).hexdigest()
            texts.setdefault(key, (text, []))[1].append(f"{name.split('  ')[0]}: {file}")
    for text, users in texts.values():
        body.append("=" * 100 + "\n" + "\n".join(users) + "\n" + "-" * 100 + "\n" + text + "\n")
    return {"LICENSE-arrow.txt": arrow, "THIRD_PARTY.txt": "\n".join(head) + "\n\n" + "\n".join(body), "COPYRIGHT-rust-library.html": rust}


# ── 置き場 ──────────────────────────────────────────────────────────────────


def check_glibc(path):
    """相手向けにビルドしたもの（静的ライブラリのほか）が、GLIBC_FLOOR で動くか"""
    if not path.endswith(".a") and version_key(newest_glibc(path)) > version_key(GLIBC_FLOOR):
        raise SystemExit(f"{path} needs {newest_glibc(path)} (the floor is {GLIBC_FLOOR})")


def lay_out(name, target, built, arrow_dir):
    """`built`（相手向けにビルドした arrow のフォルダ）から、`arrow_dir`/targets/<相手>/ を作り直す。`target` は cross_build.py の `TARGETS`"""
    out = os.path.join(arrow_dir, "targets", name)
    if os.path.isdir(out):
        shutil.rmtree(out)
    os.makedirs(out)
    for f in target.built:
        shutil.copy(os.path.join(built, f), out)
        target.check_built(os.path.join(out, f))
    target.make_lib(os.path.join(out, "lib"))
    write_third_party(target.triple, os.path.join(out, "third_party"))
    return out


def write_third_party(triple, folder):
    os.makedirs(folder, exist_ok=True)
    for name, text in third_party(triple).items():
        with open(os.path.join(folder, name), "w", encoding="utf-8", newline="\n") as f:
            f.write(text)


if __name__ == "__main__":
    if len(sys.argv) == 4 and sys.argv[1] == "third-party":
        # ライセンスだけを書く（release.ps1）: python target_parts.py third-party <Rust のターゲット> <フォルダ>
        write_third_party(sys.argv[2], sys.argv[3])
    elif len(sys.argv) > 2 and sys.argv[1] == "glibc":
        # 要る glibc の版を見る: python target_parts.py glibc <ELF のファイル>..
        for elf in sys.argv[2:]:
            print(f"{elf}: {newest_glibc(elf)}")
    else:
        raise SystemExit("usage: target_parts.py third-party <rust target> <folder> | glibc <file>..")
