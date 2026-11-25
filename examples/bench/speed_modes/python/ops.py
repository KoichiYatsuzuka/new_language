# ops_core.ar / ops.ar を CPython に移したもの（speed_plan.md 1-2・scripts/speed_modes.ps1 の python）。
# 1 操作の単価 = (t(操作のループ) - t(空のループ)) / n。名前が _loop で終わるものはループ込みの 1 要素あたり。
import enum
import math
import os
import time

N = 200000 * int(os.environ.get("AR_BENCH_SCALE", "1"))
ONLY = os.environ.get("AR_BENCH_ONLY", "")


class Vec2:
    def __init__(self, x, y):
        self.x = x
        self.y = y

    def __add__(self, o):
        return Vec2(self.x + o.x, self.y + o.y)


class Square:
    def __init__(self, w):
        self.w = w

    def area(self):
        return self.w * self.w


class Color(enum.Enum):
    RED = 1
    GREEN = 2
    BLUE = 3


LIMIT = 3.5


def o_leaf(x):
    return x


def o_leaf_default(x, y=2.0):
    return x + y


def o_fib(n):
    if n < 2:
        return n
    return o_fib(n - 1) + o_fib(n - 2)


def o_count(n):
    i = 0
    while i < n:
        yield i
        i += 1


def o_empty(n):
    acc = 0.0
    i = 0
    while i < n:
        acc += 1.0
        i += 1
    return acc


def o_int_arith(n):
    acc = 0.0
    k = 1
    i = 0
    while i < n:
        k = (k * 3 + i) % 1000003
        acc += 1.0
        i += 1
    return acc + float(k)


def o_float_arith(n):
    acc = 0.0
    y = 1.0
    i = 0
    while i < n:
        y = y * 0.5 + 1.25 / (y + 1.0)
        acc += 1.0
        i += 1
    return acc + y


def o_branch(n):
    acc = 0.0
    i = 0
    while i < n:
        if i % 3 == 0:
            acc += 1.0
        elif i % 3 == 1:
            acc += 2.0
        else:
            acc += 3.0
        i += 1
    return acc


def o_if_expr(n):
    acc = 0.0
    i = 0
    while i < n:
        w = 1.0 if i % 2 == 0 else 2.0
        acc += w
        i += 1
    return acc


def o_for_range_loop(n):
    acc = 0.0
    for i in range(n):
        acc += 1.0
    return acc


def o_global_const(n):
    acc = 0.0
    i = 0
    while i < n:
        acc += LIMIT
        i += 1
    return acc


def o_abs_min_max(n):
    acc = 0.0
    i = 0
    while i < n:
        acc += abs(0.0 - 1.5) + min(1.0, 2.0) + max(1.0, 2.0)
        i += 1
    return acc


def o_sqrt(n):
    acc = 0.0
    i = 0
    while i < n:
        acc += math.sqrt(2.0)
        i += 1
    return acc


def o_int_to_float(n):
    acc = 0.0
    i = 0
    while i < n:
        acc += float(i)
        i += 1
    return acc


def o_float_to_int(n):
    acc = 0.0
    k = 0
    i = 0
    while i < n:
        k += int(1.5)
        acc += 1.0
        i += 1
    return acc + float(k)


def o_call_kwarg(n):
    acc = 0.0
    i = 0
    while i < n:
        acc += o_leaf(x=1.0)
        i += 1
    return acc


def o_call_default(n):
    acc = 0.0
    i = 0
    while i < n:
        acc += o_leaf_default(1.0)
        i += 1
    return acc


def o_call_value(n):
    acc = 0.0
    f = o_leaf
    i = 0
    while i < n:
        acc += f(1.0)
        i += 1
    return acc


def o_call_closure(n):
    k = 2.0

    def add(x):
        return x + k
    acc = 0.0
    i = 0
    while i < n:
        acc += add(1.0)
        i += 1
    return acc


def o_make_closure_loop(n):
    acc = 0.0
    i = 0
    while i < n:
        acc += o_make_closures(100)
        i += 100
    return acc


def o_make_closures(n):
    acc = 0.0
    i = 0
    while i < n:
        k = 2.0

        def add(x):
            return x + k
        acc += add(1.0)
        i += 1
    return acc


def o_call_trait(n):
    s = Square(2.0)
    return o_trait_loop(s, n)


def o_trait_loop(s, n):
    acc = 0.0
    i = 0
    while i < n:
        acc += s.area()
        i += 1
    return acc


def o_operator_add(n):
    a = Vec2(1.0, 2.0)
    b = Vec2(3.0, 4.0)
    acc = 0.0
    i = 0
    while i < n:
        c = a + b
        acc += 1.0
        i += 1
    return acc


def o_fib20_loop(n):
    acc = 0.0
    i = 0
    while i < n:
        acc += float(o_fib(20))
        i += 21891
    return acc


def o_generator_loop(n):
    acc = 0.0
    for k in o_count(n):
        acc += 1.0
    return acc


def o_list_get(n):
    xs = [1.0, 2.0, 3.0, 4.0]
    acc = 0.0
    i = 0
    while i < n:
        acc += xs[2]
        i += 1
    return acc


def o_list_set(n):
    xs = [1.0, 2.0, 3.0, 4.0]
    acc = 0.0
    i = 0
    while i < n:
        xs[2] = 5.0
        acc += 1.0
        i += 1
    return acc + xs[2]


def o_list_aug(n):
    xs = [1.0, 2.0, 3.0, 4.0]
    acc = 0.0
    i = 0
    while i < n:
        xs[2] += 1.0
        acc += 1.0
        i += 1
    return acc + xs[2]


def o_list_len(n):
    xs = [1, 2, 3]
    k = 0
    acc = 0.0
    i = 0
    while i < n:
        k += len(xs)
        acc += 1.0
        i += 1
    return acc + float(k)


def o_list_literal(n):
    acc = 0.0
    i = 0
    while i < n:
        xs = [1, 2, 3]
        acc += 1.0
        i += 1
    return acc


def o_list_in16(n):
    xs = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15]
    acc = 0.0
    i = 0
    while i < n:
        if 12 in xs:
            acc += 1.0
        i += 1
    return acc


def o_list_slice(n):
    xs = [0, 1, 2, 3, 4, 5, 6, 7]
    acc = 0.0
    i = 0
    while i < n:
        ys = xs[2:6]
        acc += 1.0
        i += 1
    return acc


def o_list_sort16(n):
    xs = [9, 3, 14, 1, 7, 12, 5, 0, 15, 8, 2, 11, 6, 13, 4, 10]
    acc = 0.0
    i = 0
    while i < n:
        ys = sorted(xs)
        acc += 1.0
        i += 1
    return acc


def o_list_append_pop(n):
    xs = [1, 2]
    acc = 0.0
    i = 0
    while i < n:
        xs.append(i)
        xs.pop()
        acc += 1.0
        i += 1
    return acc


def o_list_comp_loop(n):
    acc = 0.0
    i = 0
    while i < n:
        ys = [j * 2 for j in range(100)]
        acc += float(len(ys))
        i += 100
    return acc


def o_list_iter_loop(n):
    xs = []
    for j in range(1000):
        xs.append(1.0)
    acc = 0.0
    i = 0
    while i < n:
        for x in xs:
            acc += x
        i += 1000
    return acc


def o_tuple_unpack(n):
    acc = 0.0
    k = 0
    i = 0
    while i < n:
        p, q = (i, 1)
        k += q
        acc += 1.0
        i += 1
    return acc + float(k)


def o_enumerate_loop(n):
    xs = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10]
    acc = 0.0
    i = 0
    while i < n:
        for j, x in enumerate(xs):
            acc += 1.0
        i += 10
    return acc


def o_dict_get_int(n):
    d = {1: 1.0, 2: 2.0, 3: 3.0, 4: 4.0}
    acc = 0.0
    i = 0
    while i < n:
        acc += d[3]
        i += 1
    return acc


def o_dict_get_str(n):
    d = {"alpha": 1.0, "beta": 2.0, "gamma": 3.0}
    acc = 0.0
    i = 0
    while i < n:
        acc += d["gamma"]
        i += 1
    return acc


def o_dict_set_int(n):
    d = {1: 1.0, 2: 2.0, 3: 3.0}
    acc = 0.0
    i = 0
    while i < n:
        d[3] = 5.0
        acc += 1.0
        i += 1
    return acc + d[3]


def o_dict_in(n):
    d = {"alpha": 1.0, "beta": 2.0, "gamma": 3.0}
    acc = 0.0
    i = 0
    while i < n:
        if "gamma" in d:
            acc += 1.0
        i += 1
    return acc


def o_dict_items_loop(n):
    d = {0: 0, 1: 1, 2: 2, 3: 3, 4: 4, 5: 5, 6: 6, 7: 7, 8: 8, 9: 9}
    acc = 0.0
    i = 0
    while i < n:
        for k, v in d.items():
            acc += 1.0
        i += 10
    return acc


def o_dict_count_loop(n):
    words = ["a", "b", "c", "a", "b", "a", "d", "e", "f", "a"]
    d = {"z": 0}
    i = 0
    while i < n:
        for w in words:
            d[w] = d.get(w, 0) + 1
        i += 10
    return float(d["a"])


def o_set_in(n):
    s = {1, 2, 3, 4, 5}
    acc = 0.0
    i = 0
    while i < n:
        if 4 in s:
            acc += 1.0
        i += 1
    return acc


def o_set_add(n):
    s = {1, 2, 3}
    acc = 0.0
    i = 0
    while i < n:
        s.add(2)
        acc += 1.0
        i += 1
    return acc


def o_str_index(n):
    s = "abcdef"
    acc = 0.0
    i = 0
    while i < n:
        c = s[2]
        acc += 1.0
        i += 1
    return acc


def o_str_slice(n):
    s = "abcdefgh"
    acc = 0.0
    i = 0
    while i < n:
        t = s[2:5]
        acc += 1.0
        i += 1
    return acc


def o_str_len(n):
    s = "abcdef"
    k = 0
    acc = 0.0
    i = 0
    while i < n:
        k += len(s)
        acc += 1.0
        i += 1
    return acc + float(k)


def o_str_eq(n):
    s = "abcdef"
    t = "abcdeg"
    acc = 0.0
    i = 0
    while i < n:
        if s == t:
            acc += 5.0
        acc += 1.0
        i += 1
    return acc


def o_str_in(n):
    s = "the quick brown fox"
    acc = 0.0
    i = 0
    while i < n:
        if "brown" in s:
            acc += 1.0
        i += 1
    return acc


def o_str_split(n):
    s = "a-bc-def-g"
    acc = 0.0
    i = 0
    while i < n:
        parts = s.split("-")
        acc += 1.0
        i += 1
    return acc


def o_str_join(n):
    parts = ["a", "bc", "def", "g"]
    acc = 0.0
    i = 0
    while i < n:
        s = "-".join(parts)
        acc += 1.0
        i += 1
    return acc


def o_str_upper(n):
    s = "abcdef"
    acc = 0.0
    i = 0
    while i < n:
        t = s.upper()
        acc += 1.0
        i += 1
    return acc


def o_str_replace(n):
    s = "a-b-c"
    acc = 0.0
    i = 0
    while i < n:
        t = s.replace("-", "+")
        acc += 1.0
        i += 1
    return acc


def o_str_chain(n):
    name = "body-7"
    acc = 0.0
    i = 0
    while i < n:
        s = name + "#" + str(i)
        acc += 1.0
        i += 1
    return acc


def o_fstring(n):
    name = "body-7"
    acc = 0.0
    i = 0
    while i < n:
        s = f"{name}#{i}"
        acc += 1.0
        i += 1
    return acc


def o_str_accumulate_loop(n):
    total = 0
    i = 0
    while i < n:
        s = ""
        j = 0
        while j < 100:
            s += "x"
            j += 1
        total += len(s)
        i += 100
    return float(total)


def o_str_to_int(n):
    k = 0
    acc = 0.0
    i = 0
    while i < n:
        k += int("123")
        acc += 1.0
        i += 1
    return acc + float(k)


def o_float_to_str(n):
    acc = 0.0
    i = 0
    while i < n:
        s = str(1.25)
        acc += 1.0
        i += 1
    return acc


def o_str_iter_loop(n):
    s = "abcdefghijklmnopqrstuvwxyzabcdefghijklmnopqrstuvwxyzabcdefghijklmnopqrstuvwxyzabcdefghijklmnopqrstuv"
    acc = 0.0
    i = 0
    while i < n:
        for c in s:
            acc += 1.0
        i += 100
    return acc


def o_is_type(n):
    v = Square(2.0)
    return o_is_type_loop_of(v, n)


def o_is_type_loop_of(v, n):
    acc = 0.0
    i = 0
    while i < n:
        if isinstance(v, Square):
            acc += 1.0
        i += 1
    return acc


def o_match_int(n):
    acc = 0.0
    i = 0
    while i < n:
        match i % 3:
            case 0:
                acc += 1.0
            case 1:
                acc += 2.0
            case _:
                acc += 3.0
        i += 1
    return acc


def o_enum_eq(n):
    c = Color.GREEN
    acc = 0.0
    i = 0
    while i < n:
        if c == Color.GREEN:
            acc += 1.0
        i += 1
    return acc


def o_try_noraise(n):
    acc = 0.0
    i = 0
    while i < n:
        try:
            acc += 1.0
        except ValueError:
            acc += 2.0
        i += 1
    return acc


def o_raise_catch(n):
    acc = 0.0
    i = 0
    while i < n:
        try:
            raise ValueError("x")
        except ValueError:
            acc += 1.0
        i += 1
    return acc


o_empty(N)
t1 = time.perf_counter()
o_empty(N)
base = time.perf_counter() - t1
print("MICRO empty_loop %r" % (base * 1e9 / N))

# 遅い操作の回数の割り数は ops.ar と同じにする
DIV = {"operator_add": 4, "str_split": 4, "str_join": 4, "str_replace": 4, "fstring": 4,
       "list_sort16": 10, "raise_catch": 10}
HELPERS = {"o_leaf", "o_leaf_default", "o_fib", "o_count", "o_empty", "o_trait_loop", "o_is_type_loop_of", "o_make_closures"}
for fname, f in list(globals().items()):
    if not fname.startswith("o_") or fname in HELPERS:
        continue
    name = fname[2:]
    if ONLY != "" and ONLY != name:
        continue
    div = DIV.get(name, 1)
    n = N // div
    t = time.perf_counter()
    r = f(n)
    secs = time.perf_counter() - t
    if not name.endswith("_loop"):
        secs -= base / div
    print("MICRO %s %r" % (name, secs * 1e9 / n))
    print("CHECK %s %r" % (name, r))
