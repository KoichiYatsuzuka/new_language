"""windows_parts.py — Windows 向けのプログラムのリンクに要るもの（部品の `lib/`・full_compile_plan.md 8-6）を作る。`cross_build.py` が使う。

    lib/start.o        1 つの実行ファイルの始まり（windows_start.c）
    lib/windows.lib    OS の DLL の、関数の名前の表（import ライブラリ）と、DLL に無い少しの関数（windows_rt.c）

- 作る側に、Windows SDK も VC++ も要らないようにする（D-28）。どちらの .lib も配らない: import ライブラリの中身は「この名前の関数は、この DLL にある」
  だけなので、名前と DLL の名前だけを SDK のライブラリから読み、llvm-lib で作り直す。部品を作るこの処理にだけ SDK が要る。
- C ランタイムは OS に入っている UCRT（Windows 10 から）。VC++ の静的ライブラリ（libvcruntime）が持つ `memcpy`・例外の処理（PRIVATE）も、UCRT が
  `api-ms-win-crt-private-l1-1-0.dll` の名前で公開しているので、それを使う（mingw-w64 と同じ）。⇒ プログラムは VC++ の再頒布可能パッケージに頼らない。
"""
import os
import shutil
import struct
import subprocess
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
# CPU → (PE の番号, SDK のフォルダ)
CPUS = {"x86_64": (0x8664, "x64"), "aarch64": (0xAA64, "arm64")}
# 名前を読む SDK のライブラリ。同じ名前が 2 つにあれば、前のものを使う（ntdll は C ランタイムや kernel32 と同じ名前を持つので、最後）。
# 静的ライブラリの依存が増えて足りなくなったら足す（src/partial_compiler/linker.rs の SYSTEM_LIBS_WINDOWS と揃える）
SDK_LIBS = ["ucrt/{cpu}/ucrt.lib"] + [
    f"um/{{cpu}}/{n}.lib" for n in ("kernel32", "advapi32", "bcrypt", "dbghelp", "psapi", "shell32", "synchronization", "user32", "userenv", "ws2_32", "ntdll")]
PRIVATE = {
    "api-ms-win-crt-private-l1-1-0.dll": ["_CxxThrowException", "__CxxFrameHandler3", "__C_specific_handler", "memchr", "memcmp", "memcpy", "memmove"],
    "api-ms-win-crt-string-l1-1-0.dll": ["memset"],
}


def newest_sdk():
    """Windows SDK の Lib のフォルダ（いちばん新しい版）"""
    root = os.path.join(os.environ.get("ProgramFiles(x86)", r"C:\Program Files (x86)"), "Windows Kits", "10", "Lib")
    versions = [v for v in (os.listdir(root) if os.path.isdir(root) else []) if os.path.isfile(os.path.join(root, v, "um", "arm64", "kernel32.lib"))]
    if not versions:
        raise SystemExit(f"no Windows SDK with ARM64 libraries in {root}")
    return os.path.join(root, max(versions, key=lambda v: [int(n) for n in v.split(".")]))


def members(path):
    """ライブラリ（ar）の中のファイルの中身"""
    with open(path, "rb") as f:
        data = f.read()
    if data[:8] != b"!<arch>\n":
        raise SystemExit(f"{path}: not a library")
    pos = 8
    while pos + 60 <= len(data):
        size = int(data[pos + 48:pos + 58])
        yield data[pos + 60:pos + 60 + size]
        pos += 60 + size + (size & 1)


def imports(path, machine):
    """import ライブラリの (名前, DLL, .def の書き方)。CPU の違うもの（ARM64EC）と、普通のオブジェクトは除く"""
    for m in members(path):
        # IMPORT_OBJECT_HEADER: 0・0xFFFF・版・CPU・日付・大きさ・番号・種類
        if len(m) < 20 or struct.unpack_from("<HH", m) != (0, 0xFFFF) or struct.unpack_from("<H", m, 6)[0] != machine:
            continue
        hint, kind = struct.unpack_from("<HH", m, 16)
        name, dll = m[20:].split(b"\0")[:2]
        name, dll = name.decode(), dll.decode()
        data, by = kind & 3, kind >> 2 & 7
        if by == 0:
            row = f"{name} @{hint} NONAME"
        elif by == 1:
            row = name
        elif name.startswith("?"):
            continue  # C++ の名前の、OS の内輪の関数（advapi32 に少しある）。C と Rust からは呼べない
        else:
            raise SystemExit(f"{path}: {name} is imported under another name (kind {by}), which this script cannot write yet")
        yield name, dll, row + (" DATA" if data else "")


def names(cpu, sdk):
    """名前 → (DLL, .def の行)"""
    machine, folder = CPUS[cpu]
    found = {n: (dll, n) for dll, ns in PRIVATE.items() for n in ns}
    for lib in SDK_LIBS:
        path = os.path.join(sdk, *lib.format(cpu=folder).split("/"))
        before = len(found)
        for name, dll, row in imports(path, machine):
            found.setdefault(name, (dll, row))
        if len(found) == before:
            raise SystemExit(f"{path}: no names for {cpu}")
    return found


def run(cmd):
    r = subprocess.run(cmd, capture_output=True, text=True, encoding="utf-8", errors="replace")
    if r.returncode != 0:
        raise SystemExit(f"failed: {' '.join(cmd)}\n{r.stdout}{r.stderr}")


def compile_c(cpu, name, out):
    # -fno-builtin: `atexit` などを、コンパイラの知っている関数として書き換えさせない
    run(["clang", f"--target={cpu}-pc-windows-msvc", "-O2", "-ffreestanding", "-fno-builtin", "-Wall", "-Werror", "-c", "-o", out, os.path.join(HERE, name)])


def windows_libs(cpu, out):
    """`out`（部品の lib/）に、リンクに要るものを作る"""
    machine, folder = CPUS[cpu]
    want = names(cpu, newest_sdk())
    by_dll = {}
    for dll, row in want.values():
        by_dll.setdefault(dll, []).append(row)
    if os.path.isdir(out):
        shutil.rmtree(out)
    os.makedirs(out)
    compile_c(cpu, "windows_start.c", os.path.join(out, "start.o"))
    made = os.path.join(out, "windows.lib")
    with tempfile.TemporaryDirectory(prefix="ar_windows_lib_") as work:
        inputs = [os.path.join(work, "windows_rt.o")]
        compile_c(cpu, "windows_rt.c", inputs[0])
        for i, (dll, rows) in enumerate(sorted(by_dll.items())):
            path = os.path.join(work, str(i))
            with open(path + ".def", "w", encoding="utf-8", newline="\n") as f:
                f.write(f'LIBRARY "{dll}"\nEXPORTS\n' + "".join(f"  {r}\n" for r in sorted(rows)))
            run(["llvm-lib", f"/def:{path}.def", f"/machine:{folder}", f"/out:{path}.lib"])
            inputs.append(path + ".lib")
        run(["llvm-lib", f"/machine:{folder}", f"/out:{made}", *inputs])
    got = {name: (dll, row) for name, dll, row in imports(made, machine)}
    if got != want:
        wrong = sorted(set(want.items()) ^ set(got.items()))
        raise SystemExit(f"{made}: {len(wrong)} name(s) differ from the SDK, for example {wrong[:4]}")
