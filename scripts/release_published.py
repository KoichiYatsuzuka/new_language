"""release_published.py — GitHub Releases に公開した版を取ってきて、配布先の中身をそれに入れ替える（release スキルの最後の段）。

    python -X utf8 scripts/release_published.py 1.0.2 [--deploy ../Arrow] [--downloads <取ってあるファイルのフォルダ>]

`release.ps1` が配布先に置くのは、この PC で作った Windows x86-64 のものだけで、`--target` の部品は入らない。公開した版は、部品も含めて同じ
ソースから作ってあるので、入れ替えれば `--target` も使え、配布先が利用者の手に渡るものと同じになる。

1. 圧縮ファイル（Windows x86-64 と、全部の相手の部品）を取り、`SHA256SUMS.txt` と照らす。`--downloads` にあるものは取らない。
2. 配布先に触る前に、`check_package.py` で確かめる（全部の相手の `--target` を含む）。
3. 今あるもの（`old` のほか全部）を `old/v<版>/` へ移し、新しいものを置く。同じ版（`release.ps1` が置いたもの）は `old/v<版>-local/` へ移す。
   途中で失敗したら、元に戻す。`ar_config.json` は、今のものに、ひな形にだけある節を足したもの。
4. 置いた場所で動くかを、`release_smoke.ps1` で確かめる。

最後の行は `RELEASE-PUBLISHED: ok`。だめなら exit 1。Python 3.8 以降の標準ライブラリだけを使う。
"""
import argparse
import hashlib
import os
import re
import shutil
import subprocess
import sys
import tempfile
import urllib.error
import urllib.request

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.dirname(HERE)
sys.path.insert(0, os.path.join(HERE, "platforms"))
from check_package import extract

RELEASES = "https://github.com/KoichiYatsuzuka/new_language/releases/download"
SUMS = "SHA256SUMS.txt"
SETTINGS = "ar_config.json"


def sha256(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for block in iter(lambda: f.read(1 << 20), b""):
            h.update(block)
    return h.hexdigest()


def download(version, name, folder):
    url = f"{RELEASES}/v{version.replace('.', '_')}/{name}"
    print(f"  downloading {name}", flush=True)
    try:
        with urllib.request.urlopen(url, timeout=60) as r, open(os.path.join(folder, name), "wb") as f:
            shutil.copyfileobj(r, f)
    except urllib.error.HTTPError as e:
        raise SystemExit(f"{url}: {e} (is arrow {version} published yet?)")


def fetch(version, folder):
    """使う圧縮ファイルを `folder` にそろえて、(この PC のもの, [相手の部品]) を返す"""
    if not os.path.exists(os.path.join(folder, SUMS)):
        download(version, SUMS, folder)
    with open(os.path.join(folder, SUMS), encoding="utf-8") as f:
        lines = [line.split() for line in f if line.strip()]
    sums = {name.lstrip("*"): digest for digest, name in lines}
    main_archive = f"arrow-{version}-windows-x86_64.zip"
    parts = sorted(n for n in sums if n.startswith(f"arrow-{version}-target-"))
    if main_archive not in sums or not parts:
        raise SystemExit(f"{SUMS} has no {main_archive}, or no parts for other systems: {sorted(sums)}")
    for name in [main_archive] + parts:
        path = os.path.join(folder, name)
        if not os.path.exists(path):
            download(version, name, folder)
        if sha256(path) != sums[name]:
            raise SystemExit(f"{path} is not the published file (its hash is not the one in {SUMS})")
    print(f"  {1 + len(parts)} archives have the published hashes", flush=True)
    return os.path.join(folder, main_archive), [os.path.join(folder, n) for n in parts]


def deployed_version(deploy):
    found = [m.group(1) for m in (re.fullmatch(r"arrow-([0-9.]+)\.vsix", f) for f in os.listdir(deploy)) if m]
    if len(found) != 1:
        raise SystemExit(f"cannot tell the deployed version: {len(found)} arrow-<version>.vsix in {deploy}")
    return found[0]


def swap(new, deploy, backup, keep):
    """`deploy` の中身（`keep` のほか）を `backup` へ、`new` の中身を `deploy` へ移す。途中で失敗したら、移したものを戻す"""
    moves = [(os.path.join(deploy, f), os.path.join(backup, f)) for f in sorted(os.listdir(deploy)) if f not in keep]
    moves += [(os.path.join(new, f), os.path.join(deploy, f)) for f in sorted(os.listdir(new))]
    os.makedirs(backup)
    done = []
    try:
        for source, target in moves:
            os.rename(source, target)
            done.append((source, target))
    except OSError as e:
        for source, target in reversed(done):
            os.rename(target, source)
        os.rmdir(backup)
        raise SystemExit(f"{e}\neverything was put back (is a program of {deploy} running?)")


def main():
    ap = argparse.ArgumentParser(formatter_class=argparse.RawDescriptionHelpFormatter, description=__doc__)
    ap.add_argument("version")
    ap.add_argument("--deploy", default=os.path.join(os.path.dirname(REPO), "Arrow"), help="配布先（既定はリポジトリの隣の Arrow）")
    ap.add_argument("--downloads", help="圧縮ファイルの置き場。無いものだけを取る（既定は一時フォルダ）")
    a = ap.parse_args()
    deploy = os.path.abspath(a.deploy)
    before = deployed_version(deploy)
    backup = os.path.join(deploy, "old", f"v{before}" + ("-local" if before == a.version else ""))
    unpacked = os.path.join(deploy, f"new-{a.version}")
    for folder in (backup, unpacked):
        if os.path.exists(folder):
            raise SystemExit(f"{folder} exists already (never overwritten: move it away first)")

    with tempfile.TemporaryDirectory(prefix="arrow_published_") as work:
        print(f"== the published files of arrow {a.version}", flush=True)
        main_archive, parts = fetch(a.version, os.path.abspath(a.downloads) if a.downloads else work)
        print("== check them, before the deploy folder is touched", flush=True)
        python = [sys.executable, "-B", "-X", "utf8"]
        checked = subprocess.run(python + [os.path.join(HERE, "platforms", "check_package.py"), main_archive, "--target-parts"] + parts)
        if checked.returncode:
            raise SystemExit(f"the published files do not work here, and {deploy} is unchanged")
        print(f"== put them into {deploy}", flush=True)
        try:
            extract(main_archive, unpacked)
            new = os.path.join(unpacked, f"arrow-{a.version}-windows-x86_64")
            for archive in parts:
                extract(archive, new)
            template = os.path.join(REPO, "packaging", SETTINGS)
            helper = os.path.join(HERE, "release_files.py")
            subprocess.run(python + [helper, "config", template, os.path.join(deploy, SETTINGS), os.path.join(new, SETTINGS)], check=True)
            swap(new, deploy, backup, {"old", os.path.basename(unpacked)})
        finally:
            shutil.rmtree(unpacked, ignore_errors=True)
    print(f"  arrow {before} is now in {backup}")
    print("== run it in place", flush=True)
    smoke = ["powershell", "-NoProfile", "-ExecutionPolicy", "Bypass", "-File", os.path.join(HERE, "release_smoke.ps1"), "-ArrowDir", deploy]
    if subprocess.run(smoke).returncode:
        raise SystemExit(f"arrow {a.version} is in {deploy}, but does not work there; the former files are in {backup}")
    print("RELEASE-PUBLISHED: ok")


if __name__ == "__main__":
    main()
