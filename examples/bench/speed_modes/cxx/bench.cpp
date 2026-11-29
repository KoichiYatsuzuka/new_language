// bench.ar を C++ に移したもの（speed_plan.md 1-1・scripts/speed_modes.ps1 の cxx_val / cxx_heap）
#include "sim.h"
#include <cstring>
#define NI __attribute__((noinline))
#define CLOBBER() asm volatile("" : : : "memory")
#define USE(p) asm volatile("" : : "r"(p) : "memory")

NI World make_world(int64_t n) {
    World w;
    int64_t seed = 12345;
    for (int64_t i = 0; i < n; i++) {
        seed = lcg(seed); double px = unit(seed);
        seed = lcg(seed); double py = unit(seed);
        seed = lcg(seed); double pz = unit(seed);
        seed = lcg(seed); double vx = unit(seed);
        seed = lcg(seed); double vy = unit(seed);
        seed = lcg(seed); double vz = unit(seed);
        std::vector<double> tr;
        w.bodies.push_back(MK(Body, "body-" + std::to_string(i), MK(Vec3, px, py, pz), MK(Vec3, vx, vy, vz),
                              1.0 + double(i % 7), std::move(tr), 0));
    }
    return w;
}
NI int64_t run_step(World& w, int64_t ticks, double dt, double lim) {
    for (int64_t t = 0; t < ticks; t++) w.step_all(dt, lim);
    return w.total_hits();
}
NI double run_energy(World& w, int64_t reps) {
    double e = 0.0;
    for (int64_t r = 0; r < reps; r++) { e += w.total_energy(); CLOBBER(); }
    return e;
}
NI double run_record(World& w, int64_t reps) {
    for (int64_t r = 0; r < reps; r++) w.record_all();
    return w.trail_total();
}
NI int64_t run_labels(World& w, int64_t reps) {
    int64_t total = 0;
    for (int64_t r = 0; r < reps; r++)
        for (auto& b : w.bodies) {
            std::string s = AT(b).label();
            USE(s.data());
            total += (int64_t)s.size();
        }
    return total;
}
NI double run_spawn(int64_t n) {
    std::vector<OWN(Body)> xs;
    for (int64_t i = 0; i < n; i++) {
        std::vector<double> tr;
        xs.push_back(MK(Body, "s" + std::to_string(i), MK(Vec3, double(i % 100), 1.0, 2.0),
                        MK(Vec3, 0.5, 0.25, 0.125), 2.0, std::move(tr), 0));
    }
    double s = 0.0;
    for (auto& b : xs) s += AT(b).kinetic() + AT(AT(b).pos).x;
    return s;
}
// k6: 境界は C++ には無い。呼び出しを展開させない step の繰り返しを測る
NI void step_call(Body& b, double dt, double lim) { b.step(dt, lim); }
NI int64_t drive_steps(World& w, int64_t ticks, double dt, double lim) {
    for (int64_t t = 0; t < ticks; t++)
        for (auto& b : w.bodies) step_call(AT(b), dt, lim);
    return w.total_hits();
}

template <class F>
void timed(const char* name, const char* fmt, F f) {
    const char* only = std::getenv("AR_BENCH_ONLY");
    if (only && *only && std::strncmp(only, name, 2) != 0) return;
    double t = now();
    auto r = f();
    double d = now() - t;
    printf("METRIC %s %.9f\nCHECK %s ", name, d, name);
    printf(fmt, r);
    printf("\n");
}

int main() {
    const char* s = std::getenv("AR_BENCH_SCALE");
    int64_t K = s ? atoll(s) : 1;
    warm_up();
    double t0 = now();
    World w = make_world(256);
    printf("METRIC setup %.9f\n", now() - t0);
    timed("k1_step", "%lld", [&] { return (long long)run_step(w, 200 * K, 0.01, 10.0); });
    timed("k2_energy", "%.17g", [&] { return run_energy(w, 200 * K); });
    timed("k3_record", "%.17g", [&] { return run_record(w, 100 * K); });
    timed("k4_labels", "%lld", [&] { return (long long)run_labels(w, 100 * K); });
    timed("k5_spawn", "%.17g", [&] { return run_spawn(20000 * K); });
    timed("k6_boundary", "%lld", [&] { return (long long)drive_steps(w, 200 * K, 0.01, 10.0); });
}
