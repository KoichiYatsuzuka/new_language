# release_files.py — release.ps1 が使う、ファイルの中身を書き換える処理（版の番号・配布用の ar_config.json・コミットメッセージ）。
#
# PowerShell 5.1 で読み書きすると日本語を含むファイルが cp932 として壊れるので、書き換えはこちらで行う
# （BOM と改行コードはそのまま残す）。
#
#   python -X utf8 scripts/release_files.py bump    <repo> <old> <new>
#   python -X utf8 scripts/release_files.py config  <template> <deployed_config|-> <out>
#   python -X utf8 scripts/release_files.py std_lib <repo> <deploy_dir>
#   python -X utf8 scripts/release_files.py message <out> <prev> <new> <deploy_dir> [<trailer>]

import json
import re
import shutil
import subprocess
import sys
from pathlib import Path

BOM = b"\xef\xbb\xbf"

# 版の番号が書かれている場所。（ファイル, 正規表現（版の番号は {v}）, 一致すべき数）。
# 一致の数が違えば書き換えずに止める（どこかの形が変わったのに黙って一部だけ上げない）。
VERSION_SITES = [
    ("Cargo.toml", r'(name = "arrow"\r?\nversion = "){v}(")', 1),
    ("crates/arrow-frontend/Cargo.toml", r'(name = "arrow-frontend"\r?\nversion = "){v}(")', 1),
    ("vscode-extension/package.json", r'(?m)(^  "version": "){v}(",)', 1),
    ("vscode-extension/package-lock.json", r'(?m)(^  "version": "){v}(",)', 1),
    ("vscode-extension/make-vsix.ps1", r'(arrow-){v}(\.vsix)', 1),
    ("vscode-extension/make-vsix.ps1", r'(Id="arrow" Version="){v}(")', 1),
]


def read_text(path: Path):
    data = path.read_bytes()
    bom = data.startswith(BOM)
    return (data[3:] if bom else data).decode("utf-8"), bom


def write_text(path: Path, text: str, bom: bool):
    data = text.encode("utf-8")
    path.write_bytes((BOM + data) if bom else data)


def bump(repo: str, old: str, new: str):
    root = Path(repo)
    pending = {}
    for rel, pattern, expected in VERSION_SITES:
        path = root / rel
        text, bom = pending.get(rel) or read_text(path)
        regex = re.compile(pattern.format(v=re.escape(old)))
        text, n = regex.subn(lambda m: m.group(1) + new + m.group(2), text)
        if n != expected:
            sys.exit(f"bump: {rel}: expected {expected} match(es) of {pattern.format(v=old)!r}, found {n} (nothing written)")
        pending[rel] = (text, bom)
    for rel, (text, bom) in pending.items():
        write_text(root / rel, text, bom)
        print(f"  {rel}: {old} -> {new}")


def config(template: str, deployed: str, out: str):
    # 配布先の設定は利用者のもの: そのまま残し、ひな形にあって配布先に無い節だけを足す
    new = json.loads(read_text(Path(template))[0])
    kept = json.loads(read_text(Path(deployed))[0]) if deployed != "-" else {}
    for section, values in new.items():
        if section not in kept:
            kept[section] = values
            print(f"  added section '{section}' (from {Path(template).name})")
    write_text(Path(out), json.dumps(kept, indent=2, ensure_ascii=False) + "\n", False)


def std_lib_files(repo: str):
    """標準ライブラリの、git で追跡しているファイル（リポジトリからの相対・`/` 区切り）。手元で作った `.arc` / `.ars` は配らない。"""
    out = subprocess.run(["git", "-C", repo, "ls-files", "-z", "std_lib"], capture_output=True, check=True).stdout
    files = [f for f in out.decode("utf-8").split("\0") if f]
    if not files:
        sys.exit("std_lib: no tracked file (arrow.exe reads the standard library from next to itself)")
    return files


def std_lib(repo: str, deploy_dir: str):
    target = Path(deploy_dir) / "std_lib"
    if target.exists():
        sys.exit(f"std_lib: {target} already exists (the previous one must be moved away first)")
    files = std_lib_files(repo)
    for rel in files:
        to = Path(deploy_dir) / rel
        to.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(Path(repo) / rel, to)
    print(f"  std_lib: {len(files)} file(s)")


def message(out: str, prev: str, new: str, deploy_dir: str, trailer: str = ""):
    text = (
        f"バージョンを {new} にする（arrow・arrow-frontend・VS Code 拡張）\n"
        f"\n"
        f"配布先（{deploy_dir}）の {prev} の exe・ar_config.json・VSIX を old\\v{prev} へ退避し、この版を {new} として\n"
        f"配置するため。VSIX の名前も arrow-{new}.vsix に変わる（make-vsix.ps1）。\n"
    )
    if trailer:
        text += f"\n{trailer}\n"
    write_text(Path(out), text, False)


if __name__ == "__main__":
    cmd, args = sys.argv[1], sys.argv[2:]
    {"bump": bump, "config": config, "std_lib": std_lib, "message": message}[cmd](*args)
