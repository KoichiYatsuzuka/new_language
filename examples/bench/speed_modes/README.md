# speed_modes — 3 つの実行モードの速度の調査のベンチ

`native_object_access_plan.md` の速度の調査（2026-10-25）で使ったベンチ（7-1 で取り込んだ）。同じ計算を

| モード | 何を走らせるか |
|---|---|
| `interp` | `sim_core.ar` をインタープリタ（VM）で |
| `native` | 同じ `sim_core.ar` を `--compile` した `.arc`（コンパイル済み） |
| `cpp` | `cpp/sim_core.ar`。数値の計算を C++ のカーネル（`cpp/sim_kernels.cpp`・`import[cpp-dll]`）で |
| `python` | 参照: 同じ計算を CPython に移した `python/*.py`（`speed_plan.md` 1-1） |
| `cxx_val` / `cxx_heap` | 参照: 同じ計算を C++ に移した `cxx/*.cpp`（clang++ `-O2`）。値で持つ形 / `Body` と `Vec3` を 1 個ずつヒープに置く形 |

で走らせ、区間ごとの時間と、区間の結果（`CHECK`）がモード間で一致するかを出す。

## 走らせ方

```powershell
./scripts/speed_modes.ps1                               # target/release の exe で 3 モード
./scripts/speed_modes.ps1 -Exe <a.exe> -B <b.exe>       # 2 つの exe をモードごとに A/B（各 exe が自分で .arc を作る）
./scripts/speed_modes.ps1 -Exe <a.exe> -B <a.exe>       # 同じ exe 同士（ノイズの幅の対照）
./scripts/speed_modes.ps1 -Micro                           # 1 操作の単価（ns）
./scripts/speed_modes.ps1 -Modes interp,native,python,cxx_val,cxx_heap   # Python・C++ と並べ、Python との比を出す
./scripts/speed_modes.ps1 -Ops -Modes interp,native,python   # micro に無い操作の単価
./scripts/speed_vs_python.ps1                           # 区間・単価・操作・起動を測り、Python・VM より遅い過程を分類する
```

例題はリポジトリの外（`%TEMP%\arrow_speed_modes`）へ写して走らせる。C++ のモードは `ar_config.json` の
`cpp.msvc` で `sim_kernels.dll` を作る（作れなければそのモードを飛ばして理由を出す）。

## ファイル

| ファイル | 内容 |
|---|---|
| `bench.ar` | 区間を測る本体（全モード共通）。`AR_BENCH_SCALE` で回数を倍にし、`AR_BENCH_ONLY=k2_energy` などで区間を絞る |
| `sim_core.ar` | `interp` / `native` の計算（`Vec3` / `Body` / `World` と `run_*`） |
| `micro.ar` / `micro_core.ar` | 1 操作の単価（`(t(操作のループ) - t(空のループ)) / n`）。`interp` / `native`。名前が `_loop` で終わるものは空の `while` とループの形が違うので、引かずに 1 要素あたりのループ込みの時間を出す。末尾の `store_temp_*` / `arg_temp` / `recv_temp`（作りたての一時値の格納・引数・レシーバ）・`let_path_*` / `let_for_var`（`let` が根の経路・`let` のリストの `for` の変数）・`arg_mut_let_param`（読むだけの関数へ渡す `mut` の値）は、複製を省くタスクの A/B 用（`implementation_logs/copy_alloc_speed_plan.md` 1-3） |
| `ops.ar` / `ops_core.ar` | `micro` に無い操作 60 個の単価（呼び出しの形・list / dict / set・文字列・型の判定・例外など）。`AR_BENCH_ONLY=<名前>` で 1 つに絞り、`AR_PROF_M` で繰り返す（プロファイル用）。CPython の移しは `python/ops.py`（`speed_plan.md` 1-2） |
| `slowdown.ar` / `slowdown_core.ar` | コンパイルすると VM より遅くなる操作の分解（束縛する形としない形を並べる）。`scripts/native_slowdown.ps1` で走らせる（`implementation_plans/native_slowdown_analysis.md`） |
| `cpp/sim_core.ar` | `cpp` の計算（同じクラス。数値の計算だけ C++） |
| `cpp/sim_kernels.cpp` / `.h` / `.def` | C++ のカーネル（演算の順は `sim_core.ar` と同じなので結果がビット単位で一致する） |
| `cpp/micro_ffi.ar` / `cpp/micro_ffi_bench.ar` | C++ の呼び出しの単価 |
| `python/*.py` | `sim_core` / `bench` / `micro` を CPython に移したもの（普通のクラス・演算の順は同じ） |
| `cxx/*.cpp` / `cxx/sim.h` | 同じものを C++ に移したもの（単価は呼び出しを展開させず、読み書きは毎回メモリに対して行う） |

区間: `k1_step`（数値のメソッド）・`k2_energy`（`list[Body]` の反復と `let self` のメソッドの連鎖）・`k3_record`
（`list[float]` への追加と集計）・`k4_labels`（文字列の連結・`int` → `str`）・`k5_spawn`（生成）・`k6_boundary`
（インタープリタからコンパイル済みのメソッドを呼ぶ境界）・`process_wall`（起動を含むプロセス全体）。

⚠ この階層は `scan_examples` などの例題ゲートの対象外（各カテゴリの直下だけを見る）。`cpp/` は DLL を作らないと
走らない。
