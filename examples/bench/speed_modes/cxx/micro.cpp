// micro_core.ar / micro.ar を C++ に移したもの（speed_plan.md 1-1）。呼び出しは展開させず（noinline）、読み書きは毎周メモリに対して行う（barrier）。
#include "sim.h"
#define NI __attribute__((noinline))
#define CLOBBER() asm volatile("" : : : "memory")
#define USE(p) asm volatile("" : : "r"(p) : "memory")

NI double get_x(const Vec3& v) { return v.x; }
NI double dotf(const Vec3& a, const Vec3& b) { return a.dot(b); }
NI double get_mass(const Body& b) { return b.mass; }
NI double take_vec(const Vec3& v) { return v.x; }
NI double leaf(double x) { asm volatile("" : "+x"(x)); return x; }

static Body make_body(int n) {
    std::vector<double> tr;
    for (int i = 0; i < n; i++) tr.push_back(i);
    return Body("body-1", MK(Vec3, 1.0, 2.0, 3.0), MK(Vec3, 0.5, 0.25, 0.125), 2.0, std::move(tr), 0);
}

template <class F>
NI double loop(int64_t n, F f) {
    double acc = 0.0;
    int64_t i = 0;
    while (i < n) {
        acc += f();
        CLOBBER();
        i += 1;
    }
    return acc;
}

static int64_t N;
static double base;

template <class F>
void run(const char* name, F f) {
    double t = now();
    volatile double r = loop(N, f);
    double d = now() - t;
    (void)r;
    printf("MICRO %s %.4f\n", name, (d - base) * 1e9 / double(N));
}

int main() {
    const char* sc = std::getenv("AR_BENCH_SCALE");
    N = 200000 * (sc ? atoll(sc) : 1);
    warm_up();
    Body b0 = make_body(0), b16 = make_body(16), b256 = make_body(256);
    Vec3 v(1.0, 2.0, 3.0);
    Body *pb0 = &b0, *pb16 = &b16, *pb256 = &b256;
    Vec3* pv = &v;
    asm volatile("" : "+r"(pb0), "+r"(pb16), "+r"(pb256), "+r"(pv) : : "memory");
    for (int k = 0; k < 2; k++) {
        double t = now();
        volatile double r = loop(N, [] { return 1.0; });
        base = now() - t;
        (void)r;
    }
    printf("RAW empty %.9f\n", base);
    printf("MICRO empty_loop %.4f\n", base * 1e9 / double(N));
    run("field_read", [&] { return pb16->mass; });
    run("nested_read", [&] { return AT(pb16->pos).x; });
    run("field_write", [&] { pb16->mass = 2.0; return 1.0; });
    run("nested_write", [&] { AT(pb16->pos).x = 1.0; return 1.0; });
    run("fn_call", [&] { return leaf(1.0); });
    run("call_let_self_vec3", [&] { return get_x(*pv); });
    run("call_mut_self_vec3", [&] { return get_x(*pv); });
    run("call_let_self_body_trail0", [&] { return get_mass(*pb0); });
    run("call_let_self_body_trail16", [&] { return get_mass(*pb16); });
    run("call_let_self_body_trail256", [&] { return get_mass(*pb256); });
    run("call_mut_self_body_trail256", [&] { return get_mass(*pb256); });
    run("new_vec3", [&] { auto t = MK(Vec3, 1.0, 2.0, 3.0); USE(&t); return 1.0; });
    run("new_body", [&] {
        std::vector<double> tr;
        Body b("b", MK(Vec3, 1.0, 2.0, 3.0), MK(Vec3, 0.5, 0.25, 0.125), 2.0, std::move(tr), 0);
        USE(&b);
        return 1.0;
    });
    const char* a = "body-";
    const char* c = "1";
    asm volatile("" : "+r"(a), "+r"(c));
    run("str_concat", [&] { std::string s = std::string(a) + c; USE(&s); return 1.0; });
    int64_t k = 0;
    run("int_to_str", [&] { std::string s = std::to_string(k++); USE(&s); return 1.0; });
    {
        std::vector<double> xs;
        run("list_append", [&] { xs.push_back(1.0); return 1.0; });
    }
    std::vector<OWN(Body)> bs;
    for (int i = 0; i < 16; i++) bs.push_back(MK(Body, make_body(16)));
    {
        double t = now();
        volatile double sink = 0;
        double acc = 0;
        int64_t i = 0;
        while (i < N) {
            std::vector<OWN(Vec3)> xs;
            for (int j = 0; j < 100; j++) { xs.push_back(MK(Vec3, 1.0, 2.0, 3.0)); CLOBBER(); }
            acc += double(xs.size());
            i += 100;
        }
        sink = acc;
        (void)sink;
        printf("MICRO store_temp_append_loop %.4f\n", (now() - t) * 1e9 / double(N));  // ループ込み
    }
    run("store_temp_field", [&] { pb16->pos = MK(Vec3, 1.0, 2.0, 3.0); return 1.0; });
    {
        std::vector<OWN(Vec3)> xs;
        xs.push_back(MK(Vec3, 0.0, 0.0, 0.0));
        run("store_temp_index", [&] { xs[0] = MK(Vec3, 1.0, 2.0, 3.0); return 1.0; });
    }
    run("arg_temp", [&] { auto t = MK(Vec3, 1.0, 2.0, 3.0); return take_vec(AT(t)); });
    run("recv_temp", [&] { auto t = MK(Vec3, 1.0, 2.0, 3.0); return get_x(AT(t)); });
    run("let_path_recv", [&] { return get_x(AT(pb16->vel)); });
    run("let_path_recv_arg", [&] { return dotf(AT(pb16->pos), AT(pb16->vel)); });
    {
        double t = now();
        volatile double sink = 0;
        double acc = 0;
        int64_t i = 0;
        while (i < N) {
            for (auto& b : bs) { acc += get_mass(AT(b)); CLOBBER(); }
            i += 16;
        }
        sink = acc;
        (void)sink;
        printf("MICRO let_for_var_loop %.4f\n", (now() - t) * 1e9 / double(N));  // ループ込み
    }
    run("arg_mut_let_param", [&] { return take_vec(*pv); });
}
