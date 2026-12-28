"""vm.py — Linux の仮想マシン（QEMU）を動かし、Windows でビルドした arrow をその中で試す（full_compile_plan.md 7-1）。

    python scripts/platforms/vm.py up x86_64            # 起動する（初めの 1 回はディスクを作る）
    python scripts/platforms/vm.py setup x86_64         # clang・lld・Python を入れる（初めの 1 回だけ）
    python scripts/platforms/vm.py push x86_64          # ビルドした arrow 一式・gate/・試験のスクリプトを ~/arrow へ写す
    python scripts/platforms/vm.py run x86_64 -- <コマンド>
    python scripts/platforms/vm.py put x86_64 <フォルダ> # フォルダを ~/arrow/<フォルダの名前> へ写す（--make で作ったものなど）
    python scripts/platforms/vm.py down x86_64

- 置き場は target/platforms/（git で追跡しない）: QEMU は qemu/ucrt64/bin、Ubuntu 24.04 のイメージは dl/img/<CPU>.img。どちらも無ければ、
  取る場所を出して止まる（インストールはしない）。
- x86-64 は Windows の仮想化（WHPX）で走る。AArch64 と RISC-V 64 は QEMU が命令を翻訳して走らせるので、数十倍遅い（clang は host_clang.py でこの PC に代わらせられる）。
- 鍵は target/platforms/vm/key に作り、この仮想マシンだけに使う。待ち受けは 127.0.0.1 だけ。
"""
import argparse
import concurrent.futures
import io
import os
import re
import socket
import struct
import subprocess
import sys
import tarfile
import time
import urllib.parse
import urllib.request

REPO = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
WORK = os.path.join(REPO, "target", "platforms")
BIN = os.path.join(WORK, "qemu", "ucrt64", "bin")
SHARE = os.path.join(WORK, "qemu", "ucrt64", "share", "qemu")
VM = os.path.join(WORK, "vm")
KEY = os.path.join(VM, "key")
NO_WINDOW = 0x0800_0000  # CREATE_NO_WINDOW
SUITES = ("noble", "noble-updates")
# rustc・cargo・C++ の標準ライブラリ・nodejs・.NET は、外部言語の import のテストだけが使う（arrow を走らせるのには要らない）
GUEST_PACKAGES = "clang-18 lld-18 libc6-dev python3 libpython3.12t64 python3-numpy python3-pandas libstdc++-13-dev rustc cargo nodejs"
# .NET 8 は RISC-V に無い。AArch64 は命令の翻訳で遅いので、CI（.github/workflows/platforms.yml）に任せる
DOTNET_PACKAGES = " dotnet-sdk-8.0 zlib1g-dev"
# 仮想マシンの中からは外のサーバーにつながらないことがあるので、パッケージはこちらで取り、~/mirror に置いて apt に入れさせる。
# 索引（InRelease）の署名とパッケージのハッシュは、ふだんどおり apt が確かめる。要らない索引（CNF・DEP-11）は送らないので、使わない指定にする
APT = "sudo apt-get -o Dir::Etc::SourceList=/home/ubuntu/mirror/sources.list -o Dir::Etc::SourceParts=/dev/null -o Acquire::Languages=none -o Acquire::IndexTargets::deb::CNF::DefaultEnabled=false -o Acquire::IndexTargets::deb::DEP-11::DefaultEnabled=false -o Acquire::IndexTargets::deb::DEP-11-icons-small::DefaultEnabled=false "
SETUP = (
    "export DEBIAN_FRONTEND=noninteractive; " + APT + "install -y -qq --no-install-recommends PACKAGES >/dev/null && "
    "sudo ln -sf /usr/bin/clang-18 /usr/local/bin/clang && sudo ln -sf /usr/bin/clang++-18 /usr/local/bin/clang++ && sudo ln -sf /usr/bin/ld.lld-18 /usr/local/bin/ld.lld && "
    "rm -rf ~/mirror && clang --version | head -1 && python3 --version"
)


class Machine:
    def __init__(self, img, port, triple, smp, mem, args):
        self.img, self.port, self.triple, self.smp, self.mem, self.args = img, port, triple, smp, mem, args


MACHINES = {
    "x86_64": Machine("amd64", 22064, "x86_64-unknown-linux-gnu", 6, 2560, ["-M", "q35", "-accel", "whpx,kernel-irqchip=off"]),
    "aarch64": Machine(
        "arm64", 22065, "aarch64-unknown-linux-gnu", 6, 2048,
        ["-M", "virt", "-cpu", "cortex-a72", "-accel", "tcg,thread=multi", "-bios", os.path.join(SHARE, "edk2-aarch64-code.fd")],
    ),
    "riscv64": Machine(
        "riscv64", 22066, "riscv64gc-unknown-linux-gnu", 6, 2048,
        ["-M", "virt,acpi=off", "-cpu", "rv64", "-accel", "tcg,thread=multi",
         "-drive", f"if=pflash,format=raw,unit=0,readonly=on,file={os.path.join(SHARE, 'edk2-riscv64-code.fd')}"],
    ),
}


def seed_iso(path, files):
    """cloud-init の設定を入れた ISO 9660（名前 CIDATA）。ファイルは根に置く 1 段だけ"""
    sec = 2048
    both16 = lambda n: struct.pack("<H", n) + struct.pack(">H", n)
    both32 = lambda n: struct.pack("<I", n) + struct.pack(">I", n)

    def record(name, lba, size, is_dir):
        body = both32(lba) + both32(size) + bytes([126, 1, 1, 0, 0, 0, 0]) + bytes([2 if is_dir else 0, 0, 0]) + both16(1)
        body += bytes([len(name)]) + name
        rec = bytes([0, 0]) + body
        if len(rec) % 2:
            rec += b"\0"
        return bytes([len(rec)]) + rec[1:]

    root_lba, first = 20, 21
    data, recs = b"", [record(b"\0", root_lba, sec, True), record(b"\1", root_lba, sec, True)]
    for name, body in sorted(files.items()):
        # Linux は大文字だけの名前を小文字にし、`;1` を落として見せる
        recs.append(record(name.upper().encode() + b".;1", first + len(data) // sec, len(body), False))
        data += body + b"\0" * (-len(body) % sec)
    root = b"".join(recs).ljust(sec, b"\0")
    total = first + len(data) // sec
    path_table = bytes([1, 0]) + struct.pack("<I", root_lba) + struct.pack("<H", 1) + b"\0\0"
    path_table_be = bytes([1, 0]) + struct.pack(">I", root_lba) + struct.pack(">H", 1) + b"\0\0"
    pvd = b"\1CD001\1\0" + b" " * 32 + b"CIDATA".ljust(32) + b"\0" * 8 + both32(total) + b"\0" * 32
    pvd += both16(1) + both16(1) + both16(sec) + both32(len(path_table)) + struct.pack("<II", 18, 0) + struct.pack(">II", 19, 0)
    pvd += record(b"\0", root_lba, sec, True) + b" " * (128 * 4 + 37 * 3) + (b"0" * 16 + b"\0") * 4 + b"\1\0"
    with open(path, "wb") as f:
        f.write(b"\0" * (16 * sec) + pvd.ljust(sec, b"\0") + b"\xffCD001\1".ljust(sec, b"\0"))
        f.write(path_table.ljust(sec, b"\0") + path_table_be.ljust(sec, b"\0") + root + data)


def ssh_args(m, tool="ssh"):
    return [tool, "-i", KEY, "-p" if tool == "ssh" else "-P", str(m.port), "-o", "StrictHostKeyChecking=no",
            "-o", f"UserKnownHostsFile={os.path.join(VM, 'known_hosts')}", "-o", "LogLevel=ERROR", "-o", "ConnectTimeout=5",
            "-o", "ServerAliveInterval=15", "-o", "ServerAliveCountMax=20"]


def ssh(m, command, **kw):
    return subprocess.run(ssh_args(m) + ["ubuntu@127.0.0.1", command], **kw)


def pid_file(name):
    return os.path.join(VM, f"{name}.pid")


def up(name, m, wait):
    os.makedirs(VM, exist_ok=True)
    base = os.path.join(WORK, "dl", "img", f"{m.img}.img")
    exe = os.path.join(BIN, f"qemu-system-{name}.exe")
    if not os.path.exists(exe):
        raise SystemExit(f"no {exe}: unpack QEMU for Windows there (MSYS2's mingw-w64-ucrt-x86_64-qemu and its dependencies)")
    if not os.path.exists(base):
        raise SystemExit(f"no {base}: get the Ubuntu 24.04 cloud image for {m.img} from https://cloud-images.ubuntu.com/")
    if not os.path.exists(KEY):
        subprocess.run(["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-C", "arrow-vm", "-f", KEY], check=True)
    disk = os.path.join(VM, f"{name}.qcow2")
    if not os.path.exists(disk):
        img = os.path.join(BIN, "qemu-img.exe")
        subprocess.run([img, "create", "-q", "-f", "qcow2", "-b", base, "-F", "qcow2", disk, "12G"], check=True)
        # 作り直した仮想マシンは、鍵も新しくなる
        subprocess.run(["ssh-keygen", "-q", "-R", f"[127.0.0.1]:{m.port}", "-f", os.path.join(VM, "known_hosts")], capture_output=True)
    seed = os.path.join(VM, f"{name}-seed.iso")
    user = "#cloud-config\nssh_pwauth: false\nssh_authorized_keys:\n  - " + open(KEY + ".pub").read().strip() + "\npackage_update: false\n"
    seed_iso(seed, {"user-data": user.encode(), "meta-data": f"instance-id: arrow-{name}\nlocal-hostname: arrow-{name}\n".encode()})
    log = os.path.join(VM, f"{name}.log")
    cmd = [exe, *m.args, "-smp", str(m.smp), "-m", str(m.mem), "-display", "none", "-monitor", "none", "-serial", f"file:{log}",
           "-drive", f"if=virtio,format=qcow2,file={disk},cache=unsafe,discard=unmap,detect-zeroes=unmap", "-drive", f"if=virtio,format=raw,readonly=on,file={seed}",
           "-netdev", f"user,id=n0,hostfwd=tcp:127.0.0.1:{m.port}-:22", "-device", "virtio-net-pci,netdev=n0", "-device", "virtio-rng-pci"]
    with socket.socket() as s:
        if s.connect_ex(("127.0.0.1", m.port)) == 0:
            print(f"{name}: already running")
            return
    err = open(os.path.join(VM, f"{name}.err"), "w")
    p = subprocess.Popen(cmd, stdin=subprocess.DEVNULL, stdout=err, stderr=err, creationflags=NO_WINDOW, cwd=VM)
    open(pid_file(name), "w").write(str(p.pid))
    print(f"{name}: started (pid {p.pid}, log {log})")
    end = time.time() + wait
    while time.time() < end:
        if p.poll() is not None:
            raise SystemExit(f"{name}: QEMU stopped ({p.returncode}): " + open(err.name).read()[-800:])
        if ssh(m, "true", capture_output=True).returncode == 0:
            print(f"{name}: ssh is up after {wait - (end - time.time()):.0f} s")
            return
        time.sleep(3)
    raise SystemExit(f"{name}: no ssh within {wait} s (see {log})")


def push(name, m, only):
    """arrow 一式と gate/ と試験のスクリプトを 1 つの tar で送る"""
    rel = os.path.join(REPO, "target", m.triple, "release")
    buf = io.BytesIO()
    with tarfile.open(fileobj=buf, mode="w:gz", compresslevel=1) as tar:
        def add(path, arc, mode=None):
            info = tar.gettarinfo(path, arc)
            info.uid = info.gid = 1000
            info.uname = info.gname = "ubuntu"
            info.mode = mode or 0o644
            with open(path, "rb") as f:
                tar.addfile(info, f)
        if only in ("all", "bin"):
            for f in ("arrow", "libarrow_runtime.so", "arrow_launcher", "arrow_standalone", "libarrow_standalone_rt.a"):
                if os.path.exists(os.path.join(rel, f)):
                    add(os.path.join(rel, f), f"arrow/bin/{f}", 0o755)
            # プログラムのリンクに使う名前だけのライブラリ（cross_build.py が作る。配るもの --package と同じ置き場）
            link = os.path.join(WORK, "link", m.img)
            for f in sorted(os.listdir(link)) if os.path.isdir(link) else []:
                add(os.path.join(link, f), f"arrow/bin/lib/{f}")
            # 標準ライブラリは arrow の隣から読む（metafn_env_plan.md D-10）
            for f in subprocess.run(["git", "ls-files", "std_lib"], cwd=REPO, capture_output=True, check=True).stdout.decode("utf-8").split():
                add(os.path.join(REPO, f), "arrow/bin/" + f)
        if only in ("all", "gate"):
            tracked = subprocess.run(["git", "ls-files", "-z", "--cached", "--others", "--exclude-standard", "gate", "bridge"], cwd=REPO,
                                     capture_output=True, check=True).stdout.decode("utf-8").split("\0")
            for f in tracked:
                if f and "/obj/" not in f and "/bin/" not in f and os.path.isfile(os.path.join(REPO, f)):
                    add(os.path.join(REPO, f), "arrow/repo/" + f)
        for f in ("platform_gate.py", "made_programs.py", "cli_errors.py", "target_ir.py"):
            p = os.path.join(REPO, "scripts", "platforms", f)
            if os.path.exists(p):
                add(p, "arrow/repo/scripts/platforms/" + f)
    data = buf.getvalue()
    clean = "rm -rf ~/arrow/repo/gate; " if only in ("all", "gate") else ""
    ssh(m, clean + "tar -xzf - -C ~", input=data, check=True)
    print(f"{name}: pushed {len(data) / 1e6:.0f} MB ({only})")


def put(name, m, folder):
    """フォルダを ~/arrow へ写す。数 GB になりうるので、メモリに溜めずに流す"""
    folder = os.path.abspath(folder)
    arc = "arrow/" + os.path.basename(folder)
    p = subprocess.Popen(ssh_args(m) + ["ubuntu@127.0.0.1", f"rm -rf ~/{arc}; tar -xf - -C ~"], stdin=subprocess.PIPE)
    with tarfile.open(fileobj=p.stdin, mode="w|") as tar:
        tar.add(folder, arc)
    p.stdin.close()
    if p.wait() != 0:
        raise SystemExit(f"{name}: cannot copy {folder} ({p.returncode})")
    print(f"{name}: ~/{arc}")


def fetch(url):
    with urllib.request.urlopen(url, timeout=120) as r:
        return r.read()


def send(m, files):
    """{仮想マシンの ~ からのパス: 中身} を 1 つの tar で送る"""
    buf = io.BytesIO()
    with tarfile.open(fileobj=buf, mode="w") as tar:
        for path, body in files.items():
            info = tarfile.TarInfo(path)
            info.size, info.mode = len(body), 0o644
            tar.addfile(info, io.BytesIO(body))
    ssh(m, "tar -xf - -C ~", input=buf.getvalue(), check=True)


def setup(name, m):
    """clang・lld・Python を入れる（索引 → 要るパッケージの一覧 → パッケージ、の順にこちらで取って送る）"""
    packages = GUEST_PACKAGES + (DOTNET_PACKAGES if m.img == "amd64" else "")
    have = "clang++ --version && rustc --version && cargo --version && node --version && ls /usr/lib/*/libpython3.12.so.1.0 && python3 -c 'import numpy, pandas'"
    have += " && ls ~/.nuget/NuGet/NuGet.Config" if m.img == "amd64" else ""
    if ssh(m, have, capture_output=True).returncode == 0:
        print(f"{name}: already set up")
        return 0
    site = "https://archive.ubuntu.com/ubuntu/" if m.img == "amd64" else "https://ports.ubuntu.com/ubuntu-ports/"
    index = [f"dists/{s}/InRelease" for s in SUITES]
    index += [f"dists/{s}/{c}/binary-{m.img}/Packages.xz" for s in SUITES for c in ("main", "universe")]
    with concurrent.futures.ThreadPoolExecutor(6) as pool:
        files = {"mirror/" + p: b for p, b in zip(index, pool.map(lambda p: fetch(site + p), index))}
        lines = [f"deb [signed-by=/usr/share/keyrings/ubuntu-archive-keyring.gpg] file:/home/ubuntu/mirror {s} main universe" for s in SUITES]
        files["mirror/sources.list"] = ("\n".join(lines) + "\n").encode()
        send(m, files)
        ssh(m, "chmod o+x ~; " + APT + "update -qq 2>&1 | grep -v '^W:'")
        r = ssh(m, APT + "install --print-uris -y -qq --no-install-recommends " + packages, capture_output=True, text=True)
        debs = re.findall(r"^'file:/home/ubuntu/mirror/([^']+)'", r.stdout, re.M)
        if not debs:
            raise SystemExit(f"{name}: apt gave no package list: {r.stdout[-400:]}{r.stderr[-800:]}")
        urls = [urllib.parse.unquote(d) for d in debs]
        send(m, {"mirror/" + d: b for d, b in zip(urls, pool.map(lambda d: fetch(site + urllib.parse.quote(d)), urls))})
        print(f"{name}: {len(urls)} packages sent")
    r = ssh(m, SETUP.replace("PACKAGES", packages)).returncode
    if r == 0 and m.img == "amd64":
        nuget(m)
    return r


def nuget(m):
    """C# の NativeAOT（cs-dll のテスト）が使う NuGet のパッケージを送る。版は SDK が決めている"""
    text = ssh(m, "cat /usr/lib/dotnet/sdk/*/Microsoft.NETCoreSdk.BundledVersions.props", capture_output=True, text=True, check=True).stdout
    ilc = re.search(r'<KnownILCompilerPack [^>]*TargetFramework="net8.0"[^>]*ILCompilerPackVersion="([^"]+)"', text, re.S).group(1)
    link = re.search(r'<KnownILLinkPack [^>]*TargetFramework="net8.0"[^>]*ILLinkPackVersion="([^"]+)"', text, re.S).group(1)
    files = {}
    for name, version in (("microsoft.dotnet.ilcompiler", ilc), ("runtime.linux-x64.microsoft.dotnet.ilcompiler", ilc), ("microsoft.net.illink.tasks", link),
                          ("microsoft.netcore.app.runtime.linux-x64", ilc), ("microsoft.aspnetcore.app.runtime.linux-x64", ilc)):
        files[f"nuget/{name}.{version}.nupkg"] = fetch(f"https://api.nuget.org/v3-flatcontainer/{name}/{version}/{name}.{version}.nupkg")
    config = '<configuration><packageSources><clear /><add key="local" value="/home/ubuntu/nuget" /></packageSources></configuration>'
    files[".nuget/NuGet/NuGet.Config"] = config.encode()
    send(m, files)
    print(f"NuGet: {len(files) - 1} packages sent (ILCompiler {ilc})")


def down(name, m):
    ssh(m, "sudo poweroff", capture_output=True)
    if os.path.exists(pid_file(name)):
        pid = open(pid_file(name)).read().strip()
        for _ in range(40):
            alive = subprocess.run(["tasklist", "/FI", f"PID eq {pid}", "/FI", "IMAGENAME eq qemu-system-*"], capture_output=True, text=True, errors="replace").stdout
            if pid not in alive:
                break
            time.sleep(1)
        else:
            subprocess.run(["taskkill", "/F", "/PID", pid], capture_output=True)
        os.remove(pid_file(name))
    print(f"{name}: stopped")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("action", choices=["up", "setup", "push", "run", "put", "pull", "down"])
    ap.add_argument("machine", choices=list(MACHINES))
    ap.add_argument("--wait", type=int, default=100)
    ap.add_argument("--only", choices=["all", "bin", "gate", "script"], default="all")
    ap.add_argument("rest", nargs="*")
    a = ap.parse_args()
    m = MACHINES[a.machine]
    if a.action == "up":
        up(a.machine, m, a.wait)
    elif a.action == "setup":
        return setup(a.machine, m)
    elif a.action == "push":
        push(a.machine, m, a.only)
    elif a.action == "run":
        return ssh(m, " ".join(a.rest)).returncode
    elif a.action == "put":
        put(a.machine, m, *a.rest)
    elif a.action == "pull":
        src, dst = a.rest
        return subprocess.run(ssh_args(m, "scp") + ["-r", f"ubuntu@127.0.0.1:{src}", dst]).returncode
    else:
        down(a.machine, m)
    return 0


if __name__ == "__main__":
    sys.exit(main())
