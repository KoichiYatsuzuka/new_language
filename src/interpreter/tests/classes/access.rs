// tests/classes/access.rs — private / protected のメンバーと、クラスの文脈を引き継ぐ関数のテスト。

use super::*;

// ── private / protected メソッド（フェーズ10 10-6）──────────────────────────
// ⚠ 以前はメソッド呼び出しだけアクセス指定を見ておらず、クラスの外から private メソッドを
//   呼べた。ここは**実行時の**検査を見る（`run` は型エラーを無視する・静的な検査は
//   `type_check_tests/access.rs`）。
// ⚠ 実行時に見るのは名前が文字列の `getattr` / `hasattr` / `setattr` だけ（`a.audit(5)` と書いた形は型検査のエラーで、
//   実行時は見ない・call_speed_plan.md 5-5）。⇒ 外からの形は `getattr` で、中からの形（文脈が要る）は書いたとおりに確かめる。

const ACCOUNT_RT: &str = concat!(
    "class Account:\n",
    "    mut balance: int\n",
    "    fn deposit(mut self, let n: int) -> None:\n",
    "        self.audit(n)\n",
    "        self.balance += n\n",
    "    static fn open() -> Account:\n",
    "        return Account(Account.start(), 0)\n",
    "    static fn peek(let a: Account) -> int:\n",
    "        return a.audit(0) + a.secret\n",
    "    private:\n",
    "    mut secret: int\n",
    "    fn audit(self, let n: int) -> int:\n",
    "        return n\n",
    "    static fn start() -> int:\n",
    "        return 7\n",
    "    gen items(self) -> int:\n",
    "        yield self.balance\n",
);

/// 最初のエラーを「クラス名: 中身」で返す。関数の中で出たエラーは例外として伝播する
/// （`run_err_msg` には `__raise__` しか返らない）ので、例外の中身を取り出す。
fn first_error(src: &str) -> String {
    match run_exc(src) {
        Err(e) => e,
        Ok(None) => String::new(),
        Ok(Some(raised)) => match &raised.exception {
            Value::Instance(inst) => {
                let b = inst.borrow();
                let fields: Vec<String> = b
                    .class()
                    .field_index
                    .values()
                    .filter_map(|&i| b.field_value(i))
                    .map(|v| format!("{v:?}"))
                    .collect();
                format!("{}: {}", b.class().name, fields.join(" "))
            }
            other => format!("{other:?}"),
        },
    }
}

fn account_err(tail: &str) -> String {
    first_error(&format!("{ACCOUNT_RT}{tail}"))
}

/// private メソッドを名前で読むと `AttributeError`。
#[test]
fn test_private_method_from_outside_errors() {
    let msg = account_err("mut a = Account(0, 0)\nlet r = getattr(a, \"audit\")(5)\n");
    assert!(msg.contains("AttributeError") && msg.contains("'audit' is private"), "{msg}");
}

/// クラスの中（インスタンスメソッド・静的メソッド）からは呼べる。
#[test]
fn test_private_method_from_inside_ok() {
    let src = format!("{ACCOUNT_RT}mut a = Account.open()\na.deposit(5)\nlet r = a.balance\n");
    assert_int(run_get(&src, "r"), 12);
}

/// 静的メソッドの中はクラスの中（private のフィールド・メソッドに届く）。
/// ⚠ 以前は静的メソッドの中が「外」扱いで、private のフィールドも `AccessError` だった。
#[test]
fn test_static_method_reaches_private_members() {
    let src = format!("{ACCOUNT_RT}let r = Account.peek(Account(1, 0))\n");
    assert_int(run_get(&src, "r"), 0);
}

/// private の静的メソッドをクラス経由で外から呼ぶ形は型検査のエラー（実行時は見ない・call_speed_plan.md 5-5）。
#[test]
fn test_private_static_method_from_outside_errors() {
    let errs = static_errors(&format!("{ACCOUNT_RT}let r = Account.start()\n"));
    assert!(
        errs.iter().any(|e| matches!(
            &e.kind,
            crate::type_check::TypeErrorKind::PrivateAccessError { member_name, .. } if member_name == "start"
        )),
        "{errs:?}"
    );
}

/// private の gen メソッドも同じ（名前で読むと実行時の `AttributeError`）。
#[test]
fn test_private_gen_method_from_outside_errors() {
    let msg = account_err("let a = Account(3, 0)\nlet g = getattr(a, \"items\")\n");
    assert!(msg.contains("'items' is private"), "{msg}");
}

/// クラスの中からでも、名前で読む形は public のメンバーだけを見る（呼び出しの文脈を見ない・object_memory_plan.md 3-26・D-26）。
/// `hasattr` は偽、既定値つきの `getattr` は既定値。
/// ⚠ 以前は今のメソッドのレシーバのクラスを文脈として読めた（生成コードがメソッドの呼び出しごとに文脈を切り替えていた）。
#[test]
fn test_private_getattr_from_inside_sees_only_public() {
    let src = concat!(
        "class C:\n",
        "    mut n: int\n",
        "    fn f(self) -> int:\n",
        "        mut t = getattr(self, \"s\", 100) + getattr(self, \"n\")\n",
        "        if not hasattr(self, \"h\"):\n",
        "            t += 1000\n",
        "        return t\n",
        "    private:\n",
        "    mut s: int\n",
        "    fn h(self) -> int:\n",
        "        return 10\n",
        "let r = C(5, 1).f()\n",
    );
    assert_int(run_get(src, "r"), 1105);
    let msg = first_error(&src.replace("getattr(self, \"s\", 100)", "getattr(self, \"s\")"));
    assert!(msg.contains("AttributeError") && msg.contains("'s' is private"), "{msg}");
}

/// 名前で読んだ public のディスクリプタの `__get__` の中の `self.x`（private）は止めない（検査は `getattr` の入口の 1 度だけ）。
/// ⚠ 以前の `access_dynamic` は `getattr` の間ずっと続き、中で走る利用者のコードの読み書きにもかかっていた。
#[test]
fn test_getattr_descriptor_reads_its_own_private_field() {
    let src = concat!(
        "class Ten:\n",
        "    fn __get__(self, mut obj: C, owner: Any = None) -> int:\n",
        "        return self.v + obj.n\n",
        "    private:\n",
        "    mut v: int = 10\n",
        "class C:\n",
        "    mut n: int\n",
        "    const ten: Ten = Ten()\n",
        "mut c = C(3)\n",
        "let r = getattr(c, \"ten\")\n",
    );
    assert_int(run_get(src, "r"), 13);
}

/// 別のクラスのメソッドから呼ぶのも「外」。
#[test]
fn test_private_method_from_other_class_errors() {
    let msg = account_err(concat!(
        "class Auditor:\n",
        "    mut n: int\n",
        "    fn check(self, let a: Account) -> int:\n",
        "        return getattr(a, \"audit\")(1)\n",
        "let r = Auditor(0).check(Account(0, 0))\n",
    ));
    assert!(msg.contains("'audit' is private"), "{msg}");
}

/// 静的メソッドを関数の値として呼んでも、本体の private のメンバーに届く（型検査と同じ字句の規則・call_speed_plan.md 5-5）。
/// ⚠ 以前は実行時に検査し、関数の値として呼ぶとクラスの文脈が無いので、型検査が通した `a.audit(0)` が `AccessError` だった
///   （このテストはその止まりを固定していた）。
#[test]
fn test_static_method_value_reaches_private_members() {
    let src = format!(concat!(
        "{}",
        "let ok = Account.peek(Account(1, 0))\n",
        "let f = Account.peek\n",
        "let r = f(Account(0, 5))\n",
    ), ACCOUNT_RT);
    assert_int(run_get(&src, "r"), 5);
}

/// クラスのメソッドから呼んだ関数の中で名前で読んでも `AttributeError`（名前で読む形は文脈によらず public だけ・D-26）。
#[test]
fn test_private_getattr_context_is_the_running_function() {
    let msg = first_error(concat!(
        "class C:\n",
        "    mut n: int\n",
        "    fn f(self) -> int:\n",
        "        return probe(self)\n",
        "    private:\n",
        "    fn h(self) -> int:\n",
        "        return 10\n",
        "fn probe(let c: C) -> int:\n",
        "    return getattr(c, \"h\")()\n",
        "let r = C(0).f()\n",
    ));
    assert!(msg.contains("'h' is private"), "{msg}");
}

/// メソッドの中の入れ子の関数は、定義したときのクラスの文脈で走る。
/// ⚠ 以前は入れ子の関数を呼ぶと文脈が消え、private のフィールドも `AccessError` だった。
#[test]
fn test_nested_fn_in_method_reaches_private_members() {
    let src = concat!(
        "class C:\n",
        "    mut n: int\n",
        "    fn f(self) -> int:\n",
        "        fn g() -> int:\n",
        "            return self.s + self.h()\n",
        "        return g()\n",
        "    private:\n",
        "    mut s: int\n",
        "    fn h(self) -> int:\n",
        "        return 10\n",
        "let r = C(0, 1).f()\n",
    );
    assert_int(run_get(src, "r"), 11);
}

/// 入れ子の関数を外へ返しても文脈は定義したときのクラス（字句の規則）。
#[test]
fn test_escaped_nested_fn_keeps_class_context() {
    let src = concat!(
        "class C:\n",
        "    mut n: int\n",
        "    fn getter(self) -> function[]->int:\n",
        "        fn g() -> int:\n",
        "            return self.h()\n",
        "        return g\n",
        "    private:\n",
        "    fn h(self) -> int:\n",
        "        return 10\n",
        "let g = C(0).getter()\n",
        "let r = g()\n",
    );
    assert_int(run_get(src, "r"), 10);
}

/// メソッドの中の入れ子の `gen` も同じ。
#[test]
fn test_nested_gen_in_method_reaches_private_members() {
    let src = concat!(
        "class C:\n",
        "    mut n: int\n",
        "    fn total(self) -> int:\n",
        "        gen g() -> int:\n",
        "            yield self.h()\n",
        "            yield self.s\n",
        "        mut t = 0\n",
        "        for x in g():\n",
        "            t += x\n",
        "        return t\n",
        "    private:\n",
        "    mut s: int\n",
        "    fn h(self) -> int:\n",
        "        return 10\n",
        "let r = C(0, 1).total()\n",
    );
    assert_int(run_get(src, "r"), 11);
}

/// trait の protected メソッドを名前で読むと `AttributeError`。
#[test]
fn test_protected_method_from_outside_errors() {
    let msg = first_error(concat!(
        "trait Guarding:\n",
        "    protected:\n",
        "    fn guard(self) -> int:\n",
        "        return 1\n",
        "class C(Guarding):\n",
        "    mut n: int\n",
        "    fn use_guard(self) -> int:\n",
        "        return self.guard()\n",
        "let c = C(0)\n",
        "let ok = c.use_guard()\n",
        "let r = getattr(c, \"guard\")()\n",
    ));
    assert!(msg.contains("'guard' is protected"), "{msg}");
}

/// 外へ返した入れ子の関数を、別の関数の中（VM の呼び出し経路）から呼んでも文脈は保たれる。
#[test]
fn test_escaped_nested_fn_called_from_vm_keeps_class_context() {
    let src = concat!(
        "class C:\n",
        "    mut n: int\n",
        "    fn getter(self) -> function[]->int:\n",
        "        fn g() -> int:\n",
        "            return self.h()\n",
        "        return g\n",
        "    private:\n",
        "    fn h(self) -> int:\n",
        "        return 10\n",
        "fn call_it(let f: function[]->int) -> int:\n",
        "    return f() + 1\n",
        "let r = call_it(C(0).getter())\n",
    );
    assert_int(run_get(src, "r"), 11);
}

/// 具体化を値として使う（フェーズ10 10-9）: 静的メソッド・`static mut`（具体化ごとに別）・クラスそのもの。
/// ⚠ 以前は `Stack[int].empty()` が添字として読まれ `'template' object is not subscriptable`、
///   `Counter[T].n` は `NameError: 'T'` だった。
#[test]
fn test_template_instance_as_value() {
    let src = concat!(
        "class Stack[T]:\n",
        "    mut items: list[T]\n",
        "    static fn empty() -> Stack[T]:\n",
        "        return Stack[T]([])\n",
        "class Counter[T]:\n",
        "    static mut n: int = 0\n",
        "    mut v: T\n",
        "    fn bump(self) -> None:\n",
        "        Counter[T].n += 1\n",
        "let s = Stack[int].empty()\n",
        "let size = len(s.items)\n",
        "let a = Counter[int](1)\n",
        "a.bump()\n",
        "a.bump()\n",
        "Counter[str](\"x\").bump()\n",
        "let ni = Counter[int].n\n",
        "let ns = Counter[str].n\n",
        "let mk = Stack[str]\n",
        "let t = mk([\"a\"])\n",
        "let tsize = len(t.items)\n",
    );
    assert_int(run_get(src, "size"), 0);
    assert_int(run_get(src, "ni"), 2);
    assert_int(run_get(src, "ns"), 1);
    assert_int(run_get(src, "tsize"), 1);
}
