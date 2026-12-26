// linux_start.c — 1 つの実行ファイル（`arrow --standalone-exe --target linux-*`）の始まり（full_compile_plan.md 8-3）。
//
// ふつうは OS の開発用パッケージ（glibc の `Scrt1.o`・`crti.o`、gcc の `crtbeginS.o`）が受け持つ所。別の OS の上でも作れるように、clang だけで
// 作れる形で書く。`target_parts.py` が CPU ごとにコンパイルして、相手の部品の `lib/start.o` に置く。
//
// ⚠ 初期化の関数（`.init_array`）は、glibc 2.34 から `__libc_start_main` が exe の動的な情報を見て呼ぶ（渡す `init` は NULL）。それより前の
//   glibc は呼ばないが、`__libc_start_main@GLIBC_2.34` が無いので、OS のローダーが版の名前を出して止める。
// ⚠ 部品は 64 bit のリトルエンディアンの 3 つの CPU だけ。足すときは `_start` の番地の渡し方（スタックの先頭と、終わりに呼ぶ関数）を書く。

extern int main(int, char **, char **);
extern int __libc_start_main(int (*main)(int, char **, char **), int argc, char **argv, void (*init)(void), void (*fini)(void),
                             void (*rtld_fini)(void), void *stack_end);

// 共有ライブラリや exe を見分ける印。`__cxa_atexit` と `__cxa_thread_atexit_impl`（Rust のスレッドごとの変数の後始末）に渡される。
__attribute__((visibility("hidden"))) void *__dso_handle = &__dso_handle;

// `stack` は OS が渡したスタックの先頭（引数の数・引数・NULL・環境変数…）、`rtld_fini` は終わりに呼ぶローダーの関数。
__attribute__((noreturn, used, visibility("hidden"))) void arrow_start(long *stack, void (*rtld_fini)(void)) {
    __libc_start_main(main, (int)stack[0], (char **)(stack + 1), 0, 0, rtld_fini, stack);
    __builtin_trap();
}

// `.cfi_undefined`: スタックをたどる処理（パニックの表示など）が、ここで終わりと分かるように、戻り先が無いことを書く。
#if defined(__x86_64__)
__asm__(".text\n.globl _start\n.type _start,@function\n_start:\n.cfi_startproc\n.cfi_undefined rip\n"
        "xorl %ebp, %ebp\nmovq %rsp, %rdi\nmovq %rdx, %rsi\nandq $-16, %rsp\ncall arrow_start\n.cfi_endproc\n.size _start, .-_start\n");
#elif defined(__aarch64__)
__asm__(".text\n.globl _start\n.type _start,@function\n_start:\n.cfi_startproc\n.cfi_undefined x30\n"
        "mov x29, #0\nmov x30, #0\nmov x1, x0\nmov x0, sp\nbl arrow_start\n.cfi_endproc\n.size _start, .-_start\n");
#elif defined(__riscv) && __riscv_xlen == 64
__asm__(".text\n.globl _start\n.type _start,@function\n_start:\n.cfi_startproc\n.cfi_undefined ra\n"
        ".option push\n.option norelax\nlla gp, __global_pointer$\n.option pop\n"
        "mv a1, a0\nmv a0, sp\nandi sp, sp, -16\ncall arrow_start\n.cfi_endproc\n.size _start, .-_start\n");
#else
#error "linux_start.c: this CPU is not written yet"
#endif
