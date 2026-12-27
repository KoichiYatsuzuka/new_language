"""host_clang.py — 仮想マシンの中の arrow が呼ぶ clang を、この PC の clang に代わらせる（full_compile_plan.md 7-6）。

    python scripts/platforms/host_clang.py aarch64      # 待ち受ける（Ctrl-C で終わり）
    python scripts/platforms/vm.py run aarch64 -- "cd ~/arrow/repo && PATH=~/host_clang:$PATH python3 scripts/platforms/platform_gate.py --bin ../bin"

- x86-64 のほかの仮想マシンは命令を翻訳して走るので、clang が数十倍遅い。目標 1・2 の試験はプログラムを約 1,700 個作るので、そのままでは終わらない。
- 仮想マシンの ~/host_clang/clang は、引数と入力のファイルを 10.0.2.2（QEMU から見たこの PC）へ送り、できたファイルを受け取る小さなプログラム。
  arrow が渡す引数（`clang -O3 -shared -o x.so x.ll -fPIC ...`・`clang -O2 -o program.exe m0.o ... <静的ライブラリ> ...`）だけを扱う。C のソース
  （試験の部品。隣のヘッダを読む）は、仮想マシンの clang（/usr/local/bin/clang・`vm.py setup` が置く）に任せる。
- 静的ライブラリ（.a）は送らず、この PC の target/<rust の target>/release の同じ名前のものを使う。⚠ `vm.py push` した後に作り直さないこと。
- ⚠ 機械語を作るのがこの PC の clang（版は仮想マシンのものと違う）になる。仮想マシンの clang で通ることは、`.arc` の作成（`--parts arcs`）で見る。
"""
import argparse
import os
import secrets
import socketserver
import struct
import subprocess
import sys
import tempfile
import threading

import cross_build
import vm

CLIENT = r"""
#include <arpa/inet.h>
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <unistd.h>

static int sock;
static void fail(const char *what) { perror(what); exit(70); }
static void put(const void *p, size_t n) {
    for (const char *c = p; n;) { ssize_t k = write(sock, c, n); if (k <= 0) fail("host_clang: send"); c += k; n -= k; }
}
static void get(void *p, size_t n) {
    for (char *c = p; n;) { ssize_t k = read(sock, c, n); if (k <= 0) fail("host_clang: receive"); c += k; n -= k; }
}
static void put_bytes(const void *p, uint64_t n) { put(&n, 8); put(p, n); }
static char *get_bytes(uint64_t *n) { get(n, 8); char *p = malloc(*n + 1); if (!p) fail("malloc"); get(p, *n); return p; }

int main(int argc, char **argv) {
    if (argc == 2 && !strcmp(argv[1], "--version")) { puts("clang of the host (host_clang.py)"); return 0; }
    for (int i = 1; i < argc; i++) {
        const char *dot = strrchr(argv[i], '.');
        if (argv[i][0] != '-' && dot && !strcmp(dot, ".c")) { execv("/usr/local/bin/clang", argv); fail("/usr/local/bin/clang"); }
    }
    struct sockaddr_in to = {.sin_family = AF_INET, .sin_port = htons(PORT)};
    inet_pton(AF_INET, "10.0.2.2", &to.sin_addr);
    sock = socket(AF_INET, SOCK_STREAM, 0);
    if (connect(sock, (struct sockaddr *)&to, sizeof to)) fail("host_clang: connect");
    put(TOKEN, 32);
    uint32_t n = argc - 1;
    put(&n, 4);
    const char *out = NULL;
    for (int i = 1; i < argc; i++) {
        const char *a = argv[i], *dot = strrchr(a, '.');
        struct stat st;
        char kind = 'a';
        if (!strcmp(argv[i - 1], "-o")) { kind = 'o'; out = a; }
        else if (a[0] != '-' && dot && !strcmp(dot, ".a")) kind = 'l';
        else if (a[0] != '-' && !stat(a, &st) && S_ISREG(st.st_mode)) kind = 'f';
        put(&kind, 1);
        put_bytes(a, strlen(a));
        if (kind == 'f') {
            int fd = open(a, O_RDONLY);
            char *body = malloc(st.st_size + 1);
            if (fd < 0 || !body || read(fd, body, st.st_size) != st.st_size) fail(a);
            put_bytes(body, st.st_size);
            close(fd);
        }
    }
    uint32_t code;
    uint64_t len;
    get(&code, 4);
    char *err = get_bytes(&len);
    fwrite(err, 1, len, stderr);
    char *body = get_bytes(&len);
    if (code == 0 && out) {
        int fd = open(out, O_WRONLY | O_CREAT | O_TRUNC, 0755);
        if (fd < 0) fail(out);
        for (uint64_t at = 0; at < len;) { ssize_t k = write(fd, body + at, len - at); if (k <= 0) fail(out); at += k; }
        close(fd);
    }
    return code;
}
"""


def recv(conn, n):
    parts = []
    while n:
        b = conn.recv(min(n, 1 << 20))
        if not b:
            raise ConnectionError("the client closed the connection")
        parts.append(b)
        n -= len(b)
    return b"".join(parts)


def recv_bytes(conn):
    return recv(conn, struct.unpack("<Q", recv(conn, 8))[0])


def compile_one(conn, target, flags, slots):
    """1 回の呼び出しを受け取り、この PC の clang で走らせて、(終了コード, stderr, できたもの) を返す"""
    with tempfile.TemporaryDirectory(prefix="ar_host_clang_") as work:
        args, out, seen = [], None, set()
        for _ in range(struct.unpack("<I", recv(conn, 4))[0]):
            kind = recv(conn, 1)
            text = recv_bytes(conn).decode("utf-8")
            if kind == b"l":
                text = os.path.join(cross_build.REPO, "target", target.triple, "release", os.path.basename(text))
            elif kind == b"a" and text.startswith("-L"):
                # arrow の隣の lib/（名前だけのライブラリ・8-5）。`vm.py push` が写した、元のものを使う
                text = "-L" + target.link_libs
            elif kind in (b"f", b"o"):
                name = os.path.basename(text)
                if name in seen:
                    raise SystemExit(f"two files are named {name}")
                seen.add(name)
                text = name
                if kind == b"f":
                    with open(os.path.join(work, name), "wb") as f:
                        f.write(recv_bytes(conn))
                else:
                    out = os.path.join(work, name)
            args.append(text)
        with slots:
            r = subprocess.run(["clang", *flags, *args], cwd=work, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
        body = b""
        if r.returncode == 0 and out:
            with open(out, "rb") as f:
                body = f.read()
        return r.returncode & 0xFF, r.stderr, body


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("machine", choices=list(vm.MACHINES))
    ap.add_argument("--jobs", type=int, default=6)
    a = ap.parse_args()
    machine = vm.MACHINES[a.machine]
    target = cross_build.TARGETS["linux-" + a.machine]
    flags = [f"--target={target.gnu}", f"--sysroot={target.sysroot}", "-fuse-ld=lld", "-Wno-unused-command-line-argument"]
    if a.machine == "riscv64":
        # `-c` で作るものの浮動小数の渡し方（lp64d）を、Rust の target（riscv64gc）と揃える
        flags += ["-march=rv64gc", "-mabi=lp64d"]
    token = secrets.token_hex(16)
    slots = threading.Semaphore(a.jobs)

    class Handler(socketserver.BaseRequestHandler):
        def handle(self):
            if recv(self.request, 32).decode("ascii", "replace") != token:
                return
            code, err, body = compile_one(self.request, target, flags, slots)
            self.request.sendall(struct.pack("<I", code) + struct.pack("<Q", len(err)) + err + struct.pack("<Q", len(body)) + body)

    socketserver.ThreadingTCPServer.daemon_threads = True
    socketserver.ThreadingTCPServer.request_queue_size = 64
    with socketserver.ThreadingTCPServer(("127.0.0.1", 0), Handler) as server, tempfile.TemporaryDirectory() as work:
        src, exe = os.path.join(work, "client.c"), os.path.join(work, "clang")
        with open(src, "w", encoding="utf-8") as f:
            f.write(f'#define PORT {server.server_address[1]}\n#define TOKEN "{token}"\n' + CLIENT)
        subprocess.run(["clang", *flags, "-O2", "-static", "-o", exe, src], check=True)
        with open(exe, "rb") as f:
            vm.send(machine, {"host_clang/clang": f.read()})
        vm.ssh(machine, "chmod 755 ~/host_clang/clang", check=True)
        print(f"{a.machine}: ~/host_clang/clang runs this machine's clang ({a.jobs} at a time)", flush=True)
        try:
            server.serve_forever()
        except KeyboardInterrupt:
            pass
    return 0


if __name__ == "__main__":
    sys.exit(main())
