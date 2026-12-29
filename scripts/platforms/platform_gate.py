"""platform_gate.py — Windows 以外の OS・CPU で arrow が動くかを数える（full_compile_plan.md 7-1・目標 4 の試験）。

    python3 scripts/platforms/platform_gate.py --bin target/release                 # 全部
    python3 scripts/platforms/platform_gate.py --bin ~/arrow/bin --parts gate       # gate/ のテストだけ
    python3 scripts/platforms/platform_gate.py --bin ~/arrow/bin --only '^lang/' --list-failed 50

目標 5（別の OS・CPU 向けに作る・8-1）の試験は、目標 1・2 を 2 つに分ける。作る側はどの OS・CPU でもよい:
    python3 scripts/platforms/platform_gate.py --bin target/release --make <新しいフォルダ> --target linux-aarch64   # 作る側
    python3 scripts/platforms/platform_gate.py --bin ~/arrow/bin --made <そのフォルダ> --parts goal1,goal2             # 相手の機械

見るもの（`--parts`・既定は全部）:
  arcs   gate/arc_modules.txt のモジュールを、この機械の arrow で `--compile` する（ほかの部分の前に要る）
  gate   gate/ のテスト: 正常系は exit 0 で診断 0 件、`_error` / `_warning` は `# expect:` のとおり（scripts/gate_judge.ps1 と同じ規則）
  cli    `--compile`・`--standalone` などが、だめな引数と足りない部品を断るか（cli_errors.py・一覧は gate/cli/build_errors.txt）
  goal1  正常系のうち外部言語が Python だけのものまでを `--standalone` でビルドし、ソースを消し、環境を絞って走らせ、
         `arrow <テスト>.ar` と exit・stdout・stderr が同じか（scripts/standalone_gate.ps1 と同じ規則）
  goal2  同じことを `--standalone-exe`（1 つの exe）で

- Python 3.8 以降の標準ライブラリだけで動く（Linux・macOS・Windows）。Windows の「毎回」のゲートは今までどおり scripts/gates_every_time.ps1。
- 外部言語のテストは、その言語の道具がこの機械に無ければ飛ばし、理由ごとに数える（黙って通さない）。
- 最後の行: `PLATFORM-GATE (<OS>-<CPU>): arcs a/b, gate c/d, cli e/f, goal1 g/h, goal2 i/j`。落ちたものがあれば exit 1（KNOWN は除く）。
- 結果の一覧は `--out`（既定 target/platform_gate）の report_<部分>.txt。
"""
import argparse
import collections
import concurrent.futures
import json
import os
import platform
import re
import shutil
import signal
import struct
import subprocess
import sys
import sysconfig
import tempfile
import time

import cli_errors
import made_programs

REPO = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
GATE = os.path.join(REPO, "gate")
WINDOWS = os.name == "nt"
# gate/ に入っている C と C# のライブラリが動く機械
WINDOWS_X64 = WINDOWS and platform.machine().lower() in ("amd64", "x86_64")
EXE = ".exe" if WINDOWS else ""
STAGES = ("parse", "expand", "static", "warning", "runtime")
FOREIGN = {"py": "py", "py-int": "py", "rs": "rs", "cs-dll": "cs", "cs-proc": "cs", "js-proc": "js", "cpp-dll": "cpp", "cpp-lib": "cpp"}
ARROW_TAGS = {"ar", "tl", "arc", "tlc", "lang"}
# 落ちると分かっているもの（部分, テスト）→ 理由
KNOWN_COMPILED = {
    "lang/functions/recursion_limit.ar": "a compiled program has no recursion limit (full_compile_log.md 3-6)",
    "async/async_deep_values.ar": "a compiled program has no recursion limit (full_compile_log.md 3-6)",
    "ffi/py_int_refcount.ar": "a compiled nested call holds one Python reference less than CPython (open_bugs.md #23, 2026-12-28)",
}
KNOWN = {(part, test): why for part in ("goal1", "goal2") for test, why in KNOWN_COMPILED.items()}
# Windows 以外の OS のプログラムだけ（作る所で断る）
KNOWN_NO_SUFFIX = {
    ("goal1", "lang/dependent/modules.ar"): "an exe has no suffix there, so a program named 'modules' cannot be next to its folder modules/ (an error says so)",
}
if not WINDOWS:
    KNOWN.update(KNOWN_NO_SUFFIX)
# この OS では確かめられないもの（sys.platform, テスト）→ 理由
NOT_HERE = {
    ("linux", "ffi/cpp_os_mismatch_error.ar"): "the test names linux as the other OS",
}
# どの Linux の配布にもある共有ライブラリ（glibc と libgcc_s）。ほかに頼っていれば DEPS にする
SYSTEM_SO = re.compile(r"^(libc|libm|libdl|libpthread|librt|libgcc_s)\.so\.\d+$|^ld-linux.*\.so\.\d+$|^linux-vdso"
                       # Windows: C ランタイムは OS に入っている UCRT（api-ms-win-crt-*）だけ。VCRUNTIME140.dll（再頒布可能パッケージ）と python312.dll は無いこと
                       r"|^(kernel32|ntdll|advapi32|bcrypt|bcryptprimitives|dbghelp|psapi|shell32|user32|userenv|ws2_32|api-ms-win-[a-z0-9-]+)\.dll$")


def read(path):
    try:
        with open(path, "rb") as f:
            return f.read().decode("utf-8", "replace").replace("\r\n", "\n")
    except FileNotFoundError:
        return ""


def one_line(text, limit=300):
    return re.sub(r"\s+", " ", re.sub(r"\x1b\[[0-9;]*m", "", text)).strip()[:limit]


Run = collections.namedtuple("Run", "exit timed_out out err ms")


def run(cmd, cwd, stem, env=None, timeout=60):
    """1 つ走らせて、標準出力とエラーを <stem>.out / .err に落とす。時間切れは子の木ごと止める"""
    start = time.time()
    with open(stem + ".out", "wb") as out, open(stem + ".err", "wb") as err:
        try:
            p = subprocess.Popen(cmd, cwd=cwd, env=env, stdin=subprocess.DEVNULL, stdout=out, stderr=err, start_new_session=not WINDOWS)
        except OSError as e:
            # 起動できないファイル（違う OS・CPU 向けなど）。シェルと同じ 126 にする
            err.write(f"cannot start: {e}".encode())
            return Run(126, False, stem + ".out", stem + ".err", 0)
        timed_out = False
        try:
            p.wait(timeout)
        except subprocess.TimeoutExpired:
            timed_out = True
            if WINDOWS:
                subprocess.run(["taskkill", "/T", "/F", "/PID", str(p.pid)], capture_output=True)
            else:
                os.killpg(p.pid, signal.SIGKILL)
            p.wait()
    return Run(None if timed_out else p.returncode, timed_out, stem + ".out", stem + ".err", int((time.time() - start) * 1000))


def parallel(items, jobs, work):
    with concurrent.futures.ThreadPoolExecutor(jobs) as pool:
        return list(pool.map(work, items))


# ── テストの選び方（scripts/gate_judge.ps1 の Get-GateTestFiles）─────────────────────


def test_files():
    found = []
    for base, dirs, files in os.walk(GATE):
        dirs.sort()
        rel_dir = os.path.relpath(base, GATE).replace(os.sep, "/")
        parts = [] if rel_dir == "." else rel_dir.split("/")
        if "lib" in parts or any(p.endswith("_mods") for p in parts) or parts[:1] == ["debugger"]:
            continue
        # ffi/ と modules/ は直下だけ（`_tests` で終わるフォルダは走らせる）
        if parts[:1] in (["ffi"], ["modules"]) and len(parts) > 1 and not (len(parts) == 2 and parts[1].endswith("_tests")):
            continue
        found += [(rel_dir + "/" + f if parts else f) for f in sorted(files) if f.endswith(".ar")]
    return found


def first_line_env(path):
    m = re.match(r"# env: (\w+)=(\S+)$", read(path).split("\n", 1)[0])
    return {m.group(1): m.group(2)} if m else {}


def import_tags(rel, seen=None):
    """テストのファイルと、そこから届く Arrow のモジュールが書く `import[..]` のタグ（文字の上だけで見る。`_error` のテストに使う）"""
    seen = set() if seen is None else seen
    path = os.path.join(GATE, rel)
    if path in seen or not os.path.isfile(path):
        return set()
    seen.add(path)
    text = read(path)
    tags = set(re.findall(r"^\s*(?:from\s+\S+\s+)?import\[([a-z-]+)\]", text, re.M))
    for dots, name in re.findall(r"^\s*(?:from|import)\s+(\.*)([\w.]*)", text, re.M):
        base = os.path.dirname(path)
        for _ in range(len(dots) - 1):
            base = os.path.dirname(base)
        tags |= import_tags(os.path.relpath(os.path.join(base, *name.split(".")) + ".ar", GATE), seen)
    return tags


def group_of(tags, text):
    groups = {FOREIGN[t] for t in tags if t in FOREIGN}
    unknown = [t for t in tags if t not in FOREIGN and t not in ARROW_TAGS]
    if unknown:
        raise SystemExit(f"unknown import tag(s): {unknown} (add them to FOREIGN or ARROW_TAGS)")
    # `=> py_list[int]` などは `import[py]` が無くても CPython のオブジェクトを作る
    if re.search(r"\bpy_(list|dict|set)\b", text):
        groups.add("py")
    return groups


def write_config(folder=REPO):
    """JS と C++ の import のテストが使う設定。`folder` に ar_config.json（リポジトリでは開発機の設定）が無いときだけ、要る所だけを書く"""
    path = os.path.join(folder, "ar_config.json")
    if not os.path.exists(path):
        with open(path, "w", encoding="utf-8") as f:
            json.dump({"javascript": {"node_path": "node", "bridge_script": "bridge/js_bridge.cjs", "bridge_root": "."},
                       # あるときだけ、ヘッダが取り込むヘッダも読む（docs/grammar/09_imports.md）
                       "cpp": {"precompile_macros": ["ARROW_GATE"]}}, f)


CC, CXX = ("clang", "cc", "gcc"), ("clang++", "c++", "g++")


def find_tool(names):
    return next((n for n in names if shutil.which(n)), None)


def build_c_probes():
    """C / C++ の import のテストが使うライブラリを、gate/ の C のソースからこの機械で作る（Windows のものは gate/ にある）"""
    d = os.path.join(GATE, "ffi", "test_modules")
    if WINDOWS:
        for cmd in ("clang -O2 -shared -fms-runtime-lib=dll -o ffi_probe.dll ffi_probe.c -Wl,/DEF:ffi_probe.def -Wl,/NOIMPLIB",
                    "clang -O2 -c -fms-runtime-lib=dll -o ffi_probe.obj ffi_probe.c", "llvm-lib /nologo /OUT:ffi_probe_x64.lib ffi_probe.obj",
                    "clang -O2 -c -fms-runtime-lib=dll -o vec_math.obj vec_math.c", "llvm-lib /nologo /OUT:vec_math_x64.lib vec_math.obj"):
            subprocess.run(cmd.split(), cwd=d, check=True)
        return
    cc, ar = find_tool(CC), find_tool(("ar", "llvm-ar", "llvm-ar-18"))
    shared = "dylib" if sys.platform == "darwin" else "so"
    subprocess.run([cc, "-O2", "-fPIC", "-shared", "-o", f"libffi_probe.{shared}", "ffi_probe.c", "-lm"], cwd=d, check=True)
    for stem in ("ffi_probe", "vec_math"):
        subprocess.run([cc, "-O2", "-fPIC", "-c", "-o", f"{stem}.o", f"{stem}.c"], cwd=d, check=True)
        subprocess.run([ar, "rcs", f"lib{stem}.a", f"{stem}.o"], cwd=d, check=True)
        os.remove(os.path.join(d, f"{stem}.o"))


def build_cs_probes():
    """C# の import のテストが使うホスト（cs-proc）とライブラリ（cs-dll・NativeAOT）を、この機械の .NET SDK で作る"""
    cpu = {"x86_64": "x64", "amd64": "x64", "aarch64": "arm64", "arm64": "arm64"}[platform.machine().lower()]
    rid = {"linux": "linux", "darwin": "osx", "win32": "win"}[sys.platform] + "-" + cpu
    lib = {"linux": "so", "darwin": "dylib", "win32": "dll"}[sys.platform]
    work = tempfile.mkdtemp(prefix="arrow_cs_")
    env = dict(os.environ, DOTNET_CLI_TELEMETRY_OPTOUT="1", DOTNET_NOLOGO="1", DOTNET_SKIP_FIRST_TIME_EXPERIENCE="1")
    # 作ったホストは .NET の実行環境を OS の決まった場所に探す。ほかの場所に入れた .NET（GitHub の macOS の実行機など）は、場所を伝える
    if not WINDOWS:
        os.environ.setdefault("DOTNET_ROOT", os.path.dirname(os.path.realpath(shutil.which("dotnet"))))
    # gate/ にある obj/ と bin/ は Windows x86-64 のものなので、ソースだけを写して作る
    names = ("cs_probe", "cs_proc_test", "cs_interop_test")
    for d in names:
        shutil.copytree(os.path.join(GATE, "ffi", d), os.path.join(work, "gate", "ffi", d), ignore=shutil.ignore_patterns("bin", "obj", "*.dll", "*.exe"))
    shutil.copytree(os.path.join(REPO, "bridge"), os.path.join(work, "bridge"))
    for d, project, verb in (("cs_probe", "cs_probe", "build"), ("cs_interop_test", "ArrowBridge", "publish")):
        out = os.path.join(work, "out_" + d)
        cmd = ["dotnet", verb, project + ".csproj", "-c", "Release", "-nologo", "-v", "q", "-o", out] + (["-r", rid] if verb == "publish" else [])
        r = subprocess.run(cmd, cwd=os.path.join(work, "gate", "ffi", d), env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        if r.returncode != 0:
            raise SystemExit(f"cannot build {d}: " + r.stdout.decode("utf-8", "replace")[-1500:])
        to = os.path.join(GATE, "ffi", d)
        if verb == "build":
            for f in (project + EXE, project + ".dll", project + ".runtimeconfig.json"):
                shutil.copy2(os.path.join(out, f), to)
        else:
            shutil.copy2(os.path.join(out, f"{project}.{lib}"), os.path.join(to, f"{project}_native.{lib}"))
    shutil.rmtree(work, ignore_errors=True)


def missing_tools():
    """この機械で走らせられない外部言語 → 理由"""
    why = {}
    if not (shutil.which("python3") or shutil.which("python") or shutil.which("py")):
        why["py"] = "no Python"
    if not shutil.which("node"):
        why["js"] = "no node"
    if not shutil.which("cargo"):
        why["rs"] = "no cargo"
    if not WINDOWS_X64 and not shutil.which("dotnet"):
        why["cs"] = "no .NET SDK (the C# binaries in gate/ are for Windows x86-64)"
    if not WINDOWS and not (find_tool(CC) and find_tool(CXX)):
        why["cpp"] = "no C / C++ compiler"
    elif not shutil.which("rustc"):
        why["cpp"] = "no rustc (import[cpp-dll] / import[cpp-lib] build a small Rust library)"
    return why


# ── 判定（scripts/gate_judge.ps1 の Read-GateExpectations / Test-GateResult）──────────


def read_diags(path):
    if not os.path.exists(path):
        return None
    return [json.loads(line) for line in read(path).split("\n") if line.strip()]


def read_expectations(path):
    items, errors, frames = [], [], None
    for n, line in enumerate(read(path).split("\n"), 1):
        m = re.match(r"#\s*expect-frames:\s*(.*)$", line)
        if m:
            frames = m.group(1).split()
            continue
        m = re.search(r"#\s*expect(-file)?:\s*(.*)$", line)
        if not m:
            continue
        for part in m.group(2).split(";"):
            q = re.match(r'(\w+)\s+(-|[A-Za-z_][\w.]*)(?:\s+"([^"]*)")?$', part.strip())
            if not q or q.group(1) not in STAGES:
                errors.append(f"line {n}: cannot read the expectation '{part.strip()}'")
                continue
            items.append({"stage": q.group(1), "kind": None if q.group(2) == "-" else q.group(2), "line": None if m.group(1) else n, "frag": q.group(3), "src": n})
    return items, errors, frames


def diag_line(d, path):
    """診断の行を、テストのファイルの中の行にする（別のファイルなら None）。実行時のエラーはいちばん内側の枠の行"""
    here = os.path.dirname(path)

    def same(f):
        return bool(f) and os.path.normcase(os.path.realpath(os.path.join(here, f))) == os.path.normcase(os.path.realpath(path))

    if d.get("stage") == "runtime":
        for fr in reversed(d.get("frames") or []):
            if fr.get("line") is not None and same(fr.get("file")):
                return int(fr["line"])
    if d.get("line") is not None and same(d.get("file")):
        return int(d["line"])
    return None


def judge(rel, r, diag_path):
    """落ちた理由の一覧（空なら合格）"""
    path = os.path.join(GATE, rel)
    if r.timed_out:
        return ["timed out"]
    diags = read_diags(diag_path)
    if diags is None:
        tail = [x for x in read(r.err).split("\n") if x.strip()][-2:]
        return [f"exit {r.exit} and no diagnostic file: {one_line(' | '.join(tail))}"]
    items, why, frames = read_expectations(path)
    if re.search(r"Warning: compiled module .* is out of date", read(r.err)):
        why.append("a compiled module (.arc) was out of date")
    if "VmForceError:" in read(r.err):
        why.append("VmForceError")
    stem = os.path.splitext(os.path.basename(rel))[0]
    warn_only = bool(items) and all(x["stage"] == "warning" for x in items)
    if stem.endswith(("_error", "_warning")) and not items:
        why.append("the name says an error or a warning, but there is no expectation")
    show = lambda d: f"{d.get('stage')} {d.get('kind') or '-'} at line {diag_line(d, path)}: {one_line(str(d.get('message')))}"
    if not items:
        why += [show(d) for d in diags]
        if r.exit != 0 and not diags:
            why.append(f"exit {r.exit} without a diagnostic: {one_line(read(r.err)[-300:])}")
        return why
    if warn_only and r.exit != 0:
        why.append(f"exit {r.exit}: a test that expects only warnings must run to the end")
    if not warn_only and r.exit == 0:
        why.append("exit 0: the forbidden code was accepted")
    left = list(diags)
    for x in sorted(items, key=lambda x: (x["frag"] is None, x["src"])):
        hit = next((d for d in left if d.get("stage") == x["stage"] and (d.get("kind") or None) == x["kind"] and diag_line(d, path) == x["line"]
                    and (x["frag"] is None or x["frag"] in str(d.get("message")))), None)
        if hit is None:
            why.append(f"missing: {x['stage']} {x['kind'] or '-'} {x['frag'] or ''} at line {x['line']}")
        else:
            left.remove(hit)
    why += ["unexpected: " + show(d) for d in left]
    if frames is not None:
        rt = [d for d in diags if d.get("stage") == "runtime"]
        got = [f"{f.get('fn')}:{f.get('line')}" for f in (rt[0].get("frames") or [])] if len(rt) == 1 else None
        if got != frames:
            why.append(f"frames differ: expected {frames}, got {got}")
    return why


# ── 各部分 ─────────────────────────────────────────────────────────────


class Gate:
    def __init__(self, a):
        self.a = a
        self.exe = os.path.join(os.path.abspath(os.path.expanduser(a.bin)), "arrow" + EXE)
        if not os.path.isfile(self.exe):
            raise SystemExit(f"no {self.exe}")
        self.out = os.path.abspath(a.out)
        os.makedirs(self.out, exist_ok=True)
        self.logs = tempfile.mkdtemp(prefix="arrow_platform_gate_")
        self.missing = missing_tools()
        self.failed = False
        self.summary = []

    def report(self, part, results, skipped=()):
        """results: [(テスト, 理由の一覧)]"""
        bad = [(t, w) for t, w in results if w]
        known = [t for t, _ in bad if (part, t) in KNOWN]
        lines = [f"{'KNOWN' if t in known else 'FAIL' if w else 'PASS'}\t{t}" + "".join("\n    " + x for x in w) for t, w in results]
        lines += [f"SKIPPED\t{t}\t{why}" for t, why in skipped]
        with open(os.path.join(self.out, f"report_{part}.txt"), "w", encoding="utf-8") as f:
            f.write("\n".join(lines) + "\n")
        for t, w in [(t, w) for t, w in bad if t not in known][: self.a.list_failed]:
            print(f"FAIL  {part}  {t}")
            for x in w[:3]:
                print(f"      {x[:400]}")
        if len(bad) > len(known):
            self.failed = True
        note = f" ({len(known)} known)" if known else ""
        self.summary.append(f"{part} {len(results) - len(bad)}/{len(results)}{note}")
        for why, n in collections.Counter(why for _, why in skipped).items():
            print(f"  {part}: skipped {n} test(s): {why}")
        print(f"  {self.summary[-1]}  [{self.lap():.0f} s]", flush=True)

    def lap(self):
        now = time.time()
        t, self.t0 = now - getattr(self, "t0", now), now
        return t

    def files(self):
        """ビルドしたファイルそのもの（macOS だけ・`python_data_refs`）"""
        names = [f for f in ("arrow", "libarrow_runtime.dylib", "arrow_launcher", "arrow_standalone") if os.path.isfile(os.path.join(self.a.bin, f))]
        self.report("files", [(f, python_data_refs(os.path.join(self.a.bin, f))) for f in names], [])

    def arcs(self):
        items = [line.split(None, 1) for line in read(os.path.join(GATE, "arc_modules.txt")).split("\n") if line.strip() and not line.startswith("#")]
        items = [(mode, rel.strip()) for mode, rel in items]
        skipped = []

        def build(item):
            mode, rel = item
            stem = os.path.join(self.logs, "arc_" + re.sub(r"\W", "_", rel))
            r = run([self.exe, "--compile", os.path.join(REPO, *rel.split("/"))], REPO, stem, timeout=300)
            if r.exit != 0:
                return [f"exit {r.exit}: {one_line(' | '.join((read(r.out) + read(r.err)).strip().split(chr(10))[-3:]))}"]
            with open(os.path.join(REPO, *os.path.splitext(rel)[0].split("/")) + ".arc", "rb") as f:
                version = struct.unpack("<4xI", f.read(8))[0]
            return ["no machine code (is clang on PATH?)"] if mode == "native" and version == 0 else []

        todo = []
        for mode, rel in items:
            groups = group_of(import_tags(rel[len("gate/"):]), "")
            why = next((self.missing[g] for g in sorted(groups) if g in self.missing), None)
            if why:
                skipped.append((rel, why))
            elif mode != "optional" and not (self.a.only and self.a.fast_arcs):
                todo.append((mode, rel))
        results = parallel(todo, self.a.jobs, build)
        self.report("arcs", [(rel, w) for (_, rel), w in zip(todo, results)], skipped)

    def tests(self, normal_only=False):
        """(走らせるもの → 言語の組, 飛ばすもの)"""
        chosen, skipped = {}, []
        for rel in test_files():
            if self.a.only and not re.search(self.a.only, rel):
                continue
            if normal_only and rel.endswith("_error.ar"):
                continue
            groups = group_of(import_tags(rel), read(os.path.join(GATE, rel)))
            why = next((self.missing[g] for g in sorted(groups) if g in self.missing), NOT_HERE.get((sys.platform, rel)))
            if why:
                skipped.append((rel, why))
            else:
                chosen[rel] = groups
        return chosen, skipped

    def run_test(self, rel):
        path = os.path.join(GATE, *rel.split("/"))
        stem = os.path.join(self.logs, "gate_" + re.sub(r"\W", "_", rel))
        diag = stem + ".diag"
        if os.path.exists(diag):
            os.remove(diag)
        env = dict(os.environ, AR_DIAG_OUT=diag, **first_line_env(path))
        return run([self.exe, path], os.path.dirname(path), stem, env, self.a.timeout), diag

    def gate(self):
        chosen, skipped = self.tests()
        if not WINDOWS_X64 and any("cpp" in groups for groups in chosen.values()):
            build_c_probes()
        if not WINDOWS_X64 and any("cs" in groups for groups in chosen.values()):
            build_cs_probes()
        if any(groups & {"js", "cpp"} for groups in chosen.values()):
            write_config()
        # `import[cpp-lib]` は同じ中継ライブラリを作るので、先に 1 本ずつ走らせる
        serial = [r for r in chosen if "import[cpp-lib]" in read(os.path.join(GATE, r))]
        rest = [r for r in chosen if r not in serial]
        self.ref = dict(zip(serial, [self.run_test(r) for r in serial]))
        self.ref.update(zip(rest, parallel(rest, self.a.jobs, self.run_test)))
        self.report("gate", [(r, judge(r, *self.ref[r])) for r in chosen], skipped)

    def cli(self):
        self.report("cli", cli_errors.run_cases(self.exe))

    def make(self, n):
        """目標 n のプログラムを相手 `--target` 向けに作り、`--make` のフォルダに置く（判定はしない・8-1）"""
        part = f"goal{n}"
        # 相手の機械で飛ばすものは相手の側で決めるので、この機械の道具によらず全部作る
        chosen = [r for r in test_files() if not r.endswith("_error.ar") and not (self.a.only and not re.search(self.a.only, r))]
        chosen = [r for r in chosen if group_of(import_tags(r), read(os.path.join(GATE, r))) <= {"py"}]
        writer = made_programs.Writer(self.a.make, part, HERE, self.a.target)
        base = tempfile.mkdtemp(prefix=f"arrow_make{n}_")
        try:
            src = os.path.join(base, "src", "gate")
            copy_gate(src)
            Program.prepare(self, base, src, n)

            def one(item):
                p = Program(*item)
                r = p.compile()
                writer.add(p.rel, p.text, r.exit, read(r.out), read(r.err), p.dir)
                shutil.rmtree(p.dir, ignore_errors=True)
                return r.exit == 0

            made = parallel(list(enumerate(chosen)), self.a.jobs, one)
        finally:
            shutil.rmtree(base, ignore_errors=True)
        writer.close()
        to_windows = self.a.target.startswith("windows-") if self.a.target else WINDOWS
        bad = [r for r, ok in zip(chosen, made) if not ok]
        known = [r for r in bad if not to_windows and (part, r) in KNOWN_NO_SUFFIX]
        for r in [r for r in bad if r not in known][: self.a.list_failed]:
            print(f"NOT MADE  {part}  {r}  {one_line(writer.programs[r]['err'].strip()[-300:])}")
        self.failed |= len(bad) > len(known)
        self.summary.append(f"{part} {sum(made)}/{len(made)}" + (f" ({len(known)} known)" if known else ""))
        print(f"  {self.summary[-1]}  [{self.lap():.0f} s]", flush=True)

    def goal(self, n):
        part = f"goal{n}"
        made = made_programs.Reader(self.a.made, part) if self.a.made else None
        if made:
            print(f"  {part}: made on {made.made_on} for {made.target or 'itself'}")
        chosen, skipped = self.tests(normal_only=True)
        chosen = [r for r, groups in chosen.items() if groups <= {"py"}]
        ref = getattr(self, "ref", {})
        todo = [r for r in chosen if r not in ref]
        ref.update(zip(todo, parallel(todo, self.a.jobs, self.run_test)))
        self.ref = ref
        bad_ref = [r for r in chosen if judge(r, *ref[r])]
        base = tempfile.mkdtemp(prefix=f"arrow_{part}_")
        try:
            src = os.path.join(base, "src", "gate")
            copy_gate(src)
            Program.prepare(self, base, src, n, made)
            programs = [Program(i, r) for i, r in enumerate(chosen) if r not in bad_ref]
            # 全部を一度に置くと数 GB になるので、少しずつ作り、走らせて消す。走らせる間は、元のソースを別の場所へどける
            away = tempfile.mkdtemp(prefix="arrow_away_")
            for at in range(0, len(programs), 96):
                part_of = programs[at:at + 96]
                parallel(part_of, self.a.jobs, lambda p: p.build())
                os.rename(os.path.join(base, "src"), os.path.join(away, "src"))
                for p in part_of:
                    p.make_data()
                # 1 つの Python のテストの 2 回（Python のある環境と無い環境）は同じ作業ディレクトリを使うので、同時に走らせない
                parallel(part_of, self.a.jobs, lambda p: p.run(ref[p.rel][0]))
                parallel([p for p in part_of if p.uses_python], self.a.jobs, lambda p: p.run_without_python())
                os.rename(os.path.join(away, "src"), os.path.join(base, "src"))
                for p in part_of if not self.a.keep else []:
                    shutil.rmtree(p.dir, ignore_errors=True)
            shutil.rmtree(away, ignore_errors=True)
        finally:
            if not self.a.keep:
                shutil.rmtree(base, ignore_errors=True)
            else:
                print("  kept", base)
        results = [(p.rel, p.why) for p in programs] + [(r, ["the reference run (arrow <test>.ar) fails; see report_gate.txt"]) for r in bad_ref]
        self.report(part, sorted(results), skipped)


# ── 目標 1・2（scripts/standalone_gate.ps1）──────────────────────────────────────

HERE = f"{platform.system().lower()}-{platform.machine().lower()}"


def copy_gate(to):
    """コンパイルする元のソース（外部言語の中継のキャッシュを除く）"""
    shutil.copytree(GATE, to, ignore=shutil.ignore_patterns("_tmp_*", "ar_*.dll", "ar_*.so", "ar_*.dylib", "ar_*.syms", "ar_*_shim.*"))


def needed_dlls(data):
    """Windows の DLL・exe が起動のときに読む DLL の名前（小文字。初めて使うときに読むものは入らない）"""
    pe, = struct.unpack_from("<I", data, 60)
    sections, optional = struct.unpack_from("<H", data, pe + 6)[0], struct.unpack_from("<H", data, pe + 20)[0]
    table, = struct.unpack_from("<I", data, pe + 24 + 112 + 8)
    rows = [struct.unpack_from("<IIII", data, pe + 24 + optional + 40 * i + 8) for i in range(sections)]
    at = lambda rva: next(rva - va + raw for size, va, raw_size, raw in rows if va <= rva < va + max(size, raw_size))
    found, pos = [], at(table) if table else None
    while pos is not None and (name := struct.unpack_from("<I", data, pos + 12)[0]):
        found.append(data[at(name):data.index(b"\0", at(name))].decode().lower())
        pos += 20
    return found


def needed_libraries(data):
    """共有ライブラリ・実行ファイルの先頭の ELF が頼る名前（DT_NEEDED）と、PE の DLL の名前。どちらでもなければ None"""
    if data[:2] == b"MZ":
        return needed_dlls(data)
    if data[:4] != b"\x7fELF" or data[4] != 2 or data[5] != 1:
        return None
    phoff, = struct.unpack_from("<Q", data, 32)
    phentsize, phnum = struct.unpack_from("<HH", data, 54)
    loads, dyn = [], None
    for i in range(phnum):
        kind, _, off, va, _, size = struct.unpack_from("<IIQQQQ", data, phoff + i * phentsize)
        if kind == 1:
            loads.append((va, off, size))
        elif kind == 2:
            dyn = (off, size)
    if dyn is None:
        return []
    entries = [struct.unpack_from("<qQ", data, dyn[0] + k) for k in range(0, dyn[1], 16)]
    strtab = next((v for t, v in entries if t == 5), None)
    at = next(off + strtab - va for va, off, size in loads if va <= strtab < va + size)
    return [data[at + v:data.index(b"\0", at + v)].decode() for t, v in entries if t == 1]


def python_data_refs(path):
    """macOS: `path` の頼るライブラリが OS のものだけか（Python は初めて使うときに読む）と、CPython のデータへの参照が、読んだ後に直せる番地の表
    （__got）にだけあるか（full_compile_plan.md 7-10・`py_interop/dll.rs`）。だめな所の一覧を返す"""
    if sys.platform != "darwin":
        return []
    ask = lambda *cmd: subprocess.run([*cmd, path], stdout=subprocess.PIPE, stderr=subprocess.STDOUT, timeout=120).stdout.decode("utf-8", "replace")
    libs = [line.split(" (compat")[0].strip() for line in ask("otool", "-L").split("\n") if " (compat" in line]
    bad = [f"DEPS: {os.path.basename(path)} needs {lib}" for lib in libs
           if not lib.startswith(("/usr/lib/", "/System/", "/arrow/")) and os.path.basename(lib) != os.path.basename(path)]
    refs = [line.strip() for line in ask("xcrun", "dyld_info", "-fixups").split("\n") if "python-is-loaded" in line]
    if "/arrow/python-is-loaded-on-first-use.dylib" in libs and not refs:
        bad.append(f"DEPS: cannot list the Python data {os.path.basename(path)} uses (dyld_info)")
    return bad + [f"DEPS: {os.path.basename(path)} uses Python's data outside __got: {line}" for line in refs if "__got" not in line][:3]


RUN_LINE = re.compile(r"^(VM-RUN|FRONT-RUN)\t(\w+)\t(\w+)\t(.*)\n?", re.M)


def clean_stderr(text):
    """VM と解析器が動いた所の行と、静的な警告（`Warning: …` から空行まで）を除く"""
    out, in_warning = [], False
    for line in RUN_LINE.sub("", text).split("\n"):
        if line.startswith("Warning: ") and not line.startswith("Warning: compiled module"):
            in_warning = True
            continue
        if in_warning:
            in_warning = line != ""
            continue
        out.append(line)
    return out


def drop_source_lines(lines):
    """トレースバックの枠に続くソースの行（空白 4 つで始まる行）を除く（配るものにソースが無いので出ない・D-22）"""
    out, in_frame = [], False
    for line in lines:
        if re.match(r'  File ".*", (line \d+, col \d+, )?in ', line):
            in_frame = True
        elif in_frame and line.startswith("    "):
            continue
        else:
            in_frame = False
        out.append(line)
    return out


def module_source(prefix, module):
    """ビルドの表示のモジュールのソース。付属の標準ライブラリは入口のフォルダの `std_lib` として並ぶが、ソースは arrow の隣（リポジトリの直下）にある"""
    path = os.path.join(GATE, prefix + module)
    library = re.search(r"(?:^|/)(std_lib/.+)$", module)
    return os.path.join(REPO, library.group(1)) if library and not os.path.isfile(path) else path


def source_lines(path):
    """元のソースが残っていないかを探すための行（短い行と、文字列の中の行は見ない）"""
    found, in_string = set(), False
    for raw in read(path).split("\n"):
        quotes = len(re.findall(r'"""|\'\'\'', raw))
        was, in_string = in_string, in_string ^ (quotes % 2 == 1)
        t = raw.strip()
        if was or quotes:
            continue
        if t.startswith("#"):
            if len(t) >= 12:
                found.add(t)
        elif len(t) >= 24 and " " in t and not re.match(r"[a-zA-Z]?[\"']", t):
            found.add(t)
    return found


def without_python_files(data):
    """1 つの exe（目標 2）から、後ろの束（src/bundle.rs）に入れて配る Python のファイルを除いたもの"""
    if data[-8:] != b"ARBUNDLE":
        raise ValueError("the exe has no bundle")
    end = len(data) - 16
    start = end - struct.unpack_from("<Q", data, end)[0]
    parts, at = [data[:start]], start + 12
    for _ in range(struct.unpack_from("<I", data, start + 8)[0]):
        n, = struct.unpack_from("<I", data, at)
        name = data[at + 4:at + 4 + n]
        size, = struct.unpack_from("<Q", data, at + 4 + n)
        at += 12 + n
        if not name.endswith((b".py", b".pyi")):
            parts.append(data[at:at + size])
        at += size
    return b"\0".join(parts)


class Program:
    """1 つのテストを単独で動く形にしたもの"""

    @classmethod
    def prepare(cls, gate, base, src, n, made=None):
        cls.g, cls.base, cls.src, cls.n, cls.made = gate, base, src, n, made
        cls.data_dirs = {}
        rt = os.path.join(os.path.dirname(gate.exe), "arrow_standalone_rt.lib" if WINDOWS else "libarrow_standalone_rt.a")
        cls.runtime = open(rt, "rb").read() if n == 2 and os.path.exists(rt) else b""

    def __init__(self, i, rel):
        self.rel, self.why = rel, []
        self.stem = os.path.splitext(os.path.basename(rel))[0]
        self.dir = os.path.join(self.base, "out", f"{i:04}")
        self.exe = os.path.join(self.dir, self.stem + EXE)
        self.text = read(os.path.join(GATE, rel))
        self.uses_python = "py" in group_of(import_tags(rel), self.text)
        os.makedirs(self.dir)

    def compile(self):
        path = os.path.join(self.src, *self.rel.split("/"))
        flag = "--standalone" if self.n == 1 else "--standalone-exe"
        target = ["--target", self.g.a.target] if self.g.a.target else []
        return run([self.g.exe, flag, path, "-o", self.dir, *target], os.path.dirname(path), self.dir + ".build",
                   dict(os.environ, **first_line_env(path)), 600)

    def build(self):
        if self.made:
            bad, code, out, self.built_err = self.made.unpack(self.rel, self.text, self.dir)
            if bad:
                self.ok = False
                self.why.append(f"MADE: {bad}")
                return
            # 作る側が Windows なら、実行できる印は付かない
            if os.path.isfile(self.exe):
                os.chmod(self.exe, 0o755)
        else:
            r = self.compile()
            code, out, self.built_err = r.exit, read(r.out), read(r.err)
        self.ok = code == 0 and os.path.isfile(self.exe)
        if not self.ok:
            lines = [x for x in self.built_err.split("\n") if x.strip()]
            # リンクの失敗は、足りない名前（`error: undefined symbol`）が末尾より前にある
            tail = [x for x in lines[:-3] if "error: " in x][:2] + lines[-3:]
            tail = tail if code != 0 else [f"no program {os.path.basename(self.exe)}; the folder has {', '.join(sorted(os.listdir(self.dir)))}"]
            self.why.append(f"BUILD: exit {code}: {one_line(' | '.join(tail), 600)}")
            return
        self.check_files(out)

    def check_files(self, build_out):
        files = [os.path.join(b, f) for b, _, fs in os.walk(self.dir) for f in fs]
        names = {os.path.basename(f) for f in files}
        deny = {".ar"} if self.uses_python else {".ar", ".py", ".pyi", ".pyd"}
        self.why += [f"FILES: the folder has {os.path.basename(f)}" for f in files if os.path.splitext(f)[1] in deny or os.path.basename(f) == "arrow" + EXE]
        if self.n == 2 and len(files) != 1:
            self.why.append(f"FILES: goal 2 needs exactly one file; the folder has {len(files)}")
        # 元のソースの行が残っていないか
        mods = [m.replace("\\", "/") + ".ar" for m in re.findall(r"^Compiled : (.+?)\.arc?(?: \(\d+ function\(s\)\))?$", build_out, re.M)]
        mods = [m.split("/modules/", 1)[-1] for m in mods]
        entry = re.search(r"^Entry    : (.+?)\.arc?$", build_out, re.M)
        entry = entry and entry.group(1).replace("\\", "/").split("/modules/", 1)[-1] + ".ar"
        if not mods or not entry or not self.rel.endswith(entry):
            self.why.append(f"SOURCE: cannot read the modules of the build output ({entry})")
            mods, entry = [], self.rel
        prefix = self.rel[: len(self.rel) - len(entry)]
        needles = set().union(*[source_lines(module_source(prefix, m)) for m in mods]) if mods else set()
        for f in files:
            data = open(f, "rb").read()
            if self.n == 2 or f.endswith((".arc", ".image")):
                text = without_python_files(data) if self.n == 2 else data
                hit = [x for x in needles if x.encode() in text and x.encode() not in self.runtime]
                if hit:
                    self.why.append(f"SOURCE: {os.path.basename(f)} holds {len(hit)} source line(s), e.g. {hit[0]}")
            for lib in needed_libraries(data) or []:
                if not SYSTEM_SO.match(lib) and lib not in names:
                    self.why.append(f"DEPS: {os.path.basename(f)} needs {lib}")
            if self.n == 2:
                self.why += python_data_refs(f)

    def make_data(self):
        """作業ディレクトリ: テストの隣のファイルのうち、ソース・モジュール・設定でないもの（同じディレクトリのテストは共有する）"""
        src = os.path.dirname(os.path.join(GATE, self.rel))
        if src not in self.data_dirs:
            d = self.data_dirs[src] = os.path.join(self.base, "data", f"{len(self.data_dirs):03}")
            os.makedirs(d)
            for f in os.listdir(src):
                skip = os.path.splitext(f)[1] in (".ar", ".arc", ".ars", ".py", ".pyi", ".pyd") or f == "ar_config.json" or f.startswith("_tmp_")
                if not skip and os.path.isfile(os.path.join(src, f)):
                    shutil.copy2(os.path.join(src, f), d)
        self.data = self.data_dirs[src]
        for f in re.findall(r'"([A-Za-z0-9_]+\.ar)"', self.text):
            if os.path.isfile(os.path.join(src, f)):
                shutil.copy2(os.path.join(src, f), self.data)

    def env(self, tag):
        """絞った環境。一時フォルダは走らせるごとに別の空のもの（終わった後に何も残っていないかを見る）"""
        self.tmp = os.path.join(self.base, "tmp", os.path.basename(self.dir) + tag)
        os.makedirs(self.tmp)
        if WINDOWS:
            root = os.environ["SystemRoot"]
            return {"SystemRoot": root, "windir": root, "TEMP": self.tmp, "TMP": self.tmp, "PATH": rf"{root}\System32;{root}", "AR_VM_RUNS": "1"}
        env = {"TMPDIR": self.tmp, "PATH": "/usr/bin:/bin", "AR_VM_RUNS": "1", "LANG": "C.UTF-8"}
        # macOS の /usr/bin に Python 3.12 は無い。python.org の決まった場所にも無ければ、この Python の場所を伝える
        if sys.platform == "darwin" and not os.path.exists("/Library/Frameworks/Python.framework/Versions/%d.%d/Python" % sys.version_info[:2]):
            v = sysconfig.get_config_var
            env["AR_PYTHON_LIB"] = os.path.join(v("PYTHONFRAMEWORKPREFIX") or v("LIBDIR"), v("INSTSONAME"))
        return env

    def args(self):
        return ["--no-source"] if "no-source" in self.text else []

    def check_temp(self, tag=""):
        left = [f for _, ds, fs in os.walk(self.tmp) for f in ds + fs]
        if left:
            self.why.append(f"TEMP: left {len(left)} item(s) in the temporary folder{tag}: {', '.join(left[:3])}")

    def run(self, ref):
        if not self.ok:
            return
        r = run([self.exe] + self.args(), self.data, self.dir + ".run", self.env(""), self.g.a.timeout)
        self.check_temp()
        if r.timed_out:
            self.why.append("RUN: timed out")
            return
        if r.exit != ref.exit:
            self.why.append(f"RUN: exit {r.exit}, expected {ref.exit}: {one_line(' | '.join(clean_stderr(read(r.err))[-4:]))}")
        if read(r.out) != read(ref.out):
            self.why.append("RUN: stdout differs")
        built = {x for x in clean_stderr(self.built_err) if x.strip()}
        want = [x for x in drop_source_lines(clean_stderr(read(ref.err))) if x not in built]
        got = clean_stderr(read(r.err))
        if "\n".join(got).rstrip("\n") != "\n".join(want).rstrip("\n"):
            self.why.append(f"RUN: stderr differs (got: {one_line(next((x for x in got if x.strip()), ''))})")
        for kind, stage, what, at in RUN_LINE.findall(read(r.err)):
            if kind == "VM-RUN" or stage == "start":
                self.why.append(f"{kind}: {stage} {what} {at}")

    def run_without_python(self):
        """Python の無い機械の代わり（`AR_PY_NO_REGISTRY=1` は、PATH と既定の場所の外の Python を探さない）: 足りないものを言って止まること"""
        if not self.ok:
            return
        r = run([self.exe] + self.args(), self.data, self.dir + ".nopy", dict(self.env(".nopy"), **NO_PYTHON), self.g.a.timeout)
        self.check_temp(" (without Python)")
        if r.timed_out or r.exit == 0 or r.exit < 0 or r.exit == 101:
            self.why.append(f"NOPY: exit {r.exit} without Python")
        if not re.search(r"Python \d+\.\d+ was not found", read(r.out) + read(r.err)):
            self.why.append(f"NOPY: the output does not say that Python is missing (got: {one_line(read(r.err)[:300])})")


# Python の無い機械の代わりにする環境変数（import_fs.rs・py_interop/dll.rs）
NO_PYTHON = {"AR_PY_NO_REGISTRY": "1"} if WINDOWS else {"AR_PYTHON_LIB": "/nonexistent/libpython.so"}


def main():
    ap = argparse.ArgumentParser(formatter_class=argparse.RawDescriptionHelpFormatter, description=__doc__)
    ap.add_argument("--bin", required=True, help="arrow と付属のファイルのあるフォルダ")
    ap.add_argument("--parts", default="arcs,gate,cli,goal1,goal2")
    ap.add_argument("--only", default="", help="テストの相対パス（/ 区切り）の正規表現")
    ap.add_argument("--fast-arcs", action="store_true", help="--only のとき、もうある .arc を作り直さない")
    ap.add_argument("--jobs", type=int, default=max(1, (os.cpu_count() or 2)))
    ap.add_argument("--timeout", type=int, default=60)
    ap.add_argument("--out", default=os.path.join(REPO, "target", "platform_gate"))
    ap.add_argument("--list-failed", type=int, default=20)
    ap.add_argument("--keep", action="store_true", help="目標 1・2 の作業フォルダを残す")
    ap.add_argument("--make", default="", help="目標 1・2 のプログラムを作ってこのフォルダに置くだけにする（走らせない・目標 5）")
    ap.add_argument("--target", default="", help="--make で、どの OS・CPU 向けに作るか（例: linux-aarch64。書かなければこの機械）")
    ap.add_argument("--made", default="", help="目標 1・2 のプログラムを、別の機械が --make で作ったこのフォルダから取る")
    a = ap.parse_args()
    if a.target and not a.make:
        ap.error("--target needs --make")
    if a.make and a.made:
        ap.error("--make and --made cannot be used together")
    g = Gate(a)
    g.lap()
    if a.make:
        try:
            for part in a.parts.split(","):
                if part.startswith("goal"):
                    g.make(int(part[4:]))
        finally:
            shutil.rmtree(g.logs, ignore_errors=True)
        print(f"PLATFORM-MAKE ({HERE} -> {a.target or HERE}): {', '.join(g.summary)}")
        return 1 if g.failed else 0
    try:
        if sys.platform == "darwin":
            g.files()
        for part in a.parts.split(","):
            {"arcs": g.arcs, "gate": g.gate, "cli": g.cli, "goal1": lambda: g.goal(1), "goal2": lambda: g.goal(2)}[part]()
    finally:
        shutil.rmtree(g.logs, ignore_errors=True)
    print(f"PLATFORM-GATE ({HERE}): {', '.join(g.summary)}")
    return 1 if g.failed else 0


if __name__ == "__main__":
    sys.exit(main())
