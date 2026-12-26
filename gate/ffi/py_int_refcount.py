"""import[py] の参照カウントの試験（examples/interop/py_int_refcount.ar・pandas_import_plan.md の D-5・タスク 1-1）。

Arrow で書いた形で CPython から見える参照カウントを、同じ形を CPython で書いたときの数（`expected`）と比べる。
数そのものは CPython の版で変わるので、決め打ちの数とは比べない。
pandas は `sys.getrefcount(self)` で連鎖代入を見分け、numpy の `resize` は参照が多いとエラーにするので、
この数が CPython と違うと、Arrow から使ったときだけ振る舞いが変わる。
"""
import sys

SEEN = []
VALUES = []


class Probe:
    def count_self(self) -> int:
        return sys.getrefcount(self)

    def __setitem__(self, key, value) -> None:
        SEEN.append(sys.getrefcount(self))
        VALUES.append(sys.getrefcount(value))


def make() -> Probe:
    return Probe()


def count_arg(x) -> int:
    return sys.getrefcount(x)


def last_seen() -> int:
    return SEEN[-1]


def last_value() -> int:
    return VALUES[-1]


def through(x) -> int:
    return x.count_self()


def with_default(x, n=1) -> int:
    return x.count_self()


def with_more(x, *rest) -> int:
    return x.count_self()


def nested(x) -> int:
    def inner(y) -> int:
        return y.count_self()

    return inner(x)


class Holder:
    def go(self, x) -> int:
        return x.count_self()


def expected() -> dict[str, int]:
    """examples/interop/py_int_refcount.ar と同じ形を CPython で書いたときの数。"""
    out = {}
    p = make()
    out["method_variable"] = p.count_self()
    out["method_temporary"] = make().count_self()
    out["arg_variable"] = count_arg(p)
    out["arg_temporary"] = count_arg(make())
    p["k"] = 1
    out["setitem_variable"] = last_seen()
    make()["k"] = 1
    out["setitem_temporary"] = last_seen()
    q = p
    r = p
    xs = [p, p]
    out["arg_with_more_holders"] = count_arg(p)
    del q, r, xs
    out["first_call"] = through(p)
    out["second_call"] = through(p)
    out["temporary_through_a_function"] = through(make())
    out["default_argument"] = with_default(p)
    out["keyword_argument"] = with_default(n=2, x=p)
    out["variadic"] = with_more(p, 1, 2)
    out["nested_function"] = nested(p)
    h = Holder()
    out["method_argument"] = h.go(p)
    go = h.go
    out["bound_method_argument"] = go(p)
    out["overload"] = through(p)
    p["b"] = make()
    out["setitem_value_temporary"] = last_value()
    p["c"] = p
    out["setitem_value_variable"] = last_value()
    return out
