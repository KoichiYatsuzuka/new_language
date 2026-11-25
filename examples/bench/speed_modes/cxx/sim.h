// sim_core.ar を C++ に移したもの（同じ演算の順・speed_plan.md 1-1）
//   既定        : 値で持つ・const 参照で受ける（C++ の普通の書き方・cxx_val）
//   PTR_LAYOUT  : Arrow / Python と同じく 1 個ずつヒープに置く形（cxx_heap）
#pragma once
#include <chrono>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <memory>
#include <string>
#include <utility>
#include <vector>
#ifdef PTR_LAYOUT
#define OWN(T) std::unique_ptr<T>
#define MK(T, ...) std::make_unique<T>(__VA_ARGS__)
#define AT(p) (*(p))
#else
#define OWN(T) T
#define MK(T, ...) T(__VA_ARGS__)
#define AT(p) (p)
#endif

struct Vec3 {
    double x, y, z;
    Vec3(double a, double b, double c) : x(a), y(b), z(c) {}
    double dot(const Vec3& o) const { return x * o.x + y * o.y + z * o.z; }
    void add_scaled(const Vec3& o, double s) {
        x = x + o.x * s;
        y = y + o.y * s;
        z = z + o.z * s;
    }
};

struct Body {
    std::string name;
    OWN(Vec3) pos;
    OWN(Vec3) vel;
    double mass;
    std::vector<double> trail;
    int64_t hits;
    Body(std::string n, OWN(Vec3) p, OWN(Vec3) v, double m, std::vector<double> t, int64_t h)
        : name(std::move(n)), pos(std::move(p)), vel(std::move(v)), mass(m), trail(std::move(t)), hits(h) {}
    double kinetic() const { return 0.5 * mass * AT(vel).dot(AT(vel)); }
    int64_t bounce(double lim) {
        int64_t n = 0;
        if (AT(pos).x > lim || AT(pos).x < 0.0 - lim) { AT(vel).x = 0.0 - AT(vel).x; n += 1; }
        if (AT(pos).y > lim || AT(pos).y < 0.0 - lim) { AT(vel).y = 0.0 - AT(vel).y; n += 1; }
        if (AT(pos).z > lim || AT(pos).z < 0.0 - lim) { AT(vel).z = 0.0 - AT(vel).z; n += 1; }
        return n;
    }
    void step(double dt, double lim) {
        AT(pos).add_scaled(AT(vel), dt);
        hits += bounce(lim);
    }
    void record() { trail.push_back(kinetic()); }
    double trail_sum() const {
        double s = 0.0;
        for (double e : trail) s += e;
        return s;
    }
    std::string label() const { return name + "#" + std::to_string(hits); }
};

struct World {
    std::vector<OWN(Body)> bodies;
    int64_t tick = 0;
    void step_all(double dt, double lim) {
        for (auto& b : bodies) AT(b).step(dt, lim);
        tick += 1;
    }
    double total_energy() const {
        double e = 0.0;
        for (auto& b : bodies) e += AT(b).kinetic();
        return e;
    }
    void record_all() { for (auto& b : bodies) AT(b).record(); }
    double trail_total() const {
        double s = 0.0;
        for (auto& b : bodies) s += AT(b).trail_sum();
        return s;
    }
    int64_t total_hits() const {
        int64_t h = 0;
        for (auto& b : bodies) h += AT(b).hits;
        return h;
    }
};

static inline int64_t lcg(int64_t s) { return (s * 1103515245 + 12345) % 2147483648LL; }
static inline double unit(int64_t s) { return double(s % 2000) / 100.0 - 10.0; }
static inline double now() {
    return std::chrono::duration<double>(std::chrono::steady_clock::now().time_since_epoch()).count();
}
static inline void warm_up() {  // クロックが上がるのを待つ
    double t = now();
    volatile double q = 0;
    while (now() - t < 0.2) q = q + 1;
}
