# 制限付き依存型の例（受け入れ試験の元）

[dependent_types_plan.md](dependent_types_plan.md) の 1-3 で、この例の全部をテストのファイルにする。値テンプレートの字句は `<|N|>`。

- `# OK` は静的検査を通る。`# NG 合わない` / `# NG 不明` は、その行で静的エラーになる。
- 「試作」の節は、2026-12-23 に Python の試作の判定器にかけ、書いたとおりの結果を確かめた。「計算だけ」の節は、長さや次数の式だけを
  確かめた。「未確認」の節は規則を決めただけ。

## 1. 配列の長さ（試作）

```ar
fn dot<|N: int|>(let a: list[float]<|N|>, let b: list[float]<|N|>) -> float:
    mut s = 0.0
    for i in range(len(a)):
        s += a[i] * b[i]
    return s

fn scale<|N: int|>(let a: list[float]<|N|>, let k: float) -> list[float]<|N|>:
    return [x * k for x in a]                              # OK

fn concat<|N: int, M: int|>(let a: list[float]<|N|>, let b: list[float]<|M|>) -> list[float]<|N + M|>:
    return a + b                                           # OK

fn pad<|N: int|>(let xs: list[float]<|N|>) -> list[float]<|N|>:
    return xs + [0.0]                                      # NG 合わない（N + 1）

fn use(let p: list[float], let q: list[float]) -> None:
    dot(scale(p, 2.0), p)                                  # OK
    dot(concat(p, q), concat(scale(p, 2.0), q))            # OK
    dot([1.0, 2.0], [1.0, 2.0, 3.0])                       # NG 合わない
    dot(concat(p, [1.0]), p)                               # NG 合わない
    dot(p, q)                                              # NG 不明
    let pos = [x for x in p if x > 0.0]
    dot(pos, p)                                            # NG 不明
    if len(p) != len(q):
        raise ValueError("length")
    dot(p, q)                                              # OK
```

## 2. 前提条件（試作）

```ar
fn mean<|N: int|>(let xs: list[float]<|N|>) {N > 0} -> float:
    return sum(xs) / float(len(xs))

fn get<|N: int|>(let a: list[int]<|N|>, let i: int) {0 <= i and i < N} -> int:
    return a[i]

fn use2(let p: list[float], let j: int) -> None:
    mean([])                                               # NG 合わない
    mean(p)                                                # NG 不明
    if len(p) > 0:
        mean(p)                                            # OK
    get([1, 2, 3], 3)                                      # NG 合わない
    get([1, 2, 3], j)                                      # NG 不明
    if j >= 0 and j < 3:
        get([1, 2, 3], j)                                  # OK
```

## 3. 引数の値が結果の型に現れる（試作）

```ar
fn zeros(let n: int) {n >= 0} -> list[float]<|n|>:
    return [0.0 for i in range(n)]                         # OK

fn zeros_bad(let n: int) -> list[float]<|n|>:
    return [0.0 for i in range(n)]                         # NG 不明（n が負なら長さは 0）

fn use3(let p: list[float], let k: int) -> None:
    dot(zeros(len(p)), p)                                  # OK
    dot(zeros(len(p) + 1), p)                              # NG 合わない
    zeros(k)                                               # NG 不明
```

## 4. サイズ別の関数への振り分け（試作）

```ar
fn dot3(let a: list[float]<|3|>, let b: list[float]<|3|>) -> float:
    return a[0] * b[0] + a[1] * b[1] + a[2] * b[2]

fn dot_any<|N: int|>(let a: list[float]<|N|>, let b: list[float]<|N|>) -> float:
    if len(a) == 3:
        return dot3(a, b)                                  # OK（N == 3 なので b も 3）
    return dot3(a, b)                                      # NG

fn dot_loose(let a: list[float], let b: list[float]) -> float:
    if len(a) == 3:
        return dot3(a, b)                                  # NG 不明（b の長さが分からない）
    return 0.0
```

`dot_any` の最後の行は、試作では「不明」。`N != 3` を事実に持てば「合わない」になる。どちらにするかは 2-2 で決める。

## 5. 複数の配列を持つクラス（計算だけ）

```ar
class Particles<|N: int|>:
    mut x: list[float]<|N|>
    mut v: list[float]<|N|>

    fn step(mut self, let dt: float) -> None:
        for i in range(self.N):
            self.x[i] += self.v[i] * dt

mut p = Particles([0.0, 0.0], [1.0, 2.0])                  # OK（N = 2）
p.x[0] = 5.0                                               # OK
Particles([0.0], [1.0, 2.0])                               # NG 合わない
p.x.append(1.0)                                            # NG（長さを変える操作）
p.x = [1.0]                                                # NG 不明
```

## 6. 長さ以外の値（計算だけ）

```ar
class Quantity<|L: int, T: int|>:
    let v: float

    fn __add__(let self, let o: Quantity<|L, T|>) -> Quantity<|L, T|>:
        return Quantity<|L, T|>(self.v + o.v)

    fn __mul__<|L2: int, T2: int|>(let self, let o: Quantity<|L2, T2|>) -> Quantity<|L + L2, T + T2|>:
        return Quantity<|L + L2, T + T2|>(self.v * o.v)

let w = Quantity<|1, 0|>(3.0)
let area = w * w                                           # OK（Quantity<|2, 0|>）
area + w * w                                               # OK
area + w                                                   # NG 合わない
Quantity(3.0)                                              # NG（L と T が決まらない）

class Mat<|R: int, C: int|>:
    let a: list[float]<|R * C|>

Mat<|2, 3|>([1.0, 2.0, 3.0, 4.0, 5.0, 6.0])                # OK
Mat<|2, 3|>([1.0, 2.0, 3.0, 4.0, 5.0])                     # NG 合わない
```

## 7. タグ（未確認）

```ar
tag Sorted by is_sorted

fn sort(let xs: list[int]) -> Intersection[list[int], Sorted]:
    return sorted(xs) assume Sorted

fn search(let xs: Intersection[list[int], Sorted], let key: int) -> int: ...

search(sort(raw), 5)                                       # OK
if is_sorted(raw):
    search(raw, 5)                                         # OK
search(raw, 5)                                             # NG
mut ys = sort(raw)
ys.append(0)
search(ys, 0)                                              # NG（書き換えられる束縛はタグを持てない）
```
