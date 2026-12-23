# test_build_gate.ps1 — `cargo test`（**debug**）がビルドできるかだけを見るゲート。
#
# ⚠⚠ **なぜ要るのか**: `#[cfg(debug_assertions)]` / `#[cfg(test)]` のコードは **release ビルドには存在しない**。
#   `scripts/*.ps1` のゲートは全部 `target/release` を見るので、
#   **そこが壊れても全ゲートが緑のまま `cargo test` だけがビルド不能**になる。
#   命令の索引の表が debug 限定だったとき（今は `src/vm/operands.rs` で release でも止まる）に、`Op` の足し忘れで 2 回起きている:
#     - 2026-09-08 `15aa677`  `Op::CoerceFloat`                         … **73 コミット**気づかず
#     - 2026-09-19 `c06254f` / `8c61d07`  `SeqExtend`/`SeqFinish`/`DictMerge` … **8 コミット**気づかず
#
# ⚠⚠ **`cargo test --release` は網にならない。** debug 限定のコードがコンパイルされないので、
#   `--release` 付きだと「784 passed」と出たまま通ってしまう（2 回目はこれで見逃した）。
#   ⇒ **このスクリプトは `--release` を付けない。**
#
# ⚠ AST（`Stmt` / `Expr`）を変えたときの `src/frontend_tests/` の取りこぼしも、
#   テストが**別ビルド**である以上 `cargo build` では出ない。ここで出る。
#
# ⚠ 見るのは**ビルドが通るか**だけ。テストの合否は `cargo test` を別に走らせること
#   （このゲートは「毎回」走る側なので、実行時間を 0 に近く保つ）。
#   キャッシュが効いていれば 1 秒未満、`src/` を触った直後でも 20 秒程度。
#
# ⚠ VS Code 拡張のフロントエンド（`crates/arrow-frontend`）のビルドも見る（`cargo check`・full_compile_plan.md 5-3）。ワークスペース外
#   （`Cargo.toml` の `exclude`）で、`src/interpreter.rs` などを `#[path]` で取り込むので、そこへ足した `mod` に `#[path]` が無いと
#   こちらだけビルドできなくなる（5-2 でそうなり、気づかなかった）。診断が `arrow.exe` と同じかは `compare_wasm_frontend.ps1` が見る。
#
# ⚠ 評価コアのビルド（`cargo check --no-default-features --features vm`・FFI と Python 相互運用を外したもの）も見る
#   （ffi_value_exchange_plan.md 7-7）。`native` 限定のモジュールを条件なしで参照すると、既定のビルドは通るのに
#   こちらだけ通らなくなる（`parser/imports` が `python_converter` / `rs_loader` を参照して、気づかれないまま壊れていた）。
#   機能の組が違うので `target/nodefault` に分けてビルドする（`target/debug` のキャッシュを崩さない）。
#
# ⚠ VM の無い lib（`crates/arrow-core`・同じ `src/` を feature `vm` なしで読む）のビルドも見る（`cargo check`・full_compile_plan.md 6-3）。
#   VM の中の型や関数を、実行時の側から `#[cfg(feature = "vm")]` なしで参照すると、`arrow` は通るのにこちらだけ通らなくなる。
#
# 使い方: ./scripts/test_build_gate.ps1
#   他のゲートからは `scan_examples.ps1` / `force_gate.ps1` が前段として呼ぶ
#   （そちらは `-SkipTestBuild` で飛ばせる）。

$ErrorActionPreference = 'Continue'
$repo = Split-Path -Parent $PSScriptRoot   # scripts/ の 1 つ上 = リポジトリ直下

Push-Location $repo
try {
    # ⚠ 出力はそのまま流す。PS 5.1 で native exe の stderr を `2>&1` で畳むと
    #   NativeCommandError になって成功でも $? が false になる（CLAUDE.md の注意）。
    cargo test --no-run --quiet
    $code = $LASTEXITCODE
    # 評価コアでは使われない関数などの警告（dead_code など）は数十件あるので出さない（見るのはビルドが通るかだけ）
    $saved = @($env:CARGO_TARGET_DIR, $env:RUSTFLAGS)
    $env:CARGO_TARGET_DIR = Join-Path $repo 'target' | Join-Path -ChildPath 'nodefault'
    $env:RUSTFLAGS = '-A warnings'
    cargo check --no-default-features --features vm --quiet
    $coreCode = $LASTEXITCODE
    cargo check -p arrow-core --quiet
    $noVmCode = $LASTEXITCODE
    # フロントエンドは自分の target/（crates/arrow-frontend/target）を使う
    $env:CARGO_TARGET_DIR = $saved[0]
    Push-Location (Join-Path $repo 'crates' | Join-Path -ChildPath 'arrow-frontend')
    cargo check --quiet
    $frontendCode = $LASTEXITCODE
    Pop-Location
    $env:RUSTFLAGS = $saved[1]
}
finally {
    Pop-Location
}

if ($code -ne 0) {
    Write-Host ''
    Write-Host 'TEST-BUILD-GATE: FAILED — cargo test (debug) がビルドできない' -ForegroundColor Red
    Write-Host '  ⚠ release ゲートは全部緑のままになるので、ここで止めること。' -ForegroundColor Yellow
    Write-Host '  よくある原因: 新しい Op を src/vm/operands.rs に登録し忘れ /' -ForegroundColor Yellow
    Write-Host '                AST 変更に src/frontend_tests/ が追随していない。' -ForegroundColor Yellow
    exit 1
}
if ($coreCode -ne 0) {
    Write-Host ''
    Write-Host 'TEST-BUILD-GATE: FAILED — 評価コア（cargo check --no-default-features --features vm）がビルドできない' -ForegroundColor Red
    Write-Host '  よくある原因: native 限定のモジュール（python_converter / rs_loader / pyo3 など）を' -ForegroundColor Yellow
    Write-Host '                #[cfg(feature = "native")] なしで参照している。' -ForegroundColor Yellow
    exit 1
}
if ($noVmCode -ne 0) {
    Write-Host ''
    Write-Host 'TEST-BUILD-GATE: FAILED — VM の無い lib（cargo check -p arrow-core）がビルドできない' -ForegroundColor Red
    Write-Host '  よくある原因: VM の型や関数（vm::op / vm::run など）を #[cfg(feature = "vm")] なしで参照している /' -ForegroundColor Yellow
    Write-Host '                src/vm/absent.rs に同じ名前のものが無い / 依存を crates/arrow-core/Cargo.toml に足していない。' -ForegroundColor Yellow
    exit 1
}
if ($frontendCode -ne 0) {
    Write-Host ''
    Write-Host 'TEST-BUILD-GATE: FAILED — VS Code 拡張のフロントエンド（crates/arrow-frontend）がビルドできない' -ForegroundColor Red
    Write-Host '  よくある原因: src/interpreter.rs などへ足した mod に #[path = "interpreter/.."] が無い /' -ForegroundColor Yellow
    Write-Host '                crates/arrow-frontend/src/lib.rs に新しいファイルの mod が無い。' -ForegroundColor Yellow
    exit 1
}

Write-Host 'TEST-BUILD-GATE: ok (cargo test --no-run, debug)' -ForegroundColor Green
exit 0
