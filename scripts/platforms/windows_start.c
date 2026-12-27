// windows_start.c — 1 つの実行ファイル（`arrow --standalone-exe --target windows-*`）の始まり（full_compile_plan.md 8-6）。
//
// ふつうは VC++ の静的ライブラリ（libcmt）が受け持つ所。VC++ も Windows SDK も無い機械で作れるように、clang だけで作れる形で書く。
// `windows_parts.py` が CPU ごとにコンパイルして、相手の部品の `lib/start.o` に置く。ヘッダは読まない。C ランタイムは OS のもの（UCRT）。
//
// ⚠ C++ の動的なスレッドごとの変数（`.CRT$XD*`）と `/GS` の印は扱わない。静的ライブラリの C のコードは、それらを使わない指定でコンパイルする
//   （`cross_build.py` の `Windows.env`）。

typedef void (*Init)(void);
typedef int (*InitE)(void);

extern int main(void);
extern void _set_app_type(int kind);
extern int _initterm_e(InitE *first, InitE *last);
extern void _initterm(Init *first, Init *last);
extern __declspec(noreturn) void exit(int code);

// 起動のときに呼ぶ関数の表。リンカーが節の名前の順に並べるので、両端の印（A と Z）の間に、ほかのオブジェクトのものが入る。
#pragma section(".CRT$XIA", long, read)
#pragma section(".CRT$XIZ", long, read)
#pragma section(".CRT$XCA", long, read)
#pragma section(".CRT$XCZ", long, read)
__declspec(allocate(".CRT$XIA")) InitE first_c_init[] = {0};
__declspec(allocate(".CRT$XIZ")) InitE last_c_init[] = {0};
__declspec(allocate(".CRT$XCA")) Init first_cpp_init[] = {0};
__declspec(allocate(".CRT$XCZ")) Init last_cpp_init[] = {0};

// スレッドごとの変数の表。OS が exe の `_tls_used` を見て、スレッドごとに `.tls` の節の写しを作り、`.CRT$XL*` の関数を呼ぶ。
#pragma section(".tls", long, read, write)
#pragma section(".tls$ZZZ", long, read, write)
#pragma section(".CRT$XLA", long, read)
#pragma section(".CRT$XLZ", long, read)
__declspec(allocate(".tls")) char tls_start = 0;
__declspec(allocate(".tls$ZZZ")) char tls_end = 0;
__declspec(allocate(".CRT$XLA")) Init first_tls_call = 0;
__declspec(allocate(".CRT$XLZ")) Init last_tls_call = 0;
unsigned _tls_index = 0;

// IMAGE_TLS_DIRECTORY64。揃えの大きさ（`flags`）はリンカーが書く
const struct {
    void *start, *end;
    unsigned *index;
    Init *calls;
    unsigned zero_fill, flags;
} _tls_used = {&tls_start, &tls_end, &_tls_index, &first_tls_call + 1, 0, 0};

// リンカーが決める始まりの名前（`/SUBSYSTEM:CONSOLE`）。引数は、Rust の標準ライブラリが OS から読む。
__declspec(noreturn) void mainCRTStartup(void) {
    _set_app_type(1); // コンソールのプログラム（C ランタイムのエラーを標準エラーに出す）
    int failed = _initterm_e(first_c_init, last_c_init);
    if (failed) exit(failed);
    _initterm(first_cpp_init, last_cpp_init);
    exit(main());
}
