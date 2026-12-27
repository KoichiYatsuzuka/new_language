"""native_py_refcounts.ar の相手: 呼ばれている間の CPython の参照カウントを返すクラスと、同じ形を CPython で書いたときの数。

数そのものは CPython の版で変わるので、決め打ちの数とは比べず `expected` で得る。
"""
import sys

SEEN: list[int] = []


class Node:
    def __init__(self) -> None:
        self.kid: "Node" = None
        self.items = {}

    def count_self(self) -> int:
        return sys.getrefcount(self)

    def me(self) -> "Node":
        return self

    def __getitem__(self, k) -> "Node":
        return self.items[k]

    def __setitem__(self, k, v) -> None:
        SEEN.append(sys.getrefcount(self))

    def __setattr__(self, k, v) -> None:
        SEEN.append(sys.getrefcount(self))
        object.__setattr__(self, k, v)


def node() -> Node:
    n = Node()
    n.items["a"] = Node()
    object.__setattr__(n, "kid", Node())
    return n


def count(x) -> int:
    return sys.getrefcount(x)


def last_seen() -> int:
    return SEEN[-1]


class Box:
    def __init__(self) -> None:
        self.n = node()
        self.xs = [node()]


def expected_after_reads() -> dict[str, int]:
    """native_py_refcounts_module.ar の `after_reads` と同じ形を CPython で書いたときの数。"""
    d = {"a": node()}
    d["a"]["k"] = 1
    one = last_seen()
    shapes = ["after a type test", "after a None test", "after a comparison", "after a while condition", "in a match arm",
              "after a match", "after a stored test", "after str()", "after a discarded result", "after a compiled call"]
    out = {s: one for s in shapes}
    kept = d["a"].me()
    kept["k"] = 1
    out["a kept result"] = last_seen()
    out["hits"] = 4
    return out


def expected_after_rebinds() -> dict[str, int]:
    """native_py_refcounts_module.ar の `after_rebinds` と同じ形を CPython で書いたときの数。"""
    d = {"a": node()}
    d["a"]["k"] = 1
    one = last_seen()
    v = node()
    single = v.count_self()
    out = {s: one for s in ["after a rebind", "after both are rebound", "after a loop", "after None", "after a read from Any"]}
    w = d["a"]
    out["another variable keeps it"] = w.count_self()
    p = node()
    same = p
    out["the caller keeps its value"] = same.count_self()
    out["the rebound parameter"] = single
    out["hits"] = 1
    out["inside an expression"] = single
    out["the argument after the call"] = single
    return out


def expected() -> dict[str, int]:
    """native_py_refcounts_module.ar と同じ形を CPython で書いたときの数。"""
    out = {}
    n = node()
    out["method of a variable"] = n.count_self()
    out["method of a result"] = node().count_self()
    out["chained methods"] = node().me().count_self()
    out["variable as an argument"] = count(n)
    out["result as an argument"] = count(node())
    out["method of an attribute"] = n.kid.count_self()
    out["method of an item"] = n["a"].count_self()
    n["k"] = 1
    out["item of a variable"] = last_seen()
    n["a"]["k"] = 1
    out["item of an item"] = last_seen()
    n["a"][1:2] = 1
    out["slice of an item"] = last_seen()
    n.tag = 1
    out["attribute of a variable"] = last_seen()
    node().tag = n
    out["attribute of a result"] = last_seen()
    xs = [node()]
    out["element of a list"] = xs[0].count_self()
    d = {"a": node()}
    out["value of a dict"] = d["a"].count_self()
    b = Box()
    out["field"] = b.n.count_self()
    out["element of a field"] = b.xs[0].count_self()
    return out
