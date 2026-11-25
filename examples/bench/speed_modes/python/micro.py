# micro_core.ar / micro.ar を CPython に移したもの（speed_plan.md 1-1・scripts/speed_modes.ps1 の python）。
# 1 操作の単価 = (t(操作のループ) - t(空のループ)) / n
import os
import time

N = 200000 * int(os.environ.get("AR_BENCH_SCALE", "1"))


class Vec3:
    def __init__(self, x, y, z):
        self.x = x
        self.y = y
        self.z = z

    def get_x(self):
        return self.x

    def mget_x(self):
        return self.x

    def dot(self, o):
        return self.x * o.x + self.y * o.y + self.z * o.z


class Body:
    def __init__(self, name, pos, vel, mass, trail, hits):
        self.name = name
        self.pos = pos
        self.vel = vel
        self.mass = mass
        self.trail = trail
        self.hits = hits

    def get_mass(self):
        return self.mass

    def mget_mass(self):
        return self.mass


def make_body(trail_len):
    tr = []
    i = 0
    while i < trail_len:
        tr.append(float(i))
        i += 1
    return Body("body-1", Vec3(1.0, 2.0, 3.0), Vec3(0.5, 0.25, 0.125), 2.0, tr, 0)


def leaf(x):
    return x


def m_empty(n):
    acc = 0.0
    i = 0
    while i < n:
        acc += 1.0
        i += 1
    return acc


def m_field_read(b, n):
    acc = 0.0
    i = 0
    while i < n:
        acc += b.mass
        i += 1
    return acc


def m_nested_read(b, n):
    acc = 0.0
    i = 0
    while i < n:
        acc += b.pos.x
        i += 1
    return acc


def m_field_write(b, n):
    acc = 0.0
    i = 0
    while i < n:
        b.mass = 2.0
        acc += 1.0
        i += 1
    return acc


def m_nested_write(b, n):
    acc = 0.0
    i = 0
    while i < n:
        b.pos.x = 1.0
        acc += 1.0
        i += 1
    return acc


def m_fn_call(n):
    acc = 0.0
    i = 0
    while i < n:
        acc += leaf(1.0)
        i += 1
    return acc


def m_call_let_small(v, n):
    acc = 0.0
    i = 0
    while i < n:
        acc += v.get_x()
        i += 1
    return acc


def m_call_mut_small(v, n):
    acc = 0.0
    i = 0
    while i < n:
        acc += v.mget_x()
        i += 1
    return acc


def m_call_let_body(b, n):
    acc = 0.0
    i = 0
    while i < n:
        acc += b.get_mass()
        i += 1
    return acc


def m_call_mut_body(b, n):
    acc = 0.0
    i = 0
    while i < n:
        acc += b.mget_mass()
        i += 1
    return acc


def m_new_vec(n):
    acc = 0.0
    i = 0
    while i < n:
        v = Vec3(1.0, 2.0, 3.0)
        acc += 1.0
        i += 1
    return acc


def m_new_body(n):
    acc = 0.0
    i = 0
    while i < n:
        tr = []
        b = Body("b", Vec3(1.0, 2.0, 3.0), Vec3(0.5, 0.25, 0.125), 2.0, tr, 0)
        acc += 1.0
        i += 1
    return acc


def m_str_concat(n):
    # 定数どうしの連結は CPython がコンパイル時に畳むので、変数から読む
    acc = 0.0
    i = 0
    p = "body-"
    q = "1"
    while i < n:
        s = p + q
        acc += 1.0
        i += 1
    return acc


def m_int_to_str(n):
    acc = 0.0
    i = 0
    while i < n:
        s = str(i)
        acc += 1.0
        i += 1
    return acc


def m_list_append(n):
    xs = []
    acc = 0.0
    i = 0
    while i < n:
        xs.append(1.0)
        acc += 1.0
        i += 1
    return acc


def take_vec(v):
    return v.x


def make_bodies(count, trail_len):
    return [make_body(trail_len) for _ in range(count)]


def m_store_temp_append(n):
    acc = 0.0
    i = 0
    while i < n:
        xs = []
        j = 0
        while j < 100:
            xs.append(Vec3(1.0, 2.0, 3.0))
            j += 1
        acc += float(len(xs))
        i += 100
    return acc


def m_store_temp_field(b, n):
    acc = 0.0
    i = 0
    while i < n:
        b.pos = Vec3(1.0, 2.0, 3.0)
        acc += 1.0
        i += 1
    return acc


def m_store_temp_index(n):
    xs = [Vec3(0.0, 0.0, 0.0)]
    acc = 0.0
    i = 0
    while i < n:
        xs[0] = Vec3(1.0, 2.0, 3.0)
        acc += 1.0
        i += 1
    return acc


def m_arg_temp(n):
    acc = 0.0
    i = 0
    while i < n:
        acc += take_vec(Vec3(1.0, 2.0, 3.0))
        i += 1
    return acc


def m_recv_temp(n):
    acc = 0.0
    i = 0
    while i < n:
        acc += Vec3(1.0, 2.0, 3.0).get_x()
        i += 1
    return acc


def m_let_path_recv(b, n):
    acc = 0.0
    i = 0
    while i < n:
        acc += b.vel.get_x()
        i += 1
    return acc


def m_let_path_recv_arg(b, n):
    acc = 0.0
    i = 0
    while i < n:
        acc += b.pos.dot(b.vel)
        i += 1
    return acc


def m_let_for_var(bs, n):
    acc = 0.0
    i = 0
    step = len(bs)
    while i < n:
        for b in bs:
            acc += b.get_mass()
        i += step
    return acc


def m_arg_mut_let_param(v, n):
    acc = 0.0
    i = 0
    while i < n:
        acc += take_vec(v)
        i += 1
    return acc


b0 = make_body(0)
b16 = make_body(16)
b256 = make_body(256)
v = Vec3(1.0, 2.0, 3.0)
m_empty(N)  # 特殊化（PEP 659）とクロックの立ち上がりを済ませる
t = time.perf_counter()
e = m_empty(N)
base = time.perf_counter() - t
print("RAW empty %r" % base)
print("MICRO empty_loop %r" % (base * 1e9 / N))


def run_loop(name, f, *a):
    # ループ込み（空の while のループとは形が違うので引かない）
    t = time.perf_counter()
    f(*a)
    print("MICRO %s %r" % (name, (time.perf_counter() - t) * 1e9 / N))


def run(name, f, *a):
    t = time.perf_counter()
    f(*a)
    s = time.perf_counter() - t
    print("MICRO %s %r" % (name, (s - base) * 1e9 / N))


run("field_read", m_field_read, b16, N)
run("nested_read", m_nested_read, b16, N)
run("field_write", m_field_write, b16, N)
run("nested_write", m_nested_write, b16, N)
run("fn_call", m_fn_call, N)
run("call_let_self_vec3", m_call_let_small, v, N)
run("call_mut_self_vec3", m_call_mut_small, v, N)
run("call_let_self_body_trail0", m_call_let_body, b0, N)
run("call_let_self_body_trail16", m_call_let_body, b16, N)
run("call_let_self_body_trail256", m_call_let_body, b256, N)
run("call_mut_self_body_trail256", m_call_mut_body, b256, N)
run("new_vec3", m_new_vec, N)
run("new_body", m_new_body, N)
run("str_concat", m_str_concat, N)
run("int_to_str", m_int_to_str, N)
run("list_append", m_list_append, N)
bs16 = make_bodies(16, 16)
run_loop("store_temp_append_loop", m_store_temp_append, N)
run("store_temp_field", m_store_temp_field, b16, N)
run("store_temp_index", m_store_temp_index, N)
run("arg_temp", m_arg_temp, N)
run("recv_temp", m_recv_temp, N)
run("let_path_recv", m_let_path_recv, b16, N)
run("let_path_recv_arg", m_let_path_recv_arg, b16, N)
run_loop("let_for_var_loop", m_let_for_var, bs16, N)
run("arg_mut_let_param", m_arg_mut_let_param, v, N)
