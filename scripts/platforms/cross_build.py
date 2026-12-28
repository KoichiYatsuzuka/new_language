"""cross_build.py — Windows（x86-64）の上で、Linux・Windows AArch64・macOS 向けの arrow 一式をビルドする（full_compile_plan.md 7-2・7-6・7-8・8-7）。

    python scripts/platforms/cross_build.py linux-x86_64 [linux-aarch64 linux-riscv64 windows-aarch64 windows-x86_64 macos-aarch64 macos-x86_64] [--check] [--parts <arrow のフォルダ>] [--package <フォルダ>]

出力: target/<rust の target>/release/ の arrow・libarrow_runtime.so・arrow_launcher・arrow_standalone・libarrow_standalone_rt.a
（Windows では arrow.exe・arrow_runtime.dll など）。--package は、それと VS Code の拡張・設定のひな形・入れ方（packaging/）を
<フォルダ>/arrow-<版>-<OS>-<CPU>.tar.gz（Windows は .zip）に入れる（配るときの形・確かめるのは check_package.py）
--parts は、その OS・CPU 向けのプログラムを作るための部品（target_parts.py・8-3）を <arrow のフォルダ>/targets/<OS>-<CPU>/ に置く。--package も
付けると、それを <フォルダ>/arrow-<版>-target-<OS>-<CPU>.tar.gz にも入れる（使う人は arrow のフォルダで展開する）

- 要るもの: clang と lld（PATH）・rustup の target（無ければ足し方を出して止まる）。C のヘッダと glibc は Ubuntu 24.04 のパッケージを
  target/platforms/sysroot/<CPU> に展開して使う（初めの 1 回だけ取る。ハッシュは Ubuntu の Packages の索引と照らす）。
- windows-aarch64 に要るもの: Visual Studio の ARM64 のビルド ツール（`MSVC v143 - VS 2022 C++ ARM64/ARM64EC ビルド ツール`）と rustup の target。
  Python の import ライブラリは、python.org が NuGet に置いた ARM64 の Python（pythonarm64）から取る。できた部品を使う人には、どれも要らない（8-6）。
- windows-x86_64 は、別の機械から Windows x86-64 向けに作るための部品（この機械の arrow は、ふつうの `cargo build` で作る）。
- macos-*: macOS SDK も Mac も要らない（8-7）。C のヘッダと OS のライブラリの名前は Zig のソースから、CPython の名前は python-build-standalone の
  libpython から読む（初めの 1 回だけ取る。ハッシュは下に書いてある）。clang と一緒に入る llvm-nm・llvm-objdump も使う。
- Linux・Windows AArch64・macOS の上でビルドするときには要らない（`cargo build --release -p arrow ...` でよい・README.md）。
- ⚠ .cargo/config.toml の Windows の指定（[target.x86_64-pc-windows-msvc]）は、別の target のビルドには効かない。
"""
import argparse
import gzip
import hashlib
import io
import os
import re
import subprocess
import sys
import tarfile
import urllib.request
import zipfile

import macos_parts
import target_parts
import windows_parts

REPO = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
WORK = os.path.join(REPO, "target", "platforms")
sys.path.insert(0, os.path.join(REPO, "scripts"))
import release_files  # noqa: E402  （配るときのファイルの決まりは release.ps1 と同じ）

SUITE = "noble"  # Ubuntu 24.04（glibc 2.39・Python 3.12）。仮想マシンのイメージと同じ
PACKAGES = ["libc6", "libc6-dev", "linux-libc-dev", "libgcc-s1", "libgcc-13-dev", "libpython3.12t64", "libpython3.12-dev"]
PACKAGE_NAMES = ["arrow", "arrow-runtime", "arrow-launcher", "arrow-standalone"]


class Target:
    def __init__(self, deb, triple, mirror):
        self.deb = deb  # Debian の CPU の名前
        self.triple = triple  # Rust の target
        self.gnu = {"amd64": "x86_64", "arm64": "aarch64", "riscv64": "riscv64"}[deb] + "-linux-gnu"
        self.mirror = mirror
        self.sysroot = os.path.join(WORK, "sysroot", deb).replace("\\", "/")

    @property
    def libdir(self):
        return f"{self.sysroot}/usr/lib/{self.gnu}"

    @property
    def cpu(self):
        return self.gnu.split("-")[0]

    built = ["arrow_launcher", "libarrow_runtime.so", "libarrow_standalone_rt.a", "arrow_standalone"]
    arrow = "arrow"

    def check_built(self, path):
        target_parts.check_glibc(path)

    def make_lib(self, out):
        target_parts.linux_libs(self.cpu, self.libdir, out)

    def prepare(self):
        make_sysroot(self)
        # リンクには、名前だけのライブラリ（glibc の古い版の名前だけを持つ）を使う（target_parts.py）
        target_parts.linux_libs(self.cpu, self.libdir, self.link_libs)

    @property
    def link_libs(self):
        return os.path.join(WORK, "link", self.deb).replace("\\", "/")

    def env(self):
        return env_for(self)


class Windows:
    built = ["arrow_launcher.exe", "arrow_runtime.dll", "arrow_standalone_rt.lib", "arrow_standalone.exe"]
    arrow = "arrow.exe"
    PYTHON = "3.12.10"

    def __init__(self, cpu, package, sha, rustflags=""):
        self.cpu = cpu
        self.triple = cpu + "-pc-windows-msvc"
        # python.org の Python（NuGet）。中の libs/python312.lib だけを使う
        self.python = (package, sha)
        self.libs = os.path.join(WORK, "python-windows-" + windows_parts.CPUS[cpu][1])
        self.rustflags = rustflags
        self.link_libs = os.path.join(WORK, "link", "windows-" + windows_parts.CPUS[cpu][1])

    def check_built(self, path):
        pass  # 要るものは OS の DLL だけ（`cross_build.py` の rustflags・`platform_gate.py` が DEPS で見る）

    def make_lib(self, out):
        windows_parts.windows_libs(self.cpu, out)
        windows_parts.check_static_lib(os.path.join(REPO, "target", self.triple, "release", "arrow_standalone_rt.lib"), out)

    def prepare(self):
        out = os.path.join(self.libs, "python312.lib")
        if os.path.exists(out):
            return
        package, sha = self.python
        pkg = fetch(f"https://api.nuget.org/v3-flatcontainer/{package}/{self.PYTHON}/{package}.{self.PYTHON}.nupkg", sha)
        body = zipfile.ZipFile(io.BytesIO(pkg)).read("tools/libs/python312.lib")
        write_file(out, body)

    def env(self):
        env = dict(os.environ)
        # .cargo/config_template.toml の [target.<CPU>-pc-windows-msvc] と同じ（C ランタイム・D-2）
        flags = f"{self.rustflags} -Ctarget-feature=+crt-static -Clink-arg=/NODEFAULTLIB:libucrt.lib -Clink-arg=/DEFAULTLIB:ucrt.lib".strip()
        key = self.triple.replace("-", "_")
        env.update({
            f"CFLAGS_{key}": windows_parts.C_FLAGS[self.cpu],
            f"CXXFLAGS_{key}": windows_parts.C_FLAGS[self.cpu],
            f"CARGO_TARGET_{key.upper()}_RUSTFLAGS": flags,
            "PYO3_CROSS_PYTHON_VERSION": "3.12",
            "PYO3_CROSS_LIB_DIR": self.libs,
            "ARROW_PY_LIB": os.path.join(self.libs, "python312.lib"),
        })
        env.pop("PYO3_PYTHON", None)
        env.pop("RUSTFLAGS", None)
        return env


class MacOs:
    built = ["arrow_launcher", "libarrow_runtime.dylib", "libarrow_standalone_rt.a", "arrow_standalone"]
    arrow = "arrow"
    PYTHON = ("20261215", "3.12.16")
    ZIG = ("0.16.0", "43186959edc87d5c7a1be7b7d2a25efffd22ce5807c7af99067f86f99641bfdf")

    def __init__(self, cpu, python_sha):
        self.cpu = cpu
        self.triple = cpu + "-apple-darwin"
        # src/build_target.rs の KNOWN と同じ
        self.clang = {"x86_64": "x86_64-apple-macos10.12", "aarch64": "arm64-apple-macos11.0"}[cpu]
        self.python_sha = python_sha
        # macOS SDK の代わり: usr/include（C のヘッダ）だけがある
        self.sysroot = os.path.join(WORK, "sysroot", "macos").replace("\\", "/")
        self.system_tbd = os.path.join(self.sysroot, "libSystem.tbd")
        self.python = os.path.join(WORK, "python-macos-" + cpu, "libpython3.12.dylib")
        # rustc が部品をリンクするときだけ使うライブラリ。部品の lib/ は `make_lib` が作る
        self.link_libs = os.path.join(WORK, "link", "macos-" + cpu).replace("\\", "/")

    def check_built(self, path):
        macos_parts.check_built(path, self.cpu)

    def make_lib(self, out):
        macos_parts.macos_libs(self.cpu, self.system_tbd, os.path.join(REPO, "target", self.triple, "release", "libarrow_standalone_rt.a"), out)

    def prepare(self):
        self.prepare_sysroot()
        if not os.path.exists(self.python):
            date, version = self.PYTHON
            name = f"cpython-{version}+{date}-{self.triple}-install_only_stripped.tar.gz"
            data = fetch(f"https://github.com/astral-sh/python-build-standalone/releases/download/{date}/{name}", self.python_sha)
            with tarfile.open(fileobj=io.BytesIO(data)) as tar:
                write_file(self.python, tar.extractfile("python/lib/libpython3.12.dylib").read())
        macos_parts.build_libs(self.cpu, self.system_tbd, self.link_libs)

    def prepare_sysroot(self):
        version, sha = self.ZIG
        done = os.path.join(self.sysroot, ".done")
        if os.path.exists(done) and open(done).read() == version:
            return
        print(f"making {self.sysroot} from the sources of Zig {version}")
        head = f"zig-{version}/lib/libc/"
        places = {head + "include/any-darwin-any/": "usr/include/", head + "darwin/libSystem.tbd": "libSystem.tbd"}
        with tarfile.open(fileobj=io.BytesIO(fetch(f"https://ziglang.org/download/{version}/zig-{version}.tar.xz", sha))) as tar:
            for m in tar:
                for inside, out in places.items():
                    if m.isfile() and m.name.startswith(inside):
                        write_file(os.path.join(self.sysroot, out + m.name[len(inside):]), tar.extractfile(m).read())
        write_file(done, version.encode())

    def env(self):
        env = dict(os.environ)
        key = self.triple.replace("-", "_")
        # `-S` は、リンクのときにデバッグ情報を捨てる。rustc に後から捨てさせない（`strip=none`）: AArch64 の署名はファイルの中身と合わなければならない
        args = [f"--target={self.clang}", "-fuse-ld=lld", f"-L{self.link_libs}", "-Wl,-S", "-Wl,-dead_strip_dylibs"]
        env.update({
            f"CC_{key}": "clang",
            f"AR_{key}": "llvm-ar",
            # cc クレート・rustc・clang が、SDK の場所として読む（無いと xcrun を探す）
            "SDKROOT": self.sysroot,
            f"CARGO_TARGET_{key.upper()}_LINKER": "clang",
            f"CARGO_TARGET_{key.upper()}_RUSTFLAGS": " ".join(["-Cstrip=none"] + ["-Clink-arg=" + a for a in args]),
            "PYO3_CROSS_PYTHON_VERSION": "3.12",
            # build/py_macho.rs が CPython の名前を読む共有ライブラリと、読む道具
            "ARROW_PY_LIB": self.python,
            "ARROW_NM": "llvm-nm",
        })
        for name in ("PYO3_PYTHON", "RUSTFLAGS", "MACOSX_DEPLOYMENT_TARGET"):
            env.pop(name, None)
        return env


TARGETS = {
    "linux-x86_64": Target("amd64", "x86_64-unknown-linux-gnu", "https://archive.ubuntu.com/ubuntu/"),
    "linux-aarch64": Target("arm64", "aarch64-unknown-linux-gnu", "https://ports.ubuntu.com/ubuntu-ports/"),
    "linux-riscv64": Target("riscv64", "riscv64gc-unknown-linux-gnu", "https://ports.ubuntu.com/ubuntu-ports/"),
    "windows-aarch64": Windows("aarch64", "pythonarm64", "e397423b13b1f1db294cd822b13a695b9f95193f2dc4572ff30dd5cd83b99c37"),
    "windows-x86_64": Windows("x86_64", "python", "0eb85c2dfccccf1b17352de4c397f69194035b7d37149eacc16f1147d93de3b8", "-Cllvm-args=-align-loops=32"),
    "macos-aarch64": MacOs("aarch64", "608715a9847420a9928bdf8d2fb8138b85fdd688880a5f957c25513160597255"),
    "macos-x86_64": MacOs("x86_64", "c6383b7e07bfda82bde259e716b1a66b57e794601bc883c4a60a14d5685fa995"),
}


def fetch(url, sha=None):
    with urllib.request.urlopen(url, timeout=120) as r:
        data = r.read()
    if sha is not None and hashlib.sha256(data).hexdigest() != sha:
        raise SystemExit(f"hash mismatch: {url}")
    return data


def write_file(path, body):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "wb") as f:
        f.write(body)


def package_index(t):
    """パッケージ名 → (ファイル, SHA256)。updates は後から読んで勝たせる"""
    found = {}
    for pocket in (SUITE, SUITE + "-updates"):
        text = gzip.decompress(fetch(f"{t.mirror}dists/{pocket}/main/binary-{t.deb}/Packages.gz")).decode("utf-8")
        for entry in text.split("\n\n"):
            fields = dict(re.findall(r"^(Package|Filename|SHA256): (.*)$", entry, re.M))
            if fields.get("Package") in PACKAGES:
                found[fields["Package"]] = (fields["Filename"], fields["SHA256"])
    return found


def deb_data(deb):
    """.deb（ar）の中の data.tar.* を tarfile で読める形にして返す"""
    pos = 8
    while pos < len(deb):
        name = deb[pos : pos + 16].decode().strip().rstrip("/")
        size = int(deb[pos + 48 : pos + 58])
        body = deb[pos + 60 : pos + 60 + size]
        if name.startswith("data.tar"):
            if name.endswith(".zst"):
                # Python 3.12 には zstd が無いので、clang と同じ LLVM ではなく OS の tar（libarchive）で圧縮だけを外す
                tar = os.path.join(os.environ.get("SystemRoot", r"C:\Windows"), "System32", "tar.exe")
                body = subprocess.run([tar, "-cf", "-", "--format", "pax", "@-"], input=body, stdout=subprocess.PIPE, check=True).stdout
            return tarfile.open(fileobj=io.BytesIO(body))
        pos += 60 + size + (size & 1)
    raise SystemExit("no data.tar in the package")


def make_sysroot(t):
    done = os.path.join(t.sysroot, ".done")
    if os.path.exists(done) and open(done).read() == " ".join(PACKAGES):
        return
    print(f"making {t.sysroot} from Ubuntu {SUITE} packages")
    index = package_index(t)
    files, links = {}, {}
    for p in PACKAGES:
        name, sha = index[p]
        deb = fetch(t.mirror + name, sha)
        with deb_data(deb) as tar:
            for m in tar:
                path = "/" + m.name.lstrip("./")
                if m.issym():
                    target = m.linkname if m.linkname.startswith("/") else os.path.dirname(path) + "/" + m.linkname
                    links[path] = os.path.normpath(target).replace("\\", "/")
                elif m.isfile():
                    files[path] = tar.extractfile(m).read()
                elif m.islnk():
                    files[path] = files["/" + m.linkname.lstrip("./")]
    # Windows では記号リンクを作れないことがあるので、指す先の中身を置く
    for path, target in links.items():
        for _ in range(8):
            target = links.get(target, target)
        if target in files:
            files[path] = files[target]
    for path, body in files.items():
        # /lib は /usr/lib と同じ（Ubuntu の決まり）
        rel = re.sub(r"^/(lib|lib64)/", r"/usr/\1/", path)
        if not re.match(r"^/usr/(include|lib|lib64)/", rel):
            continue
        write_file(t.sysroot + rel, body)
    # glibc のリンカースクリプト（libc.so・libm.so）は /lib/… と /usr/lib/… の絶対パスを書く。sysroot の中を指すが、/lib が無いので直す
    for n in ("libc.so", "libm.so"):
        p = f"{t.libdir}/{n}"
        if os.path.exists(p) and (body := open(p, "rb").read()).startswith(b"/*"):
            open(p, "wb").write(re.sub(rb"(?<![\w/])/(lib|lib64)/", rb"/usr/\1/", body))
    with open(done, "w") as f:
        f.write(" ".join(PACKAGES))


def env_for(t):
    env = dict(os.environ)
    key = t.triple.replace("-", "_")
    flags = f"--target={t.gnu} --sysroot={t.sysroot}"
    env.update({
        f"CC_{key}": "clang",
        f"AR_{key}": "llvm-ar",
        f"CFLAGS_{key}": flags,
        f"CARGO_TARGET_{key.upper()}_LINKER": "clang",
        # `--target` のあるビルドなので、build script と proc-macro には効かない
        f"CARGO_TARGET_{key.upper()}_RUSTFLAGS": " ".join(
            ["-Clink-arg=" + a for a in flags.split()] + ["-Clink-arg=-fuse-ld=lld", f"-Clink-arg=-L{t.link_libs}", "-Clink-arg=-lld"]
            + (["-Clinker-features=-lld"] if t.deb == "amd64" else [])
        ),
        # pyo3 は、実行できない CPU の Python に尋ねられないので、版だけを渡す（build.rs も読む）
        "PYO3_CROSS_PYTHON_VERSION": "3.12",
        # build.rs（build/py_elf.rs）が、CPython の名前を読む共有ライブラリ
        "ARROW_PY_LIB": f"{t.libdir}/libpython3.12.so.1.0",
    })
    env.pop("PYO3_PYTHON", None)
    env.pop("RUSTFLAGS", None)
    return env


def version():
    with open(os.path.join(REPO, "Cargo.toml"), encoding="utf-8") as f:
        return re.search(r'^version = "([^"]+)"', f.read(), re.M).group(1)


def archive(path, files):
    """アーカイブの中の名前 → ファイル を 1 つの .tar.gz か .zip にする"""
    os.makedirs(os.path.dirname(os.path.abspath(path)), exist_ok=True)
    if path.endswith(".zip"):
        with zipfile.ZipFile(path, "w", zipfile.ZIP_DEFLATED, compresslevel=6) as z:
            for arc, src in files.items():
                z.write(src, arc)
        print(f"{path} ({os.path.getsize(path) / 1e6:.0f} MB)")
        return
    with tarfile.open(path, "w:gz", compresslevel=6) as tar:
        for arc, src in files.items():
            info = tar.gettarinfo(src, arc)
            info.uid = info.gid = 0
            info.uname = info.gname = ""
            info.mode = 0o644 if arc.endswith((".a", ".lib", ".o", ".tbd", ".cjs", ".txt", ".html", ".json", ".md", ".vsix", ".ar")) else 0o755
            with open(src, "rb") as f:
                tar.addfile(info, f)
    print(f"{path} ({os.path.getsize(path) / 1e6:.0f} MB)")


def package(name, t, out):
    """配るもの 1 組（arrow と、--standalone・--standalone-exe・--bundle が使うもの・リンクに使う lib/・標準ライブラリ・JS の中継・設定のひな形・VS Code の
    拡張・入れ方・ライセンス）。展開して PATH に足し、拡張を入れるだけで使える"""
    root = f"arrow-{version()}-{name}"
    files = {f"{root}/{f}": os.path.join(REPO, "target", t.triple, "release", f) for f in [t.arrow, *t.built]}
    # `lib/` があれば、その機械の上で作るプログラムもそれとリンクする: Linux では古い glibc で動き、Windows では SDK も VC++ も要らない
    # （8-5・D-30・src/target_parts.rs）。macOS には置かない: clang の入っているコマンドライン ツールに、SDK も Apple のリンカーもあり、lld が無い
    if not isinstance(t, MacOs):
        t.make_lib(t.link_libs)
        files.update({f"{root}/lib/{f}": os.path.join(t.link_libs, f) for f in sorted(os.listdir(t.link_libs))})
    files[f"{root}/bridge/js_bridge.cjs"] = os.path.join(REPO, "bridge", "js_bridge.cjs")
    # 標準ライブラリは arrow の隣から読む（metafn_env_plan.md D-10）
    files.update({f"{root}/{f}": os.path.join(REPO, f) for f in release_files.std_lib_files(REPO)})
    files[f"{root}/ar_config.json"] = os.path.join(REPO, "packaging", "ar_config.json")
    vsix = f"arrow-{version()}.vsix"
    files[f"{root}/{vsix}"] = os.path.join(REPO, "vscode-extension", vsix)
    files[f"{root}/INSTALL.md"] = install_guide(os.path.join(WORK, "INSTALL.md"))
    notices = os.path.join(WORK, "third_party", name)
    target_parts.write_third_party(t.triple, notices)
    files.update({f"{root}/third_party/{f}": os.path.join(notices, f) for f in sorted(os.listdir(notices))})
    archive(os.path.join(out, root + (".zip" if isinstance(t, Windows) else ".tar.gz")), files)


def install_guide(out):
    """入れ方（packaging/INSTALL.md）に版を入れて書く。GitHub Releases の説明にも使う（.github/workflows/release.yml）"""
    with open(os.path.join(REPO, "packaging", "INSTALL.md"), encoding="utf-8") as f:
        write_file(out, f.read().replace("{version}", version()).encode())
    return out


def package_parts(name, folder, out):
    """部品 1 組。使う人が arrow のフォルダで展開すると、targets/<相手>/ ができる"""
    files = {}
    for base, dirs, names in os.walk(folder):
        dirs.sort()
        for f in sorted(names):
            path = os.path.join(base, f)
            files[f"targets/{name}/" + os.path.relpath(path, folder).replace(os.sep, "/")] = path
    archive(os.path.join(out, f"arrow-{version()}-target-{name}.tar.gz"), files)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("targets", nargs="+", choices=list(TARGETS))
    ap.add_argument("--check", action="store_true", help="cargo check だけ")
    ap.add_argument("--package", default="", help="できたものを <フォルダ> に 1 つの .tar.gz（Windows は .zip）にまとめる")
    ap.add_argument("--parts", default="", help="プログラムを作るための部品を、この arrow のフォルダの targets/ に置く")
    ap.add_argument("--no-build", action="store_true", help="前にビルドしたものから --package と --parts だけをする")
    a = ap.parse_args()
    have = subprocess.run(["rustup", "target", "list", "--installed"], capture_output=True, text=True, check=True).stdout.split()
    for name in a.targets:
        t = TARGETS[name]
        if t.triple not in have:
            raise SystemExit(f"run: rustup target add {t.triple}")
        t.prepare()
        cmd = ["cargo", "check" if a.check else "build", "--release", "--target", t.triple]
        cmd += [x for p in PACKAGE_NAMES for x in ("-p", p)]
        if not a.no_build:
            r = subprocess.run(cmd, cwd=REPO, env=t.env())
            if r.returncode != 0:
                raise SystemExit(f"{name}: cargo failed ({r.returncode})")
            print(f"{name}: OK (target/{t.triple}/release)")
        if a.check:
            continue
        if a.package:
            package(name, t, a.package)
        if a.parts:
            folder = target_parts.lay_out(name, t, os.path.join(REPO, "target", t.triple, "release"), a.parts)
            print(f"{name}: parts in {folder}")
            if a.package:
                package_parts(name, folder, a.package)


if __name__ == "__main__":
    sys.exit(main())
