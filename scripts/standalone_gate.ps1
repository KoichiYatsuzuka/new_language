# standalone_gate.ps1 — 目標に届いたかを確かめる試験（full_compile_plan.md 1-1）。
#
# gate/ の正常系のうち外部言語を使わないテスト（D-1）を、`arrow.exe` なしで動く形にビルドし、`arrow.exe` も `.ar` も
# Python も VC++ 再頒布可能パッケージも無い環境で走らせ、exit と出力が `arrow <テスト>.ar` と同じかを数える。
# 外部言語が Python だけのテスト（D-5・3-5）は別に数える: 同じ環境で、登録された Python（PEP 514。PATH には足さない）で走らせて
# 同じかを見て、登録も見ない環境（`AR_PY_NO_REGISTRY=1`・Python の無い機械の代わり）では、足りない Python の版を出して止まるかを見る。
#
# ── 手順 ────────────────────────────────────────────────────────────────────
#   1. 基準: gate/ を `gates_every_time.ps1` と同じ引数で走らせた結果（保存があれば読むだけ）。
#   2. 対象を分ける: 正常系（名前が `_error` で終わらない）を `AR_CHECK_ONLY=1 AR_DIAG_IMPORTS=1` で検査だけ走らせ、
#      import 先を含めて言語のタグを書いた import を集める（`src/diag_out.rs` の `import_lang`）。外部言語のタグ
#      （$ForeignTags）が 1 つでもあれば対象外（`py_list` などの型を書いたテストも Python）。ただし Python のタグだけなら
#      Python のテスト。知らないタグは止める（黙って振り分けない）。
#   3. 作業フォルダ（一時フォルダの下・祖先に ar_config.json が無いこと）に gate/ とリポジトリの ar_config.json
#      （LLVM の場所）を写し、写しからテストごとにビルドする:
#        目標 1: arrow.exe --standalone <テスト>.ar -o <出力のフォルダ>        → 起動用 exe・付属 DLL・.arc
#        目標 2: arrow.exe --standalone-exe <テスト>.ar -o <出力のフォルダ>    → <名前>.exe 1 つだけ
#      どちらも、走らせるのは <出力のフォルダ>\<テストの名前>.exe（引数なし）。C / C++・C#・JS・Rust を
#      使うテストは、ビルドがエラーで止まることを確かめる（D-1）。
#      ⚠ `--standalone` は -Exe の隣の起動用 exe（`arrow_launcher.exe`）を <名前>.exe として、付属 DLL（`arrow_runtime.dll`）と一緒に写す
#        （3-4。先に `cargo build --release -p arrow-runtime -p arrow-launcher`）。`--standalone-exe` は -Exe の隣の静的ライブラリ
#        （`arrow_standalone_rt.lib`）とモジュールの機械語をリンクして <名前>.exe にする（6-7。先に `cargo build --release -p arrow-standalone`）。
#        最初の 1 件で <名前>.exe ができなければ、全部を「ビルドできない」と数えて終わる。
#      ⚠ その前に、写される付属 DLL（目標 1）・リンクする静的ライブラリと `--bundle` の出来合いの exe（目標 2）に VM のコードが入っていないことを見る（6-5・目標 3）:
#        VM のコンパイラだけが持つ文字列（$VmMarker）が無いこと。同じ文字列が -Exe には在ることも見る（文面を変えたときに、
#        何も見ない確かめにならないように）。入っていれば exit 2。
#   4. ビルドが終わったら写した gate/ を消す（生成物にソースの絶対パスが残っていても読めないように）。
#   5. 出力のフォルダを確かめる:
#        FILES: `.ar` / `.py` / `.pyi` / `.pyd` / `arrow.exe` が無いこと。目標 2 は `<名前>.exe` 1 つだけ。Python のテストは、
#               プログラムの Python のモジュールと `python` だけを書いた ar_config.json はあってよい（3-5）。
#        DEPS : フォルダの中の全ファイル（埋め込まれた DLL を含む）の PE の import が、フォルダの中か Windows の
#               System32 で解決し、Python・VC++ 再頒布可能パッケージ（$DenyDll）に頼らないこと。
#        SOURCE: 元のソースの文字列が残っていないこと（6-6・D-22）。ビルドが `Compiled : …` に出したモジュールごとに、gate/ の `.ar` の
#               コメントの行と長いコードの行（$MinComment / $MinCode 文字以上）を、全部の `.arc` と写しから探す（目標 2 は、exe の束の手前の
#               全部〔リンクした機械語〕と束の中の写し。束に `.arc` があれば、機械語をリンクできていないので不合格・6-7）。静的
#               ライブラリが自分で持つ行（組み込みの宣言 `builtins.ars` と同じ文を書いたテスト）は数えない。写して配る Python のモジュールは見ない。
#   6. 走らせる: 作業ディレクトリはテストのディレクトリのデータの写し（`.ar` / `.arc` / `.ars`・Python のモジュール・
#      ar_config.json を除く。テストが `"<名前>.ar"` と書いて開くファイルだけは写す）。環境変数は SystemRoot / windir /
#      SystemDrive / TEMP / TMP / PATH（System32 と Windows だけ）。TEMP / TMP は走らせるごとに別の空のフォルダ。標準入力は NUL。
#      Python のテストは `AR_PY_NO_REGISTRY=1` を足してもう 1 回走らせる。引数は無し（テストの文に `no-source` があれば `--no-source`:
#      `e.code_context` を読むテストは、これで単独で動くプログラム（空・D-22）と `arrow.exe`（ソースの行）の期待を分ける）。
#      VM: `AR_VM_RUNS=1` で、VM（バイトコードを走らせる部分）が動いた所を stderr に出させ、VM を使ったプログラムを数える（6-1・目標 3 までの残り。
#      比べる前にその行は除く）。
#      FRONT: 同じ `AR_VM_RUNS=1` で、構文解析・メタ関数の展開・型検査が走った所も出る。`start`（プログラムの最初の文の前）があれば、
#      起動時にソースを処理し直している（6-2 で無くした）。`run`（プログラムが `parse_ar` などを呼んだ）は件数だけ出す。
#      TEMP: 終わった後に一時フォルダが空であること（`.arc` の機械語はメモリから読む・4-3）。
#   7. 比べる: exit・stdout・stderr（両側から VM のダンプと静的な警告を除いたもの）。改行は LF にそろえる。
#      ⚠ 単独で動くプログラムのエラー表示は、位置と関数の名前だけでソースの行が無い（D-22）。基準の stderr からだけ、トレースバックの
#        ソースの行を除く（走らせた側に出ていれば不合格）。
#      ⚠ 静的な警告は除く（ビルドのときに作った文を起動時に出す・6-2。ファイル名の書き方が基準の実行と違う）。
#      ⚠ メタ関数の `print` は展開するとき、つまりビルドのときに出る（6-2）。基準の stderr の行のうち、ビルドの stderr に出た行は除く。
#      Python の無い回（NOPY）: exit が 0 でも負（落ちた）でも 101（パニック）でもなく、出力に `Python <版> was not found` があること。
#
# ── 試験そのものの確かめ（-MockBuild）────────────────────────────────────────
#   ビルドの代わりに arrow.exe を <名前>.exe として置き、写した `.ar` を引数に走らせる（写しは消さない）。
#   DEPS（python312.dll・VCRUNTIME140.dll）と RUN（python312.dll が見つからず起動しない）が落ちれば、それぞれの
#   確かめが働いている。`-LooseEnv` を足すと環境を絞らずに走らせ、RUN の比べ方が基準と一致することを確かめられる
#   （どちらの形でも合格には数えない）。
#   `-ExtraPath <dir>,..` は、環境は絞ったまま PATH の前に足す（1-2 の調べ: python312.dll だけを見せて、ほかに何に
#   頼るかを見る）。モックはコンパイルしないので、作業フォルダに ar_config.json を写さない（設定への依存が見える）。
#   `-MockExe <exe>` は、置く exe だけを替える（基準は -Exe の保存した結果のまま。ビルドの形を変えた exe を、gate/ の
#   `.arc` を作り直さずに確かめる・1-3）。
#
# 使い方:
#   ./scripts/standalone_gate.ps1                 # 目標 1
#   ./scripts/standalone_gate.ps1 -Goal 2         # 目標 2
#   ./scripts/standalone_gate.ps1 -List           # 対象と対象外（外部言語のタグ）の一覧だけ
#   ./scripts/standalone_gate.ps1 -Only 'lang\\basics\\'   # 相対パスの正規表現で絞る
#   ./scripts/standalone_gate.ps1 -Min 621        # 動いた件数が 621 未満なら exit 1（-MinPython は Python のテストの件数）
#   ./scripts/standalone_gate.ps1 -MaxVm 3        # プログラムの実行で VM を使ったプログラムが 3 を超えたら exit 1（既定は 0。-1 なら見ない。
#                                                 # -MaxFront は起動時にソースを処理したプログラムの件数・既定 0）
#   ./scripts/standalone_gate.ps1 -MockBuild [-LooseEnv] -Only '...'   # 試験そのものの確かめ（Python のテストは走らせない）
# 最後の行は `STANDALONE-GATE (goal N): <動いた件数> / <対象の件数> passed; Python: <件数> / <件数> passed …`。
# 詳細は target/standalone_gate/report_g<N>.txt（Python のテストは行末に [py]）。
# その前の `VM:` / `FRONT:` の行は、VM を使ったプログラムと、起動時にソースを処理したプログラムの件数（一覧は report の `VM-RUN` / `FRONT-RUN`）。
# exit: 0 = 走り終えた（件数は最後の行）、1 = -Min / -MinPython を下回った・-MaxVm / -MaxFront を超えた・外部言語のテストがビルドできた（D-1 に反する）、
#       2 = 対象を分けられなかった・基準が落ちている・付属 DLL・静的ライブラリ・出来合いの exe に VM が入っている。
# ⚠ このファイルは日本語コメントを含むので UTF-8 BOM 付きで保存すること（PS5.1 は BOM 無しを ANSI で読む）。
param(
    [ValidateSet(1, 2)][int]$Goal = 1,
    [string]$Exe = '',
    [string]$Only = '',
    [int]$Jobs = 0,
    [int]$TimeoutSec = 60,
    [int]$BuildTimeoutSec = 300,
    [int]$Min = -1,
    [int]$MinPython = -1,
    [int]$MaxVm = 0,
    [int]$MaxFront = 0,
    [switch]$MockBuild,
    [switch]$LooseEnv,
    [string[]]$ExtraPath = @(),
    [string]$MockExe = '',
    [switch]$Keep,
    [switch]$List
)

$ErrorActionPreference = 'Stop'
if (($ExtraPath.Count -gt 0 -or $LooseEnv -or $MockExe) -and -not $MockBuild) { Write-Host '-ExtraPath / -LooseEnv / -MockExe weaken the check; use them only with -MockBuild' -ForegroundColor Red; exit 2 }
$repo = Split-Path -Parent $PSScriptRoot
if (-not $Exe) { $Exe = Join-Path $repo 'target\release\arrow.exe' }
if (-not (Test-Path $Exe)) { Write-Host "not built: $Exe (run: cargo build --release)" -ForegroundColor Red; exit 2 }
$Exe = (Resolve-Path $Exe).Path
# 配るファイルに VM が入っていないこと（6-5）。`src/vm/compiler/entry.rs` の診断の環境変数の名前で見る
$VmMarker = 'AR_VM_DUMP'
function Test-SgVm([string]$Path) {
    return [Text.Encoding]::GetEncoding(28591).GetString([IO.File]::ReadAllBytes($Path)).Contains($VmMarker)
}
if (-not $MockBuild -and -not $List) {
    if (-not (Test-SgVm $Exe)) { Write-Host "'$VmMarker' is not in $Exe; choose another marker of the VM" -ForegroundColor Red; exit 2 }
    foreach ($name in $(if ($Goal -eq 1) { @('arrow_runtime.dll') } else { @('arrow_standalone_rt.lib', 'arrow_standalone.exe') })) {
        $shipped = Join-Path (Split-Path -Parent $Exe) $name
        # 無いときは、下のビルドが足りないものを示して止まる
        if (Test-Path -LiteralPath $shipped) {
            if (Test-SgVm $shipped) { Write-Host "$shipped contains the VM ('$VmMarker')" -ForegroundColor Red; exit 2 }
            Write-Host ('no VM in {0} ({1:N1} MB)' -f $shipped, ((Get-Item -LiteralPath $shipped).Length / 1MB))
        }
    }
}
. (Join-Path $PSScriptRoot 'gate_run.ps1')
. (Join-Path $PSScriptRoot 'gate_judge.ps1')
if ($Jobs -le 0) { $Jobs = [Math]::Max(1, [int]([Environment]::ProcessorCount / 2)) }
$gateRoot = (Resolve-Path (Join-Path $repo 'gate')).Path

# 外部言語のタグ（D-1 で最初は対象外）と、Arrow のモジュールのタグ（`parser/imports/dispatch.rs` の `load_module`）。
# ⚠ どちらにも無いタグは止める（タグを足したら、どちらかに足す）。
$ForeignTags = @('py', 'py-int', 'rs', 'cs-dll', 'cs-proc', 'js-proc', 'cpp-dll', 'cpp-lib')
$ArrowTags = @('ar', 'tl', 'arc', 'tlc')
$PythonTags = @('py', 'py-int')
# フォルダの外に在ってはいけない DLL（Python・VC++ 再頒布可能パッケージ）。System32 に在っても頼ってはいけない。
$DenyDll = '^(python\d*|libpython.*|vcruntime\d+(_\d+)?|msvcp\d+(_\w+)?|vcomp\d+|concrt\d+|vccorlib\d+|ucrtbased|vcruntime\d+d|msvcp\d+d)\.dll$'

Add-Type -TypeDefinition @'
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
using System.Text;

public static class SgPe {
    public class Image { public long Offset; public string ExportName; public List<string> Imports = new List<string>(); }

    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    public static extern bool CreateHardLink(string newFile, string existingFile, IntPtr sa);

    static uint U32(byte[] b, long o) { if (o < 0 || o + 4 > b.Length) throw new IndexOutOfRangeException(); return BitConverter.ToUInt32(b, (int)o); }
    static ushort U16(byte[] b, long o) { if (o < 0 || o + 2 > b.Length) throw new IndexOutOfRangeException(); return BitConverter.ToUInt16(b, (int)o); }
    static string CStr(byte[] b, long o) {
        if (o < 0 || o >= b.Length) throw new IndexOutOfRangeException();
        long e = o; while (e < b.Length && b[e] != 0 && e - o < 260) e++;
        return Encoding.ASCII.GetString(b, (int)o, (int)(e - o));
    }

    // ファイルの中の PE イメージ（先頭のものと、埋め込まれたもの）を全部読む。
    public static List<Image> Scan(byte[] b) {
        var list = new List<Image>();
        for (long i = 0; i + 0x40 < b.Length; i++) {
            if (b[i] != 0x4D || b[i + 1] != 0x5A) continue;
            int lfanew = BitConverter.ToInt32(b, (int)(i + 0x3C));
            if (lfanew < 0x40 || lfanew > 0x10000) continue;
            long p = i + lfanew;
            if (p + 24 > b.Length || b[p] != 0x50 || b[p + 1] != 0x45 || b[p + 2] != 0 || b[p + 3] != 0) continue;
            try { list.Add(Parse(b, i, p)); }
            catch (IndexOutOfRangeException) { if (i == 0) throw; }
        }
        return list;
    }

    static Image Parse(byte[] b, long baseOff, long p) {
        var img = new Image { Offset = baseOff };
        long coff = p + 4;
        int nSec = U16(b, coff + 2);
        int sizeOpt = U16(b, coff + 16);
        long opt = coff + 20;
        ushort magic = U16(b, opt);
        bool pe64 = magic == 0x20b;
        if (!pe64 && magic != 0x10b) throw new IndexOutOfRangeException();
        long dd = opt + (pe64 ? 112 : 96);
        uint nRva = U32(b, opt + (pe64 ? 108 : 92));
        long secs = opt + sizeOpt;
        Func<uint, long> off = rva => {
            for (int s = 0; s < nSec; s++) {
                long h = secs + 40L * s;
                uint vs = U32(b, h + 8), va = U32(b, h + 12), raw = U32(b, h + 16), ptr = U32(b, h + 20);
                if (rva >= va && rva < va + Math.Max(vs, raw)) return baseOff + ptr + (rva - va);
            }
            return baseOff + rva;   // ヘッダの中
        };
        if (nRva > 0) {
            uint er = U32(b, dd), es = U32(b, dd + 4);
            if (er != 0 && es != 0) img.ExportName = CStr(b, off(U32(b, off(er) + 12)));
        }
        if (nRva > 1) {
            uint ir = U32(b, dd + 8);
            if (ir != 0) {
                for (long d = off(ir); ; d += 20) {
                    uint name = U32(b, d + 12), first = U32(b, d + 16), orig = U32(b, d);
                    if (name == 0 && first == 0 && orig == 0) break;
                    img.Imports.Add(CStr(b, off(name)));
                }
            }
        }
        if (nRva > 13) {
            uint dr = U32(b, dd + 8 * 13);
            if (dr != 0) {
                for (long d = off(dr); ; d += 32) {
                    uint attr = U32(b, d), name = U32(b, d + 4);
                    if (attr == 0 && name == 0) break;
                    img.Imports.Add(CStr(b, off(name)));
                }
            }
        }
        return img;
    }
}
'@

Add-Type -TypeDefinition @'
using System.Collections.Generic;

public static class SgText {
    // `b` の `from` バイト目から `to` の手前までに在る `needles`（どれも 8 バイト以上）の番号。先頭の 8 バイトで引くので、数によらず 1 回なめるだけ
    // （先頭の 2 バイトの表 `first` で、ほとんどの位置をすぐ飛ばす: 目標 2 は exe の全体、約 12 MB を見る）
    public static List<int> Find(byte[] b, long from, long to, byte[][] needles) {
        var heads = new Dictionary<ulong, List<int>>();
        var first = new bool[65536];
        for (int n = 0; n < needles.Length; n++) {
            ulong h = System.BitConverter.ToUInt64(needles[n], 0);
            first[(int)(h & 0xFFFF)] = true;
            List<int> l;
            if (!heads.TryGetValue(h, out l)) { l = new List<int>(); heads.Add(h, l); }
            l.Add(n);
        }
        var found = new SortedSet<int>();
        ulong w = 0;
        for (long i = from; i < to; i++) {
            w = (w >> 8) | ((ulong)b[i] << 56);
            if (!first[(int)(w & 0xFFFF)]) continue;
            long at = i - 7;
            List<int> l;
            if (at < from || !heads.TryGetValue(w, out l)) continue;
            foreach (int n in l) {
                var t = needles[n];
                if (at + t.Length > to) continue;
                int k = 8;
                while (k < t.Length && b[at + k] == t[k]) k++;
                if (k == t.Length) found.Add(n);
            }
        }
        return new List<int>(found);
    }
}
'@

# ── 子プロセスを並列に走らせる（gate_run.ps1 の Start-GateProcess と同じく cmd のリダイレクトでファイルへ落とす）──
# Items: Exe / ArgText（引用符を付けた引数の文字列）/ WorkDir / Env（$null = 親の環境を引き継ぐ）/ Out / Err、
#        ExtraEnv（無くてよい。上の環境に足すもの）。
# 各 Item に Exit（時間切れは $null）/ TimedOut / Ms を足す。
function Invoke-SgProcesses($Items, [int]$Limit, [int]$Timeout) {
    $cmd = Join-Path $env:SystemRoot 'System32\cmd.exe'
    $running = New-Object System.Collections.Generic.List[object]
    $next = 0
    try {
        while (($next -lt $Items.Count) -or ($running.Count -gt 0)) {
            while (($next -lt $Items.Count) -and ($running.Count -lt $Limit)) {
                $it = $Items[$next]; $next++
                $psi = New-Object System.Diagnostics.ProcessStartInfo
                $psi.FileName = $cmd
                $psi.Arguments = '/d /c ""' + $it.Exe + '" ' + $it.ArgText + ' <NUL >"' + $it.Out + '" 2>"' + $it.Err + '""'
                $psi.WorkingDirectory = $it.WorkDir
                $psi.UseShellExecute = $false
                $psi.CreateNoWindow = $true
                if ($null -ne $it.Env) {
                    $psi.EnvironmentVariables.Clear()
                    foreach ($k in $it.Env.Keys) { $psi.EnvironmentVariables[$k] = [string]$it.Env[$k] }
                }
                if ($it.ExtraEnv) { foreach ($k in $it.ExtraEnv.Keys) { $psi.EnvironmentVariables[$k] = [string]$it.ExtraEnv[$k] } }
                $running.Add([pscustomobject]@{ It = $it; P = [Diagnostics.Process]::Start($psi); Sw = [Diagnostics.Stopwatch]::StartNew() })
            }
            [Threading.Thread]::Sleep(10)
            foreach ($r in $running.ToArray()) {
                $timedOut = $false
                if ((-not $r.P.HasExited) -and ($r.Sw.Elapsed.TotalSeconds -gt $Timeout)) {
                    & taskkill /T /F /PID $r.P.Id *> $null
                    $null = $r.P.WaitForExit(5000)
                    $timedOut = $true
                }
                if ($r.P.HasExited -or $timedOut) {
                    $null = $running.Remove($r)
                    $r.It | Add-Member -Force NoteProperty TimedOut $timedOut
                    $r.It | Add-Member -Force NoteProperty Exit $(if ($timedOut) { $null } else { $r.P.ExitCode })
                    $r.It | Add-Member -Force NoteProperty Ms ([int]$r.Sw.Elapsed.TotalMilliseconds)
                }
            }
        }
    } finally {
        foreach ($r in $running.ToArray()) { & taskkill /T /F /PID $r.P.Id *> $null }
    }
}

function ConvertTo-SgText([string]$Text) { return ($Text -replace "`r`n", "`n") }

# VM と解析器が動いた所の行（`AR_VM_RUNS=1`・`src/run_report.rs`）:
#   `VM-RUN<TAB><expand|run><TAB><call|resume><TAB><ファイル>:<行>`・`FRONT-RUN<TAB><start|run><TAB><parse|expand|check><TAB><ファイル>`
$RunLine = '(?m)^(VM-RUN|FRONT-RUN)\t(\w+)\t(\w+)\t(.*)\n?'

# stderr から、VM のダンプ（Invoke-GateSuite が付ける）・VM と解析器が動いた所の行・静的な警告（`Warning: …` から空行まで）を除く（基準と走らせた側の両方）。
function Get-SgStderr([string]$Text) {
    $rest = (Split-GateVmDump ((ConvertTo-SgText $Text) -replace $RunLine, '')).Rest
    $out = New-Object System.Collections.Generic.List[string]
    $inWarn = $false
    foreach ($line in ($rest -split "`n")) {
        if ($line -match '^Warning: ' -and $line -notmatch '^Warning: compiled module') { $inWarn = $true; continue }
        if ($inWarn) { if ($line -eq '') { $inWarn = $false }; continue }
        $out.Add($line)
    }
    return ($out -join "`n")
}

# トレースバックのソースの行（`  File "..", line N, col M, in f` に続く、空白 4 つで始まる行）を除く
function Remove-SgSourceLines([string]$Text) {
    $out = New-Object System.Collections.Generic.List[string]
    $inFrame = $false
    foreach ($line in ($Text -split "`n")) {
        if ($line -match '^  File ".*", (line \d+, col \d+, )?in ') { $inFrame = $true }
        elseif ($inFrame -and $line.StartsWith('    ')) { continue }
        else { $inFrame = $false }
        $out.Add($line)
    }
    return ($out -join "`n")
}

# ── 1. 基準 ──────────────────────────────────────────────────────────────────
Write-Host '== reference: arrow <test>.ar (same run as gates_every_time) ==' -ForegroundColor Cyan
& (Join-Path $PSScriptRoot 'compile_arcs.ps1') -Set gate -Exe $Exe -Jobs $Jobs
if ($LASTEXITCODE -ne 0) { Write-Host 'compile_arcs failed' -ForegroundColor Red; exit 2 }
$ref = @{}
foreach ($r in (Invoke-GateSuite -Exe $Exe -Root $gateRoot -Jobs $Jobs)) { $ref[$r.Rel] = $r }

$normal = @($ref.Keys | Where-Object { [IO.Path]::GetFileNameWithoutExtension($_) -notmatch '_error$' } | Sort-Object)
if ($Only) { $normal = @($normal | Where-Object { $_ -match $Only }) }
if ($normal.Count -eq 0) { Write-Host 'no test matched' -ForegroundColor Red; exit 2 }

# ── 2. 外部言語を使うテストを分ける ──────────────────────────────────────────
Write-Host '== classify: language tags of every import reached (AR_DIAG_IMPORTS) ==' -ForegroundColor Cyan
$files = @($normal | ForEach-Object { Join-Path $gateRoot $_ })
$cls = Invoke-GateRun -Exe $Exe -Root $gateRoot -Files $files -WorkDir 'file' -TimeoutSec 120 -Jobs $Jobs -ExtraEnv @{ AR_CHECK_ONLY = '1'; AR_DIAG_IMPORTS = '1' }
$targets = New-Object System.Collections.Generic.List[string]
$python = New-Object System.Collections.Generic.List[string]
$foreign = [ordered]@{}
$clsErrors = @()
foreach ($c in $cls) {
    $diags = Read-GateDiag $c.DiagPath
    if ($c.TimedOut -or $c.Exit -ne 0 -or $null -eq $diags) { $clsErrors += "$($c.Rel): exit $($c.Exit) under AR_CHECK_ONLY"; continue }
    $tags = @($diags | Where-Object { $_.stage -eq 'import' } | ForEach-Object { $_.kind } | Sort-Object -Unique)
    $unknown = @($tags | Where-Object { ($ForeignTags -notcontains $_) -and ($ArrowTags -notcontains $_) })
    if ($unknown.Count -gt 0) { $clsErrors += "$($c.Rel): unknown import tag(s) $($unknown -join ', ') (add them to `$ForeignTags or `$ArrowTags)"; continue }
    $f = @($tags | Where-Object { $ForeignTags -contains $_ })
    # `=> py_list[int]` などは、`import[py]` が無くても CPython のオブジェクトを作る（1-3 で 2 件がこの形だった）。
    # ⚠ 見るのは入口の文だけ。import 先だけが使うテストを足すと対象に残るが、Python の無い環境で RUN が落ちるので分かる。
    if ([IO.File]::ReadAllText((Join-Path $gateRoot $c.Rel)) -match '\bpy_(list|dict|set)\b') { $f = @($f + 'py' | Sort-Object -Unique) }
    if ($f.Count -eq 0) { $targets.Add($c.Rel) }
    elseif (@($f | Where-Object { $PythonTags -notcontains $_ }).Count -eq 0) { $python.Add($c.Rel) }
    else { $foreign[$c.Rel] = $f }
}
if ($clsErrors.Count -gt 0) {
    foreach ($e in $clsErrors) { Write-Host "CLASSIFY  $e" -ForegroundColor Red }
    Write-Host 'STANDALONE-GATE: cannot classify the tests' -ForegroundColor Red
    exit 2
}
# ⚠ モックはビルドしないので、Python のテスト（プログラムの Python のモジュールを写す）は走らせない
if ($MockBuild) { $python.Clear() }
Write-Host ("normal tests: {0}, targets (no foreign language): {1}, Python only: {2}, other foreign: {3}" -f $normal.Count, $targets.Count, $python.Count, $foreign.Count)
if ($List) {
    foreach ($t in $targets) { Write-Host "TARGET   $t" }
    foreach ($t in $python) { Write-Host "PYTHON   $t" }
    foreach ($k in $foreign.Keys) { Write-Host ("FOREIGN  {0}  [{1}]" -f $k, ($foreign[$k] -join ',')) }
    exit 0
}

# 基準が落ちているテストは比べられない（先に gates_every_time を直す）
$refBad = @(@($targets) + @($python) | Where-Object { -not (Test-GateResult $ref[$_]).Pass })
if ($refBad.Count -gt 0) {
    foreach ($t in $refBad) { Write-Host "REF-FAILED  $t" -ForegroundColor Red }
    Write-Host 'STANDALONE-GATE: the reference run fails (fix gates_every_time first)' -ForegroundColor Red
    exit 2
}

# ── 3. 作業フォルダ ──────────────────────────────────────────────────────────
$base = Join-Path ([IO.Path]::GetTempPath()) ("arrow_standalone_gate\{0}-g{1}{2}" -f (Get-GateExeHash $Exe), $Goal, $(if ($MockBuild) { '-mock' } else { '' }))
foreach ($a in (Split-Path -Parent $base | ForEach-Object { $p = $_; while ($p) { $p; $p = Split-Path -Parent $p } })) {
    if (Test-Path (Join-Path $a 'ar_config.json')) { Write-Host "an ancestor of the work folder has ar_config.json: $a" -ForegroundColor Red; exit 2 }
}
if (Test-Path $base) { Remove-Item -LiteralPath $base -Recurse -Force }
$srcRoot = Join-Path $base 'src'
$srcGate = Join-Path $srcRoot 'gate'
foreach ($d in @('out', 'log', 'data', 'res', 'tmp')) { $null = New-Item -ItemType Directory -Force (Join-Path $base $d) }
# ⚠ ストレージ センサーは一時フォルダの中の空のフォルダを消す（下の `Stop-SgIfGone`）。使うまで空の 3 つには、印のファイルを置いておく
foreach ($d in @('data', 'res', 'tmp')) { [IO.File]::WriteAllText((Join-Path $base "$d\keep"), '') }
$null = & robocopy $gateRoot $srcGate /E /NFL /NDL /NJH /NJS /NP /XF '_tmp_*' 'ar_*.dll' 'ar_*.syms' 'ar_*_shim.*'
if ($LASTEXITCODE -ge 8) { Write-Host "robocopy failed ($LASTEXITCODE)" -ForegroundColor Red; exit 2 }
if (-not $MockBuild) { Copy-Item (Join-Path $repo 'ar_config.json') (Join-Path $srcRoot 'ar_config.json') }

# 番号はテストの並び（Python のテスト・ほかの外部言語のテストの順に targets の後ろ）
$all = @($targets) + @($python) + @($foreign.Keys)
$isPython = @{}; foreach ($k in $python) { $isPython[$k] = $true }
$entries = @{}
for ($i = 0; $i -lt $all.Count; $i++) {
    $rel = $all[$i]
    $entries[$rel] = [pscustomobject]@{
        Rel = $rel; N = ('{0:D4}' -f ($i + 1)); Stem = [IO.Path]::GetFileNameWithoutExtension($rel)
        Src = (Join-Path $srcGate $rel); Out = (Join-Path $base ('out\{0:D4}' -f ($i + 1)))
        Status = ''; Reasons = @(); IsPython = $isPython.ContainsKey($rel); Runs = @()
    }
}

# ── ビルド ───────────────────────────────────────────────────────────────────
$buildFlag = if ($Goal -eq 1) { '--standalone' } else { '--standalone-exe' }
function New-SgBuildItem($e) {
    $null = New-Item -ItemType Directory -Force $e.Out
    return [pscustomobject]@{ E = $e; Exe = $Exe; ArgText = ('{0} "{1}" -o "{2}"' -f $buildFlag, $e.Src, $e.Out)
        # テストの `# env:`（`AR_CHECK_ASSUME`）は、型検査をするビルドのときに効く
        WorkDir = (Split-Path -Parent $e.Src); Env = $null; ExtraEnv = (Get-GateTestEnv $e.Src)
        Out = (Join-Path $base "log\$($e.N).build.out"); Err = (Join-Path $base "log\$($e.N).build.err") }
}
$sw = [Diagnostics.Stopwatch]::StartNew()
$buildAvailable = $true
$buildNote = ''
if ($MockBuild) {
    Write-Host '== build: MOCK (arrow.exe as <name>.exe; the copied .ar is the argument) ==' -ForegroundColor Yellow
    $bin = Join-Path $base 'bin'
    $null = New-Item -ItemType Directory -Force $bin
    Copy-Item -LiteralPath $(if ($MockExe) { (Resolve-Path $MockExe).Path } else { $Exe }) -Destination (Join-Path $bin 'arrow.exe')
    foreach ($rel in $targets) {
        $e = $entries[$rel]
        $null = New-Item -ItemType Directory -Force $e.Out
        if (-not [SgPe]::CreateHardLink((Join-Path $e.Out "$($e.Stem).exe"), (Join-Path $bin 'arrow.exe'), [IntPtr]::Zero)) { throw "CreateHardLink failed for $($e.Out)" }
    }
} else {
    Write-Host ("== build: arrow.exe {0} <test>.ar -o <dir> ==" -f $buildFlag) -ForegroundColor Cyan
    # 最初の 1 件で、ビルドのコマンドがあるかを見る（無い exe は `--standalone` を利用者の引数として読み、別のエラーで止まる）
    $probe = New-SgBuildItem $entries[$all[0]]
    Invoke-SgProcesses @($probe) 1 $BuildTimeoutSec
    if (-not (Test-Path (Join-Path $probe.E.Out "$($probe.E.Stem).exe"))) {
        $buildAvailable = $false
        $tail = ((Read-GateText $probe.Err) -split "`n" | Where-Object { $_ -match '\S' } | Select-Object -Last 2) -join ' | '
        $buildNote = "this exe cannot build '$buildFlag' (no $($probe.E.Stem).exe after building $($probe.E.Rel); exit $($probe.Exit): $(ConvertTo-GateOneLine $tail))"
        Write-Host $buildNote -ForegroundColor Yellow
    } else {
        $items = @($all | Select-Object -Skip 1 | ForEach-Object { New-SgBuildItem $entries[$_] })
        Invoke-SgProcesses $items $Jobs $BuildTimeoutSec
        $items = @($probe) + $items
        foreach ($it in $items) { $it.E | Add-Member -Force NoteProperty Build $it }
    }
}
$tBuild = $sw.Elapsed.TotalSeconds
# ⚠ 作業フォルダが途中で消されていないか。目標 2 は exe を約 10 GB 書くので、ドライブの空きが減ると、Windows のストレージ センサーが一時フォルダを
#   掃除する（写したソースが消えた・6-3。結果を書く前の空の `res` が消えたと見られる・6-7。どちらも、全部が落ちたように数えた）
function Stop-SgIfGone([string]$When, [string[]]$Paths) {
    $gone = @($Paths | Where-Object { -not (Test-Path -LiteralPath $_) })
    if ($gone.Count -eq 0) { return }
    Write-Host "something deleted parts of the work folder while the tests were $When ($($gone.Count) missing, e.g. $($gone[0])); free some disk space or split the run with -Only" -ForegroundColor Red
    exit 2
}
Stop-SgIfGone 'built' @(@('src', 'data', 'res', 'tmp') | ForEach-Object { Join-Path $base $_ })

# 外部言語のテスト: ビルドがエラーで止まること（D-1）
$d1Violations = @()
if ($buildAvailable -and -not $MockBuild) {
    foreach ($rel in $foreign.Keys) {
        $b = $entries[$rel].Build
        # Python だけのテストは $python（D-5 で動かす）。ここはほかの外部言語（C / C++・C#・JS・Rust）
        if ((-not $b.TimedOut) -and $b.Exit -eq 0) { $d1Violations += $rel }
    }
}

# ── 4. 写したソースを消す（モックは写しを走らせるので残す）──────────────────────
# ⚠ 書いたばかりのファイルを、ほかのプロセスが少しの間つかんでいることがある（2026-12-26 に 1 回・後で見ると放していた）。10 秒まで待つ
for ($try = 1; -not $MockBuild -and (Test-Path -LiteralPath $srcRoot); $try++) {
    try { Remove-Item -LiteralPath $srcRoot -Recurse -Force -ErrorAction Stop }
    catch { if ($try -ge 20) { throw }; Start-Sleep -Milliseconds 500 }
}

# ── 5. 出力のフォルダを確かめる ──────────────────────────────────────────────
$sys32 = Join-Path $env:SystemRoot 'System32'
$peCache = @{}
function Test-SgDeps([string]$Dir) {
    $reasons = @()
    $fileNames = @{}
    $images = @()
    foreach ($f in (Get-ChildItem -LiteralPath $Dir -Recurse -File)) {
        $fileNames[$f.Name.ToLowerInvariant()] = $true
        $key = '{0}|{1}|{2}' -f $f.Name, $f.Length, $f.LastWriteTimeUtc.Ticks
        if (-not $peCache.ContainsKey($key)) {
            try { $peCache[$key] = @([SgPe]::Scan([IO.File]::ReadAllBytes($f.FullName))) }
            catch { $peCache[$key] = $null }
        }
        if ($null -eq $peCache[$key]) { $reasons += "cannot read the PE headers of $($f.Name)"; continue }
        foreach ($img in $peCache[$key]) { $images += [pscustomobject]@{ File = $f.Name; Img = $img } }
    }
    $exports = @{}
    foreach ($x in $images) { if ($x.Img.ExportName) { $exports[$x.Img.ExportName.ToLowerInvariant()] = $true } }
    foreach ($x in $images) {
        foreach ($imp in $x.Img.Imports) {
            $n = $imp.ToLowerInvariant()
            $where = if ($x.Img.Offset -eq 0) { $x.File } else { "$($x.File)@0x$('{0:X}' -f $x.Img.Offset)" }
            if ($n -match $DenyDll) { $reasons += "$where imports $imp (Python / VC++ redistributable)"; continue }
            if ($fileNames.ContainsKey($n) -or $exports.ContainsKey($n)) { continue }
            if ($n -match '^(api-ms-win-|ext-ms-)') { continue }
            if (Test-Path -LiteralPath (Join-Path $sys32 $imp)) { continue }
            $reasons += "$where imports $imp, which is neither in the folder nor in System32"
        }
    }
    return @($reasons | Sort-Object -Unique)
}

# 元のソースの文字列を探す（6-6）。短い行は、プログラムの文字列リテラルや名前にも同じものがありうるので見ない
$MinComment = 12
$MinCode = 24
$needleCache = @{}
function Get-SgNeedles([string]$Path) {
    if (-not $needleCache.ContainsKey($Path)) {
        $list = New-Object System.Collections.Generic.List[string]
        $inString = $false
        foreach ($raw in ([IO.File]::ReadAllText($Path) -split "`n")) {
            $quotes = [regex]::Matches($raw, '"{3}|\x27{3}').Count
            $was = $inString
            if ($quotes % 2 -eq 1) { $inString = -not $inString }
            # 複数行の文字列の中（プログラムの値なので残る）と、文字列だけの行は見ない
            if ($was -or $quotes -gt 0) { continue }
            $t = $raw.Trim()
            if ($t.StartsWith('#')) { if ($t.Length -ge $MinComment) { $list.Add($t) } }
            elseif ($t.Length -ge $MinCode -and $t.Contains(' ') -and $t -notmatch '^[a-zA-Z]?["'']') { $list.Add($t) }
        }
        $needleCache[$Path] = @($list | Select-Object -Unique)
    }
    return $needleCache[$Path]
}
function Test-SgSource($e) {
    # 表示の `modules` から後ろ（目標 2 は表示そのまま）が、元のファイルの共通の祖先からの相対パス。入口の相対パスと `$e.Rel` の差が、gate/ から
    # 祖先までのパス
    $mods = @(); $entryRel = $null
    foreach ($line in ((ConvertTo-SgText (Read-GateText $e.Build.Out)) -split "`n")) {
        if ($line -match '^(Compiled|Entry   ) : (?:.*?\\out\\\d{4}\\modules\\)?(.+?)\.arc?(?: \(\d+ function\(s\)\))?$') {
            if ($Matches[1] -eq 'Entry   ') { $entryRel = $Matches[2] + '.ar' } else { $mods += $Matches[2] + '.ar' }
        }
    }
    if (-not $entryRel -or $mods.Count -eq 0 -or -not $e.Rel.EndsWith($entryRel)) { return @("cannot read the modules of the build output ($entryRel)") }
    $prefix = $e.Rel.Substring(0, $e.Rel.Length - $entryRel.Length)
    $needles = @()
    foreach ($m in $mods) {
        $p = Join-Path $gateRoot ($prefix + $m)
        # 付属の標準ライブラリは、入口のフォルダの `std_lib` として並ぶが、ソースは arrow の隣（リポジトリの直下）にある
        if (-not (Test-Path -LiteralPath $p) -and $m -match '(?:^|\\)(std_lib\\.+)$') { $p = Join-Path $repo $Matches[1] }
        if (-not (Test-Path -LiteralPath $p)) { return @("the source of $m is neither in gate/ nor in std_lib/") }
        $needles += @(Get-SgNeedles $p)
    }
    $needles = @($needles | Select-Object -Unique)
    if ($needles.Count -eq 0) { return @() }
    $bytes = [byte[][]]@($needles | ForEach-Object { , [Text.Encoding]::UTF8.GetBytes($_) })
    $places = @()
    if ($Goal -eq 1) {
        $dir = Join-Path $e.Out 'modules'
        foreach ($f in (Get-ChildItem -LiteralPath $dir -Recurse -File)) {
            $b = [IO.File]::ReadAllBytes($f.FullName)
            $places += [pscustomobject]@{ Name = $f.Name; Bytes = $b; From = 0; To = $b.Length }
        }
    } else {
        $b = [IO.File]::ReadAllBytes((Join-Path $e.Out "$($e.Stem).exe"))
        # 束の位置（`src/bundle.rs`）: exe の末尾の 16 バイトが、束の長さ 8・印 `ARBUNDLE`
        $end = $b.Length - 16
        if ($end -lt 0 -or [Text.Encoding]::ASCII.GetString($b, $end + 8, 8) -cne 'ARBUNDLE') { return @('the exe has no bundle') }
        $from = $end - [BitConverter]::ToUInt64($b, $end)
        $places += [pscustomobject]@{ Name = 'the linked code'; Bytes = $b; From = 0; To = $from }
        # 束の項目（`pack`: 印 4・版 4・数 4、項目ごとに名前の長さ 4・名前・中身の長さ 8・中身）
        $at = $from + 12
        for ($i = [BitConverter]::ToUInt32($b, $from + 8); $i -gt 0; $i--) {
            $len = [BitConverter]::ToUInt32($b, $at)
            $name = [Text.Encoding]::UTF8.GetString($b, $at + 4, $len)
            $at += 4 + $len
            $size = [BitConverter]::ToUInt64($b, $at)
            $places += [pscustomobject]@{ Name = $name; Bytes = $b; From = $at + 8; To = $at + 8 + $size }
            $at += 8 + $size
        }
    }
    # 写して配る Python のモジュール（3-5）は見ない
    $places = @($places | Where-Object { $_.Name -match '\.arc$|^program\.image$|^the linked code$' })
    $arcs = @($places | Where-Object { $_.Name -match '\.arc$' }).Count
    $wantArcs = if ($Goal -eq 1) { $mods.Count } else { 0 }
    $others = if ($Goal -eq 1) { 1 } else { 2 }
    if ($arcs -ne $wantArcs -or $places.Count -ne $arcs + $others) {
        return @("the program has $arcs .arc file(s) and $($places.Count - $arcs) other part(s) for $($mods.Count) module(s); expected $wantArcs and $others")
    }
    $r = @()
    foreach ($p in $places) {
        $hit = @([SgText]::Find($p.Bytes, $p.From, $p.To, $bytes))
        if ($hit.Count -gt 0 -and $p.Name -eq 'the linked code') {
            # 実行時の静的ライブラリが自分で持つ文（`src/built_in_stab/builtins.ars` の宣言など）は、テストのソースではない
            $lib = [IO.File]::ReadAllBytes((Join-Path (Split-Path -Parent $Exe) 'arrow_standalone_rt.lib'))
            $own = @([SgText]::Find($lib, 0, $lib.Length, $bytes))
            $hit = @($hit | Where-Object { $own -notcontains $_ })
        }
        if ($hit.Count -gt 0) { $r += "$($p.Name) holds $($hit.Count) of $($needles.Count) source line(s), e.g. $($needles[$hit[0]])" }
    }
    return $r
}

$forbiddenExt = @('.ar', '.py', '.pyi', '.pyd')
# Python のテストは、プログラムの Python のモジュールと、それを探す設定（`python.search_paths` だけ）を写す（3-5）
$forbiddenExtPython = @('.ar')
$runnable = New-Object System.Collections.Generic.List[object]
foreach ($rel in (@($targets) + @($python))) {
    $e = $entries[$rel]
    if (-not $buildAvailable) { $e.Status = 'NOT-BUILT'; $e.Reasons = @($buildNote); continue }
    if (-not $MockBuild) {
        $b = $e.Build
        $exeOut = Join-Path $e.Out "$($e.Stem).exe"
        if ($b.TimedOut -or $b.Exit -ne 0 -or -not (Test-Path $exeOut)) {
            $tail = ((Read-GateText $b.Err) -split "`n" | Where-Object { $_ -match '\S' } | Select-Object -Last 3) -join ' | '
            $e.Status = 'BUILD-FAILED'; $e.Reasons = @("exit $($b.Exit)$(if ($b.TimedOut) { ' (timed out)' }): $(ConvertTo-GateOneLine $tail)")
            continue
        }
    }
    $fr = @()
    $outFiles = @(Get-ChildItem -LiteralPath $e.Out -Recurse -File)
    $deny = if ($e.IsPython) { $forbiddenExtPython } else { $forbiddenExt }
    foreach ($f in $outFiles) {
        if ($deny -contains $f.Extension.ToLowerInvariant()) { $fr += "the folder has $($f.Name)" }
        if ($f.Name -ieq 'arrow.exe') { $fr += 'the folder has arrow.exe' }
        if ($f.Name -ieq 'ar_config.json') {
            $keys = @(((Get-Content -Raw -LiteralPath $f.FullName) | ConvertFrom-Json).PSObject.Properties.Name)
            if (-not $e.IsPython -or ($keys -join ',') -ne 'python') { $fr += "the folder has $($f.Name) with [$($keys -join ',')] (only Python's search_paths may be written)" }
        }
    }
    if ($Goal -eq 2 -and ($outFiles.Count -ne 1)) { $fr += "goal 2 needs exactly one file ($($e.Stem).exe); the folder has $($outFiles.Count)" }
    $e.Reasons += @($fr | ForEach-Object { "FILES: $_" })
    $e.Reasons += @(Test-SgDeps $e.Out | ForEach-Object { "DEPS: $_" })
    if (-not $MockBuild) { $e.Reasons += @(Test-SgSource $e | ForEach-Object { "SOURCE: $_" }) }
    $runnable.Add($e)
}

# ── 6. 走らせる ──────────────────────────────────────────────────────────────
# データの写し: テストのディレクトリごとに 1 つ（基準と同じく、同じディレクトリのテストは同じ作業ディレクトリを共有する）
$dataDirs = @{}
$dataN = 0
foreach ($e in $runnable) {
    $srcDir = Split-Path -Parent (Join-Path $gateRoot $e.Rel)
    if (-not $dataDirs.ContainsKey($srcDir)) {
        $dataN++
        $dd = Join-Path $base ("data\{0:D3}" -f $dataN)
        $null = New-Item -ItemType Directory -Force $dd
        foreach ($f in (Get-ChildItem -LiteralPath $srcDir -File)) {
            # ⚠ Python のモジュールと設定も写さない（プログラムはビルドしたフォルダのものを使う・3-5）
            if (@('.ar', '.arc', '.ars', '.py', '.pyi', '.pyd') -contains $f.Extension.ToLowerInvariant()) { continue }
            if ($f.Name -ieq 'ar_config.json') { continue }
            if ($f.Name.StartsWith('_tmp_')) { continue }
            Copy-Item -LiteralPath $f.FullName -Destination $dd
        }
        $dataDirs[$srcDir] = $dd
    }
    $dd = $dataDirs[$srcDir]
    # テストが名前で開く `.ar`（自分のソースを読むテスト）だけは写す
    foreach ($m in [regex]::Matches([IO.File]::ReadAllText((Join-Path $gateRoot $e.Rel)), '"([A-Za-z0-9_]+\.ar)"')) {
        $p = Join-Path $srcDir $m.Groups[1].Value
        if ((Test-Path -LiteralPath $p) -and -not (Test-Path -LiteralPath (Join-Path $dd $m.Groups[1].Value))) { Copy-Item -LiteralPath $p -Destination $dd }
    }
    $e | Add-Member -Force NoteProperty Data $dd
}

# 一時フォルダは走らせるごとに別の空のフォルダ（終わった後に何も残っていないかを見る・4-3）
function New-SgRunEnv([string]$tmp, [bool]$noPy) {
    if ($LooseEnv) { return $null }
    $null = New-Item -ItemType Directory -Force $tmp
    $h = @{ SystemRoot = $env:SystemRoot; windir = $env:SystemRoot; SystemDrive = $env:SystemDrive
            AR_VM_RUNS = '1'; TEMP = $tmp; TMP = $tmp; PATH = (@($ExtraPath) + @($sys32, $env:SystemRoot)) -join ';' }
    # Python の無い機械の代わり: 登録された Python を見ない（`import_fs::registered_python_dir`）。PATH には元から無い
    if ($noPy) { $h['AR_PY_NO_REGISTRY'] = '1' }
    return $h
}
$runItems = @($runnable | ForEach-Object {
    $argText = if ($MockBuild) { '"' + $_.Src + '"' } elseif ([IO.File]::ReadAllText((Join-Path $gateRoot $_.Rel)).Contains('no-source')) { '--no-source' } else { '' }
    $tmp = Join-Path $base "tmp\$($_.N)"
    [pscustomobject]@{ E = $_; NoPy = $false; Exe = (Join-Path $_.Out "$($_.Stem).exe"); ArgText = $argText; WorkDir = $_.Data
        Env = (New-SgRunEnv $tmp $false); Tmp = $tmp
        Out = (Join-Path $base "res\$($_.N).out"); Err = (Join-Path $base "res\$($_.N).err") }
    # Python のテストは、Python の無い環境でも走らせ、何が足りないかを示すエラーになることを見る（D-5）
    if ($_.IsPython -and -not $LooseEnv) {
        $tmp = Join-Path $base "tmp\$($_.N).nopy"
        [pscustomobject]@{ E = $_; NoPy = $true; Exe = (Join-Path $_.Out "$($_.Stem).exe"); ArgText = $argText; WorkDir = $_.Data
            Env = (New-SgRunEnv $tmp $true); Tmp = $tmp
            Out = (Join-Path $base "res\$($_.N).nopy.out"); Err = (Join-Path $base "res\$($_.N).nopy.err") }
    }
})
$sw = [Diagnostics.Stopwatch]::StartNew()
if ($runItems.Count -gt 0) {
    Write-Host ("== run: {0} test(s){1} ==" -f $runItems.Count, $(if ($LooseEnv) { ' (LooseEnv: the environment is not narrowed)' } else { '' })) -ForegroundColor Cyan
    # ⚠ 同じテストの 2 回（Python のある環境と無い環境）は同じ作業ディレクトリを使うので、同時に走らせない（テストが書くファイルを
    #   互いに壊し、`built_in.ar` がときどき落ちた・6-3）
    foreach ($batch in @(@($runItems | Where-Object { -not $_.NoPy }), @($runItems | Where-Object { $_.NoPy }))) {
        if ($batch.Count -gt 0) { Invoke-SgProcesses $batch $Jobs $TimeoutSec }
    }
}
$tRun = $sw.Elapsed.TotalSeconds
Stop-SgIfGone 'run' @($runItems | ForEach-Object { $_.Exe; $_.WorkDir; $_.Tmp; $_.Out; $_.Err } | Where-Object { $_ })

# ── 7. 比べる ────────────────────────────────────────────────────────────────
foreach ($it in $runItems) {
    $e = $it.E; $r = $ref[$e.Rel]
    $rr = @()
    # 一時フォルダに残したもの（`.arc` の機械語はメモリから読むので、ファイルを書かない・4-3）
    if ($it.Tmp -and (Test-Path -LiteralPath $it.Tmp)) {
        $left = @(Get-ChildItem -LiteralPath $it.Tmp -Recurse -Force | ForEach-Object { $_.FullName.Substring($it.Tmp.Length + 1) })
        if ($left.Count -gt 0) { $rr += "TEMP: left $($left.Count) item(s) in the temporary folder$(if ($it.NoPy) { ' (without Python)' }): $(($left | Select-Object -First 3) -join ', ')" }
    }
    if ($it.NoPy) {
        # exit が 0 でなく（落ちて止まるのは不合格: 0xC0000000 より上は負の数）、出力に足りない Python の版が出ること
        $all2 = (Read-GateText $it.Out) + "`n" + (Read-GateText $it.Err)
        if ($it.TimedOut) { $rr += 'NOPY: timed out' }
        elseif ($it.Exit -eq 0) { $rr += 'NOPY: exit 0 without Python' }
        elseif ($it.Exit -lt 0) { $rr += ('NOPY: crashed (0x{0:X8})' -f $it.Exit) }
        elseif ($it.Exit -eq 101) { $rr += 'NOPY: panicked (exit 101)' }
        if (-not $it.TimedOut -and $all2 -notmatch 'Python \d+\.\d+ was not found') {
            $first = ((Read-GateText $it.Err) -split "`n" | Where-Object { $_ -match '\S' } | Select-Object -First 1)
            $rr += "NOPY: the output does not say that Python is missing (got: $(ConvertTo-GateOneLine $first))"
        }
        $e.Reasons += $rr
        continue
    }
    $e.Runs = @([regex]::Matches((ConvertTo-SgText (Read-GateText $it.Err)), $RunLine) |
        ForEach-Object { $g = $_.Groups; [pscustomobject]@{ Kind = $g[1].Value; Stage = $g[2].Value; Text = "$($g[1].Value) $($g[2].Value) $($g[3].Value) $($g[4].Value)" } })
    if ($it.TimedOut) { $rr += 'RUN: timed out' }
    else {
        if ($it.Exit -ne $r.Exit) { $rr += ('RUN: exit {0} (0x{1:X8}), expected {2}' -f $it.Exit, $it.Exit, $r.Exit) }
        $gotOut = ConvertTo-SgText (Read-GateText $it.Out); $refOut = ConvertTo-SgText (Read-GateText $r.OutPath)
        if ($gotOut -ne $refOut) { $rr += 'RUN: stdout differs' }
        $gotErr = Get-SgStderr (Read-GateText $it.Err); $refErr = Get-SgStderr (Read-GateText $r.ErrPath)
        if (-not $MockBuild) {
            $refErr = Remove-SgSourceLines $refErr
            $built = @((Get-SgStderr (Read-GateText $e.Build.Err)) -split "`n" | Where-Object { $_ -match '\S' })
            if ($built.Count -gt 0) { $refErr = @($refErr -split "`n" | Where-Object { $built -cnotcontains $_ }) -join "`n" }
        }
        if ($gotErr.TrimEnd("`n") -ne $refErr.TrimEnd("`n")) {
            $first = ($gotErr -split "`n" | Where-Object { $_ -match '\S' } | Select-Object -First 1)
            $rr += "RUN: stderr differs (got: $(ConvertTo-GateOneLine $first))"
        }
    }
    $e.Reasons += $rr
}
foreach ($e in $runnable) {
    if ($e.Reasons.Count -eq 0) { $e.Status = 'PASS'; continue }
    $kinds = @($e.Reasons | ForEach-Object { ($_ -split ':')[0] } | Sort-Object -Unique)
    $e.Status = ($kinds -join '+')
}

# ── 報告 ─────────────────────────────────────────────────────────────────────
$reportDir = Join-Path $repo 'target\standalone_gate'
$null = New-Item -ItemType Directory -Force $reportDir
$report = Join-Path $reportDir ("report_g{0}{1}.txt" -f $Goal, $(if ($MockBuild) { '_mock' } else { '' }))
$lines = New-Object System.Collections.Generic.List[string]
foreach ($rel in (@($targets) + @($python))) {
    $e = $entries[$rel]
    $lines.Add(("{0,-14} {1}{2}" -f $e.Status, $rel, $(if ($e.IsPython) { '  [py]' } else { '' })))
    foreach ($x in $e.Reasons) { $lines.Add("    $x") }
    foreach ($x in $e.Runs) { $lines.Add("    $($x.Text)") }
}
foreach ($rel in $foreign.Keys) {
    $st = if ($d1Violations -contains $rel) { 'D1-VIOLATION' } elseif ($buildAvailable -and -not $MockBuild) { 'FOREIGN-OK' } else { 'FOREIGN' }
    $lines.Add(("{0,-14} {1}  [{2}]" -f $st, $rel, ($foreign[$rel] -join ',')))
}
[IO.File]::WriteAllLines($report, $lines, (New-Object Text.UTF8Encoding($true)))

$byStatus = $targets | ForEach-Object { $entries[$_].Status } | Group-Object | Sort-Object Count -Descending
$byStatusPy = $python | ForEach-Object { $entries[$_].Status } | Group-Object | Sort-Object Count -Descending
$shown = 0
foreach ($rel in (@($targets) + @($python))) {
    $e = $entries[$rel]
    if ($e.Status -eq 'PASS' -or $e.Status -eq 'NOT-BUILT') { continue }
    if ($shown -ge 20) { break }
    Write-Host ("{0,-14} {1}" -f $e.Status, $rel) -ForegroundColor Red
    foreach ($x in ($e.Reasons | Select-Object -First 4)) { Write-Host "    $x" }
    $shown++
}
foreach ($rel in $d1Violations) { Write-Host "D1-VIOLATION   $rel  (a foreign-language test was built; D-1 says the build must stop with an error)" -ForegroundColor Red }
Write-Host ''
Write-Host ("  breakdown: {0}" -f (($byStatus | ForEach-Object { "$($_.Name) $($_.Count)" }) -join ', ')) -ForegroundColor DarkGray
if ($python.Count -gt 0) { Write-Host ("  breakdown (Python): {0}" -f (($byStatusPy | ForEach-Object { "$($_.Name) $($_.Count)" }) -join ', ')) -ForegroundColor DarkGray }
Write-Host ("  other foreign-language tests (must not build): {0}; build {1:N1} s, run {2:N1} s; report: {3}" -f $foreign.Count, $tBuild, $tRun, $report) -ForegroundColor DarkGray
if (-not $Keep) { Remove-Item -LiteralPath $base -Recurse -Force -ErrorAction SilentlyContinue } else { Write-Host "  work folder kept: $base" -ForegroundColor DarkGray }

# VM を使ったプログラムと、起動時にソースを処理したプログラム（モックは arrow.exe なので数えない）
$vmRun = @($runnable | Where-Object { @($_.Runs | Where-Object { $_.Kind -eq 'VM-RUN' }).Count -gt 0 })
$frontRun = @($runnable | Where-Object { @($_.Runs | Where-Object { $_.Kind -eq 'FRONT-RUN' -and $_.Stage -eq 'start' }).Count -gt 0 })
$frontAsked = @($runnable | Where-Object { $frontRun -notcontains $_ -and @($_.Runs | Where-Object { $_.Kind -eq 'FRONT-RUN' }).Count -gt 0 })
if (-not $MockBuild -and -not $LooseEnv) {
    foreach ($k in @(@{ Kind = 'VM-RUN'; Programs = $vmRun; Max = $MaxVm }, @{ Kind = 'FRONT-RUN'; Programs = $frontRun; Max = $MaxFront })) {
        foreach ($e in ($k.Programs | Select-Object -First 20)) {
            Write-Host ("{0,-14} {1}" -f $k.Kind, $e.Rel) -ForegroundColor $(if ($k.Max -ge 0 -and $k.Programs.Count -gt $k.Max) { 'Red' } else { 'Yellow' })
            foreach ($x in ($e.Runs | Where-Object { $_.Kind -eq $k.Kind } | Select-Object -First 3)) { Write-Host "    $($x.Text)" }
        }
    }
    Write-Host ("  VM: {0} of {1} program(s) ran it" -f $vmRun.Count, $runnable.Count)
    Write-Host ("  FRONT: {0} of {1} program(s) parsed / expanded / type-checked source at start-up; {2} more only when the program asked (parse_ar)" -f $frontRun.Count, $runnable.Count, $frontAsked.Count)
}

$pass = @($targets | Where-Object { $entries[$_].Status -eq 'PASS' }).Count
$passPy = @($python | Where-Object { $entries[$_].Status -eq 'PASS' }).Count
$label = if ($MockBuild) { 'STANDALONE-GATE (goal {0}, MOCK — not a result)' -f $Goal } else { 'STANDALONE-GATE (goal {0})' -f $Goal }
$color = if ($pass -eq $targets.Count -and $passPy -eq $python.Count) { 'Green' } else { 'Yellow' }
$pyText = if ($MockBuild) { '' } else { '; Python: {0} / {1} passed (with Python, and the missing Python reported without it)' -f $passPy, $python.Count }
Write-Host ("{0}: {1} / {2} passed{3}" -f $label, $pass, $targets.Count, $pyText) -ForegroundColor $color
if ($d1Violations.Count -gt 0) { exit 1 }
if ($Min -ge 0 -and $pass -lt $Min) { Write-Host "fewer than -Min $Min" -ForegroundColor Red; exit 1 }
if (-not $MockBuild -and -not $LooseEnv -and $MaxVm -ge 0 -and $vmRun.Count -gt $MaxVm) { Write-Host "more than -MaxVm $MaxVm program(s) ran the VM" -ForegroundColor Red; exit 1 }
if (-not $MockBuild -and -not $LooseEnv -and $MaxFront -ge 0 -and $frontRun.Count -gt $MaxFront) { Write-Host "more than -MaxFront $MaxFront program(s) processed source at start-up" -ForegroundColor Red; exit 1 }
if ($MinPython -ge 0 -and $passPy -lt $MinPython) { Write-Host "fewer than -MinPython $MinPython" -ForegroundColor Red; exit 1 }
exit 0
