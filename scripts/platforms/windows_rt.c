// windows_rt.c — Windows の DLL に無く、コンパイラやリンカーが静的なコードとして求める名前（full_compile_plan.md 8-6）。
//
// ふつうは VC++ の静的ライブラリ（libcmt・libvcruntime・msvcrt）にある。`windows_parts.py` がコンパイルして、相手の部品の
// `lib/windows.lib`（OS の DLL の名前の表）に一緒に入れる。1 つの exe にも、モジュールの DLL にもリンクされる。

// 浮動小数を使うことの印（中身は見ない）
int _fltused = 0x9875;

// C++ の型の情報（`type_info`）の、仮想関数の表。Rust のパニックの型が指す。例外の処理は型の名前だけを比べ、これを呼ばない
void *type_info_table[1] __asm__("??_7type_info@@6B@") = {0};

// C++ の `std::get_new_handler`: メモリが足りないときに呼ぶ関数（mimalloc が尋ねる）。登録する人がいないので、いつも無い
void *get_new_handler(void) __asm__("?get_new_handler@std@@YAP6AXXZXZ");
void *get_new_handler(void) { return 0; }

// UCRT が DLL として公開しているのは `_crt_atexit` のほう
extern int _crt_atexit(void (*f)(void));
int atexit(void (*f)(void)) { return _crt_atexit(f); }

// `__chkstk`: 大きい場所（4096 バイト以上）をスタックに取る関数の入口で呼ばれ、1 ページずつ触る。OS は、すぐ下の 1 ページを触られたときだけ
// スタックを広げるので、飛び越すと落ちる。普通の呼び出し規約ではなく、下に書いたレジスターのほかは変えてはいけない。
#if defined(__aarch64__)
// 入力: x15 = 大きさ / 16（変えない。戻った後に呼んだ側が sp から引く）。使ってよいのは x16・x17
__asm__(".text\n.globl __chkstk\n.p2align 2\n"
        ".def __chkstk\n.scl 2\n.type 32\n.endef\n"
        "__chkstk:\n"
        "lsl x16, x15, #4\n"
        "mov x17, sp\n"
        "1:\n"
        "cmp x16, #4096\n"
        "b.ls 2f\n"
        "sub x17, x17, #4096\n"
        "ldr xzr, [x17]\n"
        "sub x16, x16, #4096\n"
        "b 1b\n"
        "2:\n"
        "sub x17, x17, x16\n"
        "ldr xzr, [x17]\n"
        "ret\n");
#elif defined(__x86_64__)
// 入力: rax = 大きさ（変えない。戻った後に呼んだ側が rsp から引く）。どのレジスターも変えない
__asm__(".text\n.globl __chkstk\n.p2align 4\n"
        ".def __chkstk\n.scl 2\n.type 32\n.endef\n"
        "__chkstk:\n"
        "pushq %rcx\n"
        "pushq %rax\n"
        "leaq 24(%rsp), %rcx\n"
        "1:\n"
        "cmpq $4096, %rax\n"
        "jbe 2f\n"
        "subq $4096, %rcx\n"
        "testb $0, (%rcx)\n"
        "subq $4096, %rax\n"
        "jmp 1b\n"
        "2:\n"
        "subq %rax, %rcx\n"
        "testb $0, (%rcx)\n"
        "popq %rax\n"
        "popq %rcx\n"
        "ret\n");
// コンパイラが、使える命令の種類を尋ねる変数。0 は、どの x86-64 にもある命令だけ
int __isa_available = 0;
#else
#error "windows_rt.c: this CPU is not written yet"
#endif
