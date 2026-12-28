<#
.SYNOPSIS
  コメント内の `識別子` が src/ に実在するかを検査するゲート（#51）。

.DESCRIPTION
  この系列で最も繰り返した事故は「**削除・改名した関数を指すコメントが残る**」こと。
  #33 で消した `exec_for_stmt` / `has_escape` / `vm_mode` などを指す記述が 61 箇所あり、
  そのうち 2 件は**実際に指示が矛盾**していた（`toplevel_visible_globals` を渡せ、と
  書いてある一方で main.rs は「それを渡すな」と書いていた）。コンパイラは何も言わない。

  やること: src/**/*.rs のコメント行から `` `name` `` を拾い、
  コード側（コメントを除いた本文）にその識別子が 1 度も現れなければ報告する。

  ⚠ **履歴として正しい言及は落とす**。「削除済み」「#33 で削除した」「旧 …」のように
  マーカー語を同じ行に持つものは、意図的な記録なので検出しない。
  ⇒ 消した関数に言及したいときは **その行にマーカー語を書くこと**。

.PARAMETER All
  履歴扱い・ホワイトリストで落としたものも含めて全部出す（棚卸し用）。

.EXAMPLE
  ./scripts/stale_doc_refs.ps1          # ゲート（違反があれば exit 1）
  ./scripts/stale_doc_refs.ps1 -All     # 落としたものも見る
#>
param([switch]$All)

$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot   # scripts/ の 1 つ上 = リポジトリ直下
$root = Join-Path $repo 'src'
if (-not (Test-Path $root)) { Write-Error "src/ が見つからない: $root"; exit 2 }

# 履歴マーカー: この語が同じ行にあれば「意図的に消えたものへ言及している」とみなす
$histWords = @('削除', '廃止', '撤去', '以前', 'かつて', '旧 ', '旧`', '移設', 'だった', 'していた')

# 外部成果オブジェクト・命名パターン（Rust の識別子ではないので永久に「存在しない」）
# ⚠ `extend_` / `_inner` / `snake_case` は**接頭辞・接尾辞・命名規約**であって識別子ではない。
#    「`compile_fn` とその `_inner`」のように規約を説明する書き方は正当なので落とす（#57）。
$whitelist = @(
    'mi_malloc','mi_free','mi_malloc_aligned',
    'force_gate','compare_vm_modes','compare_python_impl','scan_examples','debug_session',
    'compare_wasm_frontend','compare_outputs','compare_bytecode','compare_import_paths',
    'type_obligations','hash_eq_identity','syntax_cov','generate-codebase-map',
    'repl_session','tw_stats_files','ab_bench','ab_bench_modes','dump_native_ir','prof_dist',
    'bench_field_access','fn_call','closure_call','block_expr','method_call','field_access',
    'cb_call_fn','snake_case','stubgen','extend_','_inner','ar_init','ar_event_fire',
    # 外部クレートの API 名（indexmap の raw_entry_v1）。src に同名の識別子は無くて当然。
    'raw_entry',
    # build.rs の関数（src の外）と、Linux の付属ライブラリ・動的ローダーの関数・VC++ のライブラリの名前。
    'python_link_flags','keep_python_slots','macos_python','libgcc_s','__tls_get_addr','libcmt',
    # C の演算子。`CStructLayout::size` の説明が指す。
    'sizeof',
    # Rust 標準の `f64` のメソッド。float のべき乗が使わない理由の説明が指す（open_bugs.md の #68）。
    'powi',
    # Rust 標準の内部関数名（`Rc` の解放・`RefCell` の借用の失敗）。インスタンスの参照カウントと借用を同じ形（呼ぶ所に展開しない）で
    # 書いた理由を説明するために言及する（object_memory_plan.md 2-2）。
    'drop_slow','panic_already_borrowed',
    # MSVC の実行時の関数（4 KB を超えるスタックの枠を確かめる）。振り分けのループの枠を 4 KB 未満にした理由（layout_plan.md 2-1）。
    '__chkstk',
    # CPython の内部関数名（`str.split` / `str.rsplit` の空白で切る手順）。`ops/text.rs` が同じ手順だと書くために言及する。
    'rsplit_whitespace',
    # `build.rs` が作るアセンブリの記号（Python の DLL を初めて使うときに読む入口）と、Windows 以外の Python の共有ライブラリの名前
    # （full_compile_plan.md 3-1）。どちらも src の Rust の識別子ではない。
    '__ar_py_lazy_common','libpython',
    # macOS のファイルの中の節（番地の表）と、scripts/platforms/platform_gate.py の関数（full_compile_plan.md 7-10）
    '__got','python_data_refs',
    # CPython の標準ライブラリ（partial_compiler/standalone.rs が使わない理由を書く・full_compile_plan.md 3-5）
    'modulefinder','_find_module',
    # Rust 標準の整数のメソッド名。`ops::py_floor_div` / `ops::py_mod` の doc が「これを使ってはいけない
    # （割る数が負のとき CPython と食い違う）」と書くために言及する。src から呼ばないのが正しい状態。
    'div_euclid','rem_euclid',
    # C の標準ライブラリの関数名。CPython の `_float_div_mod` が使う `fmod` を説明するために言及する（タスク 1-2）。
    'fmod',
    # C の実行時ライブラリ（MSVC の vcruntime140.dll）の関数名。段の記録を写す `memcpy` が止まっていたことと、それを避けた
    # 書き方の理由を説明するために言及する（call_speed_plan.md 2-3）。
    'memcpy','memmove','vcruntime140',
    # CPython の関数名（Objects/listobject.c 等）。CPython と同じ手順で書いた箇所の出どころを示す（タスク 1-3 / 1-4）。
    'list_richcompare','tuplerichcompare','dict_iter','PyObject_SelfIter','PyObject_GetIter','float_repr','complex_repr','object_recursive_isinstance','__module__','double_round','__doc__','__package__','__loader__','__spec__','__self__','__func__',
    # CPython の関数名（Objects/descrobject.c）。組み込みの `property` の `setter` などが写す手順の出どころ（タスク 6-1）。
    'property_copy',
    # CPython の関数名（Objects/unicodeobject.c）と、使わなかった Rust 標準のメソッド名（`char::is_control`）。
    # 文字列の `repr` と `isprintable` の出どころと、以前の判定を説明するために言及する（タスク 1-13）。
    'unicode_repr','is_control',
    # CPython のインスタンスの属性の辞書（cached_property が値を入れる先・タスク 6-5）
    '__dict__',
    # CPython の `object` のメソッド（Arrow の `object` には無い・対象外と書くために言及する・タスク 6-10）
    '__new__','__setattr__',
    # CPython の二項演算子・比較の手順の関数（Objects/abstract.c / object.c・演算子メソッドの手順・タスク 6-12）
    'binary_op1','do_richcompare',
    # CPython の `__getattr__` を呼ぶ手順の関数（Objects/typeobject.c・known_bugs.md の #11）
    'slot_tp_getattr_hook',
    # CPython の `OSError` の引数の読み方と errno → 派生の表（Objects/exceptions.c・known_bugs.md の #9）
    'oserror_init','oserror_parse_args','errnomap',
    # CPython の書式指定の小言語の関数（formatter_unicode.c / string.Formatter・タスク 3-4）
    'format_float_internal','format_string_internal','parse_field','parse_internal_render_format_spec',
    # CPython の関数名（Objects/bytesobject.c）。bytes の表示の出どころ（タスク 3-1）。
    'bytes_repr',
    # ベンチ・例題のファイル名（`examples/` の成果オブジェクトであって Rust の識別子ではない）。
    'bench_for','bench_arith','bench_method_call','bottleneck_bench','dbg_generator',
    # ⚠ **Arrow 側の型名**。メタ情報演算子が返す組み込み型（設計書 §1.5 / タスク 1-5）で
    #   あって、Rust の識別子ではない（型検査器の中では InferredType のバリアントになる予定）。
    'meta_instance','meta_function','meta_class','meta_member','meta_param','meta_condition','meta_template_param','meta_location',
    # ⚠ CPython の内部名。設計の対応関係を説明するのに要る（src に同名は無くて当然）。
    'f_lasti','gi_iframe',
    # ⚠ **Python 側のユーザーコードの識別子**。python_converter の対応表が
    #    「`def f(**opts)` の本体の `opts` → `kwargs`」のように Python が任意に付けられる
    #    名前を例示するために要る（Arrow/Rust 側に同名は無くて当然）。
    'opts'
)

$files = Get-ChildItem -Path $root -Recurse -Filter *.rs -File

# ⚠ **識別子プールには兄弟クレートも入れる**（コメント収集は src/ のままにする）。
#    src/ のコメントが `crates/arrow-frontend/` の関数を指すのは正当で、実際
#    `src/lexer/editor_tokens.rs` は `analyze_json`（crates/arrow-frontend/src/analyze.rs）
#    に言及している。プールが src/ だけだと**実在する識別子**を stale と報告してしまう。
$crateFiles = @()
$cratesRoot = Join-Path $repo 'crates'
if (Test-Path $cratesRoot) {
    # ⚠ target/ は除外する（ビルド成果オブジェクトに識別子が埋まっていて何でも「実在」になる）。
    $crateFiles = Get-ChildItem -Path $cratesRoot -Recurse -Filter *.rs -File |
        Where-Object { $_.FullName -notmatch '[\\/]target[\\/]' }
}

$code = New-Object 'System.Collections.Generic.HashSet[string]'
$comments = New-Object 'System.Collections.Generic.List[object]'

foreach ($f in $crateFiles) {
    foreach ($line in [System.IO.File]::ReadAllLines($f.FullName)) {
        if ($line.TrimStart().StartsWith('//')) { continue }
        $bare = [regex]::Replace($line, '//.*', '')
        foreach ($m in [regex]::Matches($bare, '\w+')) { [void]$code.Add($m.Value) }
    }
}

foreach ($f in $files) {
    $rel = $f.FullName.Substring($repo.Length + 1).Replace('\', '/')
    $n = 0
    foreach ($line in [System.IO.File]::ReadAllLines($f.FullName)) {
        $n++
        if ($line.TrimStart().StartsWith('//')) {
            $comments.Add([pscustomobject]@{ File = $rel; Line = $n; Text = $line })
        } else {
            # 行内コメントを落としてから識別子を集める
            $bare = [regex]::Replace($line, '//.*', '')
            foreach ($m in [regex]::Matches($bare, '\w+')) { [void]$code.Add($m.Value) }
        }
    }
}

$bad = New-Object 'System.Collections.Generic.List[object]'
$skipped = 0
foreach ($c in $comments) {
    $isHist = $false
    foreach ($w in $histWords) { if ($c.Text.Contains($w)) { $isHist = $true; break } }
    foreach ($m in [regex]::Matches($c.Text, '`([A-Za-z_][A-Za-z0-9_]*(?:::[A-Za-z0-9_]+)*)(?:\(\))?`')) {
        $id = ($m.Groups[1].Value -split '::')[-1]
        if ($id.Length -lt 4) { continue }
        if ($id -cnotmatch '^[a-z_][a-z0-9_]*$') { continue }   # 型名・定数は対象外
        if ($code.Contains($id)) { continue }
        if ($whitelist -contains $id) { $skipped++; if (-not $All) { continue } }
        elseif ($isHist) { $skipped++; if (-not $All) { continue } }
        $bad.Add([pscustomobject]@{ Id = $id; File = $c.File; Line = $c.Line; Hist = $isHist })
    }
}

if ($bad.Count -eq 0) {
    Write-Host "OK: src/ のコメントに実在しない識別子への参照はありません（履歴・外部参照 $skipped 件を除外）" -ForegroundColor Green
    exit 0
}

Write-Host "存在しない識別子への参照: $($bad.Count) 件" -ForegroundColor Yellow
foreach ($g in ($bad | Group-Object Id | Sort-Object Count -Descending)) {
    Write-Host ("  {0}  ({1})" -f $g.Name, $g.Count) -ForegroundColor Yellow
    foreach ($b in $g.Group) {
        $tag = if ($b.Hist) { ' [履歴扱い]' } else { '' }
        Write-Host ("      {0}:{1}{2}" -f $b.File, $b.Line, $tag)
    }
}
Write-Host ""
Write-Host "直し方: ①現在の名前へ書き換える ②消えたものに言及したいなら同じ行に" -ForegroundColor Cyan
Write-Host "        「削除済み」等のマーカー語を書く ③外部成果オブジェクトならスクリプト冒頭の" -ForegroundColor Cyan
Write-Host "        `$whitelist に足す" -ForegroundColor Cyan
if ($All) { exit 0 }
exit 1
