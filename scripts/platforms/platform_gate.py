"""platform_gate.py — Windows 以外の OS・CPU で arrow が動くかを数える（full_compile_plan.md 7-1・目標 4 の試験）。

    python3 scripts/platforms/platform_gate.py --bin target/release                 # 全部
    python3 scripts/platforms/platform_gate.py --bin ~/arrow/bin --parts gate       # gate/ のテストだけ
    python3 scripts/platforms/platform_gate.py --bin ~/arrow/bin --only '^lang/' --list-failed 50

見るもの（`--parts`・既定は全部）:
  arcs   gate/arc_modules.txt のモジュールを、この機械の arrow で `--compile` する（ほかの部分の前に要る）
  gate   gate/ のテスト: 正常系は exit 0 で診断 0 件、`_error` / `_warning` は `# expect:` のとおり（scripts/gate_judge.ps1 と同じ規則）
  goal1  正常系のうち外部言語が Python だけのものまでを `--standalone` でビルドし、ソースを消し、環境を絞って走らせ、
         `arrow <テスト>.ar` と exit・stdout・stderr が同じか（scripts/standalone_gate.ps1 と同じ規則）
  goal2  同じことを `--standalone-exe`（1 つの exe）で

- Python 3.8 以降の標準ライブラリだけで動く（Linux・macOS・Windows）。Windows の「毎回」のゲートは今までどおり scripts/gates_every_time.ps1。
- 外部言語のテストは、その言語の道具がこの機械に無ければ飛ばし、理由ごとに数える（黙って通さない）。
- 最後の行: `PLATFORM-GATE (<OS>-<CPU>): arcs a/b, gate c/d, goal1 e/f, goal2 g/h`。落ちたものがあれば exit 1（KNOWN は除く）。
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
import tempfile
import time

REPO = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
GATE = os.path.join(REPO, "gate")
WINDOWS = os.name == "nt"
EXE = ".exe" if WINDOWS else ""
STAGES = ("parse", "expand", "static", "warning", "runtime")
FOREIGN = {"py": "py", "py-int": "py", "rs": "rs", "cs-dll": "cs", "cs-proc": "cs", "js-proc": "js", "cpp-dll": "cpp", "cpp-lib": "cpp"}
ARROW_TAGS = {"ar", "tl", "arc", "tlc", "lang"}
# 落ちると分かっているもの（部分, テスト）→ 理由
KNOWN = {
    ("goal1", "lang/functions/recursion_limit.ar"): "a compiled program has no recursion limit (full_compile_log.md 3-6)",
    ("goal2", "lang/functions/recursion_limit.ar"): "a compiled program has no recursion limit (full_compile_log.md 3-6)",
}
# どの Linux の配布にもある共有ライブラリ（glibc と libgcc_s）。ほかに頼っていれば DEPS にする
SYSTEM_SO = re.compile(r"^(libc|libm|libdl|libpthread|librt|libgcc_s)\.so\.\d+$|^ld-linux.*\.so\.\d+$|^linux-vdso")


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
        p = subprocess.Popen(cmd, cwd=cwd, env=env, stdin=subprocess.DEVNULL, stdout=out, stderr=err, start_new_session=not WINDOWS)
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


def missing_tools():
    """この機械で走らせられない外部言語 → 理由"""
    why = {}
    if not (shutil.which("python3") or shutil.which("python") or shutil.which("py")):
        why["py"] = "no Python"
    if not shutil.which("node"):
        why["js"] = "no node"
    if not shutil.which("cargo"):
        why["rs"] = "no cargo"
    if not WINDOWS:
        # gate/ の C# の DLL は Windows 用にビルドしたもの（NativeAOT と .NET の Windows の実行ファイル）
        why["cs"] = "the C# binaries in gate/ are for Windows"
    if not (shutil.which("clang") or shutil.which("cc") or WINDOWS):
        why["cpp"] = "no C compiler"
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
            why = next((self.missing[g] for g in sorted(groups) if g in self.missing), None)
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
        # `import[cpp-lib]` は同じ中継ライブラリを作るので、先に 1 本ずつ走らせる
        serial = [r for r in chosen if "import[cpp-lib]" in read(os.path.join(GATE, r))]
        rest = [r for r in chosen if r not in serial]
        self.ref = dict(zip(serial, [self.run_test(r) for r in serial]))
        self.ref.update(zip(rest, parallel(rest, self.a.jobs, self.run_test)))
        self.report("gate", [(r, judge(r, *self.ref[r])) for r in chosen], skipped)

    def goal(self, n):
        part = f"goal{n}"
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
            shutil.copytree(GATE, src, ignore=shutil.ignore_patterns("_tmp_*", "ar_*.dll", "ar_*.so", "ar_*.dylib", "ar_*.syms", "ar_*_shim.*"))
            Program.prepare(self, base, src, n)
            programs = [Program(i, r) for i, r in enumerate(chosen) if r not in bad_ref]
            parallel(programs, self.a.jobs, lambda p: p.build())
            shutil.rmtree(os.path.join(base, "src"))
            for p in programs:
                p.make_data()
            # 1 つの Python のテストの 2 回（Python のある環境と無い環境）は同じ作業ディレクトリを使うので、同時に走らせない
            parallel(programs, self.a.jobs, lambda p: p.run(ref[p.rel][0]))
            parallel([p for p in programs if p.uses_python], self.a.jobs, lambda p: p.run_without_python())
        finally:
            if not self.a.keep:
                shutil.rmtree(base, ignore_errors=True)
            else:
                print("  kept", base)
        results = [(p.rel, p.why) for p in programs] + [(r, ["the reference run (arrow <test>.ar) fails; see report_gate.txt"]) for r in bad_ref]
        self.report(part, sorted(results), skipped)


# ── 目標 1・2（scripts/standalone_gate.ps1）──────────────────────────────────────


def needed_libraries(data):
    """共有ライブラリ・実行ファイルの先頭の ELF が頼る名前（DT_NEEDED）。ELF でなければ None"""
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


class Program:
    """1 つのテストを単独で動く形にしたもの"""

    @classmethod
    def prepare(cls, gate, base, src, n):
        cls.g, cls.base, cls.src, cls.n = gate, base, src, n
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

    def build(self):
        path = os.path.join(self.src, *self.rel.split("/"))
        flag = "--standalone" if self.n == 1 else "--standalone-exe"
        r = run([self.g.exe, flag, path, "-o", self.dir], os.path.dirname(path), self.dir + ".build",
                dict(os.environ, **first_line_env(path)), 600)
        self.built_err = read(r.err)
        self.ok = r.exit == 0 and os.path.isfile(self.exe)
        if not self.ok:
            tail = [x for x in self.built_err.split("\n") if x.strip()][-3:]
            self.why.append(f"BUILD: exit {r.exit}: {one_line(' | '.join(tail), 600)}")
            return
        self.check_files(read(r.out))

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
        needles = set().union(*[source_lines(os.path.join(GATE, prefix + m)) for m in mods]) if mods else set()
        for f in files:
            data = open(f, "rb").read()
            if self.n == 2 or f.endswith((".arc", ".image")):
                hit = [x for x in needles if x.encode() in data and x.encode() not in self.runtime]
                if hit:
                    self.why.append(f"SOURCE: {os.path.basename(f)} holds {len(hit)} source line(s), e.g. {hit[0]}")
            for lib in needed_libraries(data) or []:
                if not SYSTEM_SO.match(lib) and lib not in names:
                    self.why.append(f"DEPS: {os.path.basename(f)} needs {lib}")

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
        return {"TMPDIR": self.tmp, "PATH": "/usr/bin:/bin", "AR_VM_RUNS": "1", "LANG": "C.UTF-8"}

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
    ap.add_argument("--parts", default="arcs,gate,goal1,goal2")
    ap.add_argument("--only", default="", help="テストの相対パス（/ 区切り）の正規表現")
    ap.add_argument("--fast-arcs", action="store_true", help="--only のとき、もうある .arc を作り直さない")
    ap.add_argument("--jobs", type=int, default=max(1, (os.cpu_count() or 2)))
    ap.add_argument("--timeout", type=int, default=60)
    ap.add_argument("--out", default=os.path.join(REPO, "target", "platform_gate"))
    ap.add_argument("--list-failed", type=int, default=20)
    ap.add_argument("--keep", action="store_true", help="目標 1・2 の作業フォルダを残す")
    a = ap.parse_args()
    g = Gate(a)
    g.lap()
    try:
        for part in a.parts.split(","):
            {"arcs": g.arcs, "gate": g.gate, "goal1": lambda: g.goal(1), "goal2": lambda: g.goal(2)}[part]()
    finally:
        shutil.rmtree(g.logs, ignore_errors=True)
    print(f"PLATFORM-GATE ({platform.system().lower()}-{platform.machine().lower()}): {', '.join(g.summary)}")
    return 1 if g.failed else 0


if __name__ == "__main__":
    sys.exit(main())
