# examples/bench/speed_modes/sim_core.ar を CPython にそのまま移したもの（同じ演算の順）
class Vec3:
    def __init__(self, x, y, z):
        self.x = x
        self.y = y
        self.z = z

    def dot(self, o):
        return self.x * o.x + self.y * o.y + self.z * o.z

    def add_scaled(self, o, s):
        self.x = self.x + o.x * s
        self.y = self.y + o.y * s
        self.z = self.z + o.z * s


class Body:
    def __init__(self, name, pos, vel, mass, trail, hits):
        self.name = name
        self.pos = pos
        self.vel = vel
        self.mass = mass
        self.trail = trail
        self.hits = hits

    def kinetic(self):
        return 0.5 * self.mass * self.vel.dot(self.vel)

    def bounce(self, lim):
        n = 0
        if self.pos.x > lim or self.pos.x < 0.0 - lim:
            self.vel.x = 0.0 - self.vel.x
            n += 1
        if self.pos.y > lim or self.pos.y < 0.0 - lim:
            self.vel.y = 0.0 - self.vel.y
            n += 1
        if self.pos.z > lim or self.pos.z < 0.0 - lim:
            self.vel.z = 0.0 - self.vel.z
            n += 1
        return n

    def step(self, dt, lim):
        self.pos.add_scaled(self.vel, dt)
        self.hits += self.bounce(lim)

    def record(self):
        self.trail.append(self.kinetic())

    def trail_sum(self):
        s = 0.0
        for e in self.trail:
            s += e
        return s

    def label(self):
        return self.name + "#" + str(self.hits)


class World:
    def __init__(self, bodies, tick):
        self.bodies = bodies
        self.tick = tick

    def step_all(self, dt, lim):
        for b in self.bodies:
            b.step(dt, lim)
        self.tick += 1

    def total_energy(self):
        e = 0.0
        for b in self.bodies:
            e += b.kinetic()
        return e

    def record_all(self):
        for b in self.bodies:
            b.record()

    def trail_total(self):
        s = 0.0
        for b in self.bodies:
            s += b.trail_sum()
        return s

    def total_hits(self):
        h = 0
        for b in self.bodies:
            h += b.hits
        return h


def lcg(s):
    return (s * 1103515245 + 12345) % 2147483648


def unit(s):
    return float(s % 2000) / 100.0 - 10.0


def make_world(n):
    bodies = []
    seed = 12345
    i = 0
    while i < n:
        seed = lcg(seed)
        px = unit(seed)
        seed = lcg(seed)
        py = unit(seed)
        seed = lcg(seed)
        pz = unit(seed)
        seed = lcg(seed)
        vx = unit(seed)
        seed = lcg(seed)
        vy = unit(seed)
        seed = lcg(seed)
        vz = unit(seed)
        tr = []
        bodies.append(Body("body-" + str(i), Vec3(px, py, pz), Vec3(vx, vy, vz), 1.0 + float(i % 7), tr, 0))
        i += 1
    return World(bodies, 0)


def run_step(w, ticks, dt, lim):
    t = 0
    while t < ticks:
        w.step_all(dt, lim)
        t += 1
    return w.total_hits()


def run_energy(w, reps):
    e = 0.0
    r = 0
    while r < reps:
        e += w.total_energy()
        r += 1
    return e


def run_record(w, reps):
    r = 0
    while r < reps:
        w.record_all()
        r += 1
    return w.trail_total()


def run_labels(w, reps):
    total = 0
    r = 0
    while r < reps:
        for b in w.bodies:
            total += len(b.label())
        r += 1
    return total


def run_spawn(n):
    xs = []
    i = 0
    while i < n:
        tr = []
        xs.append(Body("s" + str(i), Vec3(float(i % 100), 1.0, 2.0), Vec3(0.5, 0.25, 0.125), 2.0, tr, 0))
        i += 1
    s = 0.0
    for b in xs:
        s += b.kinetic() + b.pos.x
    return s
