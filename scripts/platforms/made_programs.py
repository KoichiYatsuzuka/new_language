"""made_programs.py — 目標 1・2 のプログラムを作る機械と走らせる機械を分けるときの、プログラムの受け渡し（full_compile_plan.md 8-1・目標 5 の試験）。

作る側（どの OS・CPU でもよい）:   platform_gate.py --bin <arrow のフォルダ> --make <フォルダ> --target linux-aarch64
相手の機械:                        platform_gate.py --bin <その機械の arrow> --made <フォルダ> --parts goal1,goal2

<フォルダ>/<部分>/programs.json    作った OS・CPU・相手・テストごとの結果（終了コード・表示・できたファイル）
<フォルダ>/<部分>/blobs/<ハッシュ>.gz    できたファイルの中身。同じ中身（付属 DLL など）は 1 つだけ持つ

作る側は何も判定しない。作れなかったものも結果ごと送り、判定は全部、相手の機械で行う（そこで作ったときと同じ規則になる）。
"""
import gzip
import hashlib
import json
import os
import threading

FORMAT = 1


def source_id(text):
    """テストのソースの見分け（改行の違いは `platform_gate.read` が揃えている）"""
    return hashlib.sha256(text.encode("utf-8")).hexdigest()


class Writer:
    """作る側"""

    def __init__(self, folder, part, made_on, target):
        self.dir = os.path.join(folder, part)
        if os.path.exists(self.dir):
            raise SystemExit(f"{self.dir} already exists; give --make a new folder")
        os.makedirs(os.path.join(self.dir, "blobs"))
        self.head = {"format": FORMAT, "made_on": made_on, "target": target}
        self.programs, self.seen, self.lock = {}, set(), threading.Lock()

    def add(self, rel, source, exit_code, out, err, folder):
        """テスト `rel` の結果と、できたフォルダ `folder` の中身を足す（`exit_code` の None は時間切れ）"""
        files, dirs = {}, []
        for base, ds, fs in os.walk(folder):
            under = lambda n: os.path.relpath(os.path.join(base, n), folder).replace(os.sep, "/")
            dirs += [under(d) for d in ds]
            for f in fs:
                with open(os.path.join(base, f), "rb") as h:
                    files[under(f)] = self.blob(h.read())
        entry = {"source": source_id(source), "exit": exit_code, "out": out, "err": err, "files": files, "dirs": dirs}
        with self.lock:
            self.programs[rel] = entry

    def blob(self, data):
        name = hashlib.sha256(data).hexdigest()
        with self.lock:
            new = name not in self.seen
            self.seen.add(name)
        if new:
            with open(os.path.join(self.dir, "blobs", name + ".gz"), "wb") as f:
                f.write(gzip.compress(data, 1))
        return name

    def close(self):
        with open(os.path.join(self.dir, "programs.json"), "w", encoding="utf-8") as f:
            json.dump(dict(self.head, programs=self.programs), f, ensure_ascii=False)


class Reader:
    """相手の機械の側"""

    def __init__(self, folder, part):
        self.dir = os.path.join(folder, part)
        path = os.path.join(self.dir, "programs.json")
        if not os.path.isfile(path):
            raise SystemExit(f"no {path}: make it with platform_gate.py --make")
        with open(path, encoding="utf-8") as f:
            head = json.load(f)
        if head["format"] != FORMAT:
            raise SystemExit(f"{path} has format {head['format']}, not {FORMAT}")
        self.made_on, self.target, self.programs = head["made_on"], head["target"], head["programs"]

    def unpack(self, rel, source, folder):
        """テスト `rel` のファイルを `folder` に置き、(だめな理由, 終了コード, 標準出力, エラーの表示) を返す"""
        p = self.programs.get(rel)
        if p is None:
            return f"not in {self.dir}", None, "", ""
        if p["source"] != source_id(source):
            return "made from a different version of the test", None, "", ""
        for d in p["dirs"]:
            os.makedirs(os.path.join(folder, *d.split("/")), exist_ok=True)
        for name, blob in p["files"].items():
            with open(os.path.join(self.dir, "blobs", blob + ".gz"), "rb") as f:
                data = gzip.decompress(f.read())
            if hashlib.sha256(data).hexdigest() != blob:
                raise SystemExit(f"{self.dir}: blob {blob} is damaged")
            with open(os.path.join(folder, *name.split("/")), "wb") as f:
                f.write(data)
        return None, p["exit"], p["out"], p["err"]
