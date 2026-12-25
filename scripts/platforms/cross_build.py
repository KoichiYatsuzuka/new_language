"""cross_build.py — Windows の上で、Linux 向けの arrow 一式をビルドする（full_compile_plan.md 7-2・7-6）。

    python scripts/platforms/cross_build.py linux-x86_64 [linux-aarch64 linux-riscv64] [--check] [--debug-tests]

出力: target/<rust の target>/release/ の arrow・libarrow_runtime.so・arrow_launcher・arrow_standalone・libarrow_standalone_rt.a

- 要るもの: clang と lld（PATH）・rustup の target（無ければ足し方を出して止まる）。C のヘッダと glibc は Ubuntu 24.04 のパッケージを
  target/platforms/sysroot/<CPU> に展開して使う（初めの 1 回だけ取る。ハッシュは Ubuntu の Packages の索引と照らす）。
- Linux の上でビルドするときには要らない（`cargo build --release -p arrow ...` でよい・README.md）。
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

REPO = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
WORK = os.path.join(REPO, "target", "platforms")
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


TARGETS = {
    "linux-x86_64": Target("amd64", "x86_64-unknown-linux-gnu", "https://archive.ubuntu.com/ubuntu/"),
    "linux-aarch64": Target("arm64", "aarch64-unknown-linux-gnu", "https://ports.ubuntu.com/ubuntu-ports/"),
    "linux-riscv64": Target("riscv64", "riscv64gc-unknown-linux-gnu", "https://ports.ubuntu.com/ubuntu-ports/"),
}


def fetch(url):
    with urllib.request.urlopen(url, timeout=120) as r:
        return r.read()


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
        deb = fetch(t.mirror + name)
        if hashlib.sha256(deb).hexdigest() != sha:
            raise SystemExit(f"hash mismatch: {name}")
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
        out = t.sysroot + rel
        os.makedirs(os.path.dirname(out), exist_ok=True)
        with open(out, "wb") as f:
            f.write(body)
    # glibc のリンカースクリプト（libc.so・libm.so）は /lib/… と /usr/lib/… の絶対パスを書く。sysroot の中を指すが、/lib が無いので直す
    libdir = f"{t.sysroot}/usr/lib/{t.gnu}"
    for n in ("libc.so", "libm.so"):
        p = f"{libdir}/{n}"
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
            ["-Clink-arg=" + a for a in flags.split()] + ["-Clink-arg=-fuse-ld=lld"]
            + (["-Clinker-features=-lld"] if t.deb == "amd64" else [])
        ),
        # pyo3 は、実行できない CPU の Python に尋ねられないので、版だけを渡す（build.rs も読む）
        "PYO3_CROSS_PYTHON_VERSION": "3.12",
    })
    env.pop("PYO3_PYTHON", None)
    env.pop("RUSTFLAGS", None)
    return env


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("targets", nargs="+", choices=list(TARGETS))
    ap.add_argument("--check", action="store_true", help="cargo check だけ")
    a = ap.parse_args()
    have = subprocess.run(["rustup", "target", "list", "--installed"], capture_output=True, text=True, check=True).stdout.split()
    for name in a.targets:
        t = TARGETS[name]
        if t.triple not in have:
            raise SystemExit(f"run: rustup target add {t.triple}")
        make_sysroot(t)
        cmd = ["cargo", "check" if a.check else "build", "--release", "--target", t.triple]
        cmd += [x for p in PACKAGE_NAMES for x in ("-p", p)]
        r = subprocess.run(cmd, cwd=REPO, env=env_for(t))
        if r.returncode != 0:
            raise SystemExit(f"{name}: cargo failed ({r.returncode})")
        print(f"{name}: OK (target/{t.triple}/release)")


if __name__ == "__main__":
    sys.exit(main())
