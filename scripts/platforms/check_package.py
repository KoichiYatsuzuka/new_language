# %%
"""check_package.py — 配る圧縮ファイル（`cross_build.py --package`）が、「展開して PATH に足す」だけで使えるかを確かめる。

    python scripts/platforms/check_package.py <arrow-<版>-<OS>-<CPU>.zip | .tar.gz> [--target-parts <arrow-<版>-target-<相手>.tar.gz> ..] [--require py,js,clang]

空白と日本語を含む一時フォルダに展開し、リポジトリの外のスクリプトを走らせる。VSIX は Node.js で、解析器と、PATH の `arrow` を探す所を動かして見る。
Python 3.12・Node.js・clang が無い機械では、それを使う確かめを飛ばす（`--require` に書いたものは、無ければ失敗）。
Python 3.8 以降の標準ライブラリだけを使う。最後の行は `CHECK-PACKAGE (<名前>): a/b`。落ちたものがあれば exit 1。
"""
import argparse
import json
import os
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
import traceback
import zipfile

WINDOWS = os.name == "nt"
MACOS = sys.platform == "darwin"
EXE = ".exe" if WINDOWS else ""
SYSTEM_PATH = os.path.join(os.environ.get("SystemRoot", r"C:\Windows"), "System32") if WINDOWS else "/usr/bin:/bin"

PROGRAMS = {
    "windows": ["arrow.exe", "arrow_launcher.exe", "arrow_runtime.dll", "arrow_standalone.exe", "arrow_standalone_rt.lib", "lib/start.o", "lib/windows.lib"],
    "linux": ["arrow", "arrow_launcher", "libarrow_runtime.so", "arrow_standalone", "libarrow_standalone_rt.a", "lib/start.o", "lib/libc.so"],
    "macos": ["arrow", "arrow_launcher", "libarrow_runtime.dylib", "arrow_standalone", "libarrow_standalone_rt.a"],
}
COMMON = ["ar_config.json", "INSTALL.md", "bridge/js_bridge.cjs", "std_lib/class_tools/__init__.ar", "third_party/LICENSE-arrow.txt", "third_party/THIRD_PARTY.txt"]

HELLO = """import helper
fn add(let a: int, let b: int) -> int:
    return a + b
print(helper.twice(add(1, 2)))
"""
HELPER = """fn twice(let x: int) -> int:
    return x * 2
"""
# 解析器が見つける誤りと、import 先のモジュールの型
WRONG = """import helper
let s: str = helper.twice(1)
"""
# 付属の標準ライブラリ（arrow の隣から読む）
LIBRARY = """from std_lib.class_tools import default_constructor
@default_constructor
class P:
    let x: int
print(P(3).x)
"""
VSIX_PROBE = """
const path = require('path');
const [ext, good, bad, library] = process.argv.slice(2);
const front = require(path.join(ext, 'out', 'frontend.js'));
if (!front.loadFrontend(ext)) { console.log(front.frontendLoadError()); process.exit(1); }
const count = (f) => {
    const r = front.analyze(require('fs').readFileSync(f, 'utf8'), f);
    return r.ok ? r.diagnostics.length : r.parseError;
};
const arrow = require(path.join(ext, 'out', 'arrow_program.js')).findArrow('');
require(path.join(ext, 'out', 'wasm_host.js')).setHostArrowDir(arrow === null ? null : path.dirname(arrow));
console.log(JSON.stringify([count(good), count(bad), count(library), arrow === null ? null : path.basename(path.dirname(arrow))]));
"""


def write(folder, files):
    for name, text in files.items():
        path = os.path.join(folder, name)
        os.makedirs(os.path.dirname(path), exist_ok=True)
        with open(path, "w", encoding="utf-8", newline="\n") as f:
            f.write(text)


def extract(archive, folder):
    if archive.endswith(".zip"):
        with zipfile.ZipFile(archive) as z:
            z.extractall(folder)
    else:
        with tarfile.open(archive) as t:
            t.extractall(folder)


class Package:
    def __init__(self, archive, work):
        self.work = work
        self.name = re.sub(r"\.(zip|tar\.gz)$", "", os.path.basename(archive))
        self.system = re.search(r"-(windows|linux|macos)-", self.name).group(1)
        self.version = re.match(r"arrow-([0-9.]+)-", self.name).group(1)
        self.folder = os.path.join(work, "道具 置き場", self.name)
        extract(archive, os.path.dirname(self.folder))
        self.python = self.find_python()
        self.passed, self.failed, self.skipped = [], [], []

    @staticmethod
    def find_python():
        """arrow が使う版（3.12）の Python"""
        for name in ("python3.12", sys.executable):
            path = shutil.which(name)
            if path and subprocess.run([path, "-c", "import sys; sys.exit(sys.version_info[:2] != (3, 12))"]).returncode == 0:
                return path
        return None

    def run(self, command, cwd, stdin=None, tools=(), timeout=300):
        """PATH を、展開したフォルダと OS のフォルダと `tools` のあるフォルダだけにして走らせる"""
        folders = [self.folder] + [os.path.dirname(shutil.which(t)) for t in tools if shutil.which(t)] + [SYSTEM_PATH]
        env = {k: v for k, v in os.environ.items() if k.upper() not in ("PATH", "PYTHONHOME", "PYTHONPATH")}
        env["PATH"] = os.pathsep.join(folders)
        program = shutil.which(command[0], path=env["PATH"]) or command[0]
        r = subprocess.run([program] + command[1:], cwd=cwd, env=env, input=stdin, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                           encoding="utf-8", errors="replace", timeout=timeout)
        return r

    def expect(self, what, r, out):
        got = r.stdout.replace("\r\n", "\n").strip()
        if r.returncode == 0 and got == out:
            self.note(what)
        else:
            self.note(what, f"exit {r.returncode}, printed {got[-400:]!r}, wanted {out!r}\n{r.stderr.strip()[-1500:]}")

    def note(self, what, problem=None):
        (self.failed if problem else self.passed).append(what)
        print(f"  {'FAILED' if problem else 'ok'}: {what}" + (f": {problem}" if problem else ""), flush=True)
        if problem and "GITHUB_ACTIONS" in os.environ:
            # The log is only readable after signing in, annotations are public.
            text = problem.replace("%", "%25").replace("\r", "").replace("\n", "%0A")
            print(f"::error title={self.name} {what}::{text}", flush=True)

    def attempt(self, check, *args):
        """確かめ 1 つ。途中で例外になっても、理由を書いて次の確かめへ進む"""
        try:
            check(*args)
        except Exception:
            self.note(check.__name__, traceback.format_exc())

    def project(self, name, files):
        folder = os.path.join(self.work, "作業 用", name)
        write(folder, files)
        return folder

    def files(self):
        wanted = PROGRAMS[self.system] + COMMON + [f"arrow-{self.version}.vsix"]
        missing = [f for f in wanted if not os.path.isfile(os.path.join(self.folder, *f.split("/")))]
        self.note("files", f"missing: {missing}" if missing else None)

    def run_and_repl(self):
        cwd = self.project("run", {"hello.ar": HELLO, "helper.ar": HELPER})
        r = self.run(["arrow", "--version"], cwd, stdin="")
        want = f"arrow {self.version} ({self.name.split('-', 2)[2]}, build "
        self.note("arrow --version", None if r.returncode == 0 and r.stdout.startswith(want) else f"exit {r.returncode}: {r.stdout!r}, wanted {want!r}")
        self.expect("run a script", self.run(["arrow", "hello.ar"], cwd), "6")
        self.expect("import std_lib", self.run(["arrow", "library.ar"], self.project("library", {"library.ar": LIBRARY})), "3")
        block = "let x = 20\n##REPL_EXEC##\nimport helper\nprint(helper.twice(x + 1))\n##REPL_EXEC##\n"
        r = self.run(["arrow", "--repl"], cwd, stdin=block)
        self.note("REPL", None if r.returncode == 0 and "42" in r.stdout.split() else f"exit {r.returncode}: {r.stdout[-600:]!r} {r.stderr[-600:]!r}")

    def python_import(self):
        cwd = self.project("py", {
            "main.ar": "import[py] near\nimport[py] shared_tool as t\nprint(near.f(1) + t.f(2))\n",
            "near.py": "def f(x: int) -> int:\n    return x + 100\n",
        })
        shared = self.project("shared", {"shared_tool.py": "def f(x: int) -> int:\n    return x * 1000\n"})
        with self.settings({"python": {"search_paths": [shared]}}):
            self.expect("import[py], with search_paths in arrow's folder", self.run(["arrow", "main.ar"], cwd, tools=[self.python]), "2101")
            if shutil.which("clang"):
                out = os.path.join(self.work, "py-out")
                r = self.run(["arrow", "--standalone", "main.ar", "-o", out], cwd, tools=[self.python, "clang"])
                self.expect("build a program with import[py]", r if r.returncode else self.run([os.path.join(out, "main" + EXE)], self.work, tools=[self.python]), "2101")

    def settings(self, changes):
        """展開したフォルダの ar_config.json を、`with` の間だけ書き換える"""
        path = os.path.join(self.folder, "ar_config.json")

        class Changed:
            def __enter__(self):
                with open(path, encoding="utf-8") as f:
                    self.old = f.read()
                config = json.loads(self.old)
                config.update(changes)
                with open(path, "w", encoding="utf-8") as f:
                    json.dump(config, f, ensure_ascii=False)

            def __exit__(self, *_):
                with open(path, "w", encoding="utf-8", newline="\n") as f:
                    f.write(self.old)

        return Changed()

    def js_import(self):
        cwd = self.project("js", {
            "main.ar": "import[js-proc] near\nimport[js-proc] tiny_package as t\nimport[js-proc] path\n"
                       "print(near.f(1) + t.f(2))\nprint(path.basename(\"a/b.txt\"))\n",
            "near.js": "exports.f = (x) => x + 100;\n",
            "near.ars": "fn f(x: int) -> int:\n    ...\n",
            "node_modules/tiny_package/index.js": "exports.f = (x) => x * 1000;\n",
            "tiny_package.ars": "fn f(x: int) -> int:\n    ...\n",
            "path.ars": "fn basename(p: str) -> str:\n    ...\n",
        })
        self.expect("import[js-proc]: a file, an npm package and a built-in", self.run(["arrow", "main.ar"], cwd, tools=["node"]), "2101\nb.txt")

    def build_programs(self):
        cwd = self.project("build", {"hello.ar": HELLO, "helper.ar": HELPER})
        for flag in ("--standalone", "--standalone-exe"):
            out = os.path.join(self.work, "out" + flag)
            r = self.run(["arrow", flag, "hello.ar", "-o", out], cwd, tools=["clang"])
            self.expect(flag, r if r.returncode else self.run([os.path.join(out, "hello" + EXE)], self.work), "6")
        one = os.path.join(self.work, "bundled" + EXE)
        r = self.run(["arrow", "--bundle", os.path.join(self.work, "out--standalone"), "-o", one], cwd)
        self.expect("--bundle", r if r.returncode else self.run([one], self.work), "6")

    def build_for(self, archive):
        """相手向けの部品を arrow のフォルダに展開し、`--target` で作る（走らせるのは相手の機械なので、できることだけを見る）"""
        target = re.search(r"-target-([a-z0-9_-]+)\.tar\.gz$", archive).group(1)
        extract(archive, self.folder)
        cwd = self.project("target", {"hello.ar": HELLO, "helper.ar": HELPER})
        out = os.path.join(self.work, "for-" + target)
        r = self.run(["arrow", "--standalone-exe", "hello.ar", "-o", out, "--target", target], cwd, tools=["clang"])
        made = os.listdir(out) if os.path.isdir(out) else []
        self.note(f"--target {target}", None if r.returncode == 0 and len(made) == 1 else f"exit {r.returncode}, made {made}\n{r.stderr[-1500:]}")

    def vsix(self):
        """中の版と、解析器が動くか、REPL が使う `arrow` を PATH から見つけるか（VS Code の中の動きは見ない）"""
        ext = os.path.join(self.work, "vsix")
        extract_zip = zipfile.ZipFile(os.path.join(self.folder, f"arrow-{self.version}.vsix"))
        extract_zip.extractall(ext)
        ext = os.path.join(ext, "extension")
        with open(os.path.join(ext, "package.json"), encoding="utf-8") as f:
            found = json.load(f)["version"]
        self.note("the version of the VSIX", None if found == self.version else f"{found}, not {self.version}")
        if not shutil.which("node"):
            self.skipped.append("the program of the VSIX (no Node.js)")
            return
        cwd = self.project("vsix", {"hello.ar": HELLO, "helper.ar": HELPER, "wrong.ar": WRONG, "library.ar": LIBRARY})
        probe = os.path.join(self.work, "probe.js")
        write(self.work, {"probe.js": VSIX_PROBE})
        files = [os.path.join(cwd, f) for f in ("hello.ar", "wrong.ar", "library.ar")]
        r = self.run(["node", probe, ext, *files], cwd, tools=["node"])
        self.expect("the VSIX: errors in a file, arrow on PATH and its std_lib", r, f'[0,1,0,"{self.name}"]')


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("archive")
    ap.add_argument("--target-parts", nargs="*", default=[], help="相手向けの部品の圧縮ファイル（`--target` の確かめ）")
    ap.add_argument("--require", default="", help="無ければ失敗にする道具（py,js,clang）")
    a = ap.parse_args()
    required = [t for t in a.require.split(",") if t]
    with tempfile.TemporaryDirectory(prefix="arrow_package_") as work:
        p = Package(os.path.abspath(a.archive), os.path.realpath(work))
        have = {"py": p.python, "js": shutil.which("node"), "clang": shutil.which("clang")}
        for check in (p.files, p.run_and_repl, p.vsix):
            p.attempt(check)
        for tool, check in (("py", p.python_import), ("js", p.js_import), ("clang", p.build_programs)):
            if have[tool]:
                p.attempt(check)
            elif tool in required:
                p.note(tool, "not found on this machine")
            else:
                p.skipped.append(tool)
        for parts in a.target_parts:
            p.attempt(p.build_for, os.path.abspath(parts))
    if p.skipped:
        print(f"  skipped: {', '.join(p.skipped)}")
    summary = f"CHECK-PACKAGE ({p.name}): {len(p.passed)}/{len(p.passed) + len(p.failed)}"
    if "GITHUB_ACTIONS" in os.environ:
        print(f"::notice title=check_package::{summary}, skipped: {', '.join(p.skipped) or 'none'}")
    print(summary)
    return 1 if p.failed else 0


if __name__ == "__main__":
    sys.exit(main())
