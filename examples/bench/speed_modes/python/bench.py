# bench.ar を CPython に移したもの（speed_plan.md 1-1・scripts/speed_modes.ps1 の python）
import os
import time
from sim_core import make_world, run_step, run_energy, run_record, run_labels, run_spawn

SCALE = int(os.environ.get("AR_BENCH_SCALE", "1"))
ONLY = os.environ.get("AR_BENCH_ONLY", "")
NB = 256


def drive_steps(w, ticks, dt, lim):
    t = 0
    while t < ticks:
        for b in w.bodies:
            b.step(dt, lim)
        t += 1
    return w.total_hits()


def timed(name, f, *a):
    if ONLY != "" and ONLY != name[:2]:
        return
    t = time.perf_counter()
    r = f(*a)
    print("METRIC %s %r" % (name, time.perf_counter() - t))
    print("CHECK %s %s" % (name, r))


t0 = time.perf_counter()
w = make_world(NB)
print("METRIC setup %r" % (time.perf_counter() - t0))
timed("k1_step", run_step, w, 200 * SCALE, 0.01, 10.0)
timed("k2_energy", run_energy, w, 200 * SCALE)
timed("k3_record", run_record, w, 100 * SCALE)
timed("k4_labels", run_labels, w, 100 * SCALE)
timed("k5_spawn", run_spawn, 20000 * SCALE)
timed("k6_boundary", drive_steps, w, 200 * SCALE, 0.01, 10.0)
