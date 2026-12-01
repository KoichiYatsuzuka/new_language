"""CPython port of acc_core.ar / acc_bench.ar."""
import time


def append_char(total, size):
    chars = 0
    i = 0
    while i < total:
        s = ""
        j = 0
        while j < size:
            s += "x"
            j += 1
        chars += len(s)
        i += size
    return float(chars)


def append_aliased(total, size):
    chars = 0
    i = 0
    while i < total:
        s = ""
        j = 0
        while j < size:
            before = s
            s += "x"
            chars += len(s) - len(before)
            j += 1
        i += size
    return float(chars)


def append_once(total, size):
    chars = 0
    i = 0
    head = "x" * size
    while i < total:
        s = head
        s += "y"
        chars += len(s)
        i += 1
    return float(chars)


def append_number(total, size):
    chars = 0
    i = 0
    while i < total:
        s = ""
        j = 0
        while j < size:
            s += str(j % 10)
            j += 1
        chars += len(s)
        i += size
    return float(chars)


def append_plain(total, size):
    chars = 0
    i = 0
    while i < total:
        s = ""
        j = 0
        while j < size:
            s = s + "x"
            j += 1
        chars += len(s)
        i += size
    return float(chars)


def alias_check():
    s = "ab"
    s += "c"
    t = s
    s += "d"
    u = t
    u += "X"
    v = t
    v += "Y"
    s += "e"
    return t + "|" + s + "|" + u + "|" + v


def run(name, f, total, size):
    t = time.perf_counter()
    r = f(total, size)
    secs = time.perf_counter() - t
    print(f"TIME {name}_{size} {secs * 1e9 / total}")
    print(f"CHECK {name}_{size} {r}")


print("ALIAS " + alias_check())
run("char", append_char, 1000000, 10)
run("char", append_char, 1000000, 100)
run("char", append_char, 1000000, 1000)
run("char", append_char, 400000, 10000)
run("char", append_char, 100000, 100000)
run("aliased", append_aliased, 1000000, 10)
run("aliased", append_aliased, 1000000, 100)
run("aliased", append_aliased, 1000000, 1000)
run("once", append_once, 1000000, 10)
run("once", append_once, 1000000, 100)
run("number", append_number, 1000000, 100)
run("number", append_number, 400000, 10000)
run("number", append_number, 100000, 100000)
run("plain", append_plain, 1000000, 100)
run("plain", append_plain, 400000, 10000)
run("plain", append_plain, 100000, 100000)
