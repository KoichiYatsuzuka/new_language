// cs_assembly/export_gen.rs — cs-dll の export（`[UnmanagedCallersOnly]` の中継関数）を C# で生成する:
// generate_cs_exports（ffi_value_exchange_plan.md 5-1・`arrow --gen-cs-exports X.dll`）。
//
// 以前は利用者が手で書いていた（`examples/interop/cs_interop_test/ArrowExports.cs` の形）。生成するものは
// `cs_dll_runtime.rs` の ABI と同じ:
//   - 名前: `{Class}_new_{引数の数}` / `{Class}_{name}`（static）/ `{Class}_inst_{name}`（インスタンス・先頭はハンドル）。
//     `name` は型スタブの名前（プロパティは `getX` / `setX`）。オーバーロードは先頭だけ（Arrow もスタブの先頭で呼ぶ）
//   - 値: 整数・bool → `long`、浮動小数 → `long` のビット列、文字列 → `(byte*, int)`（null は長さ -1）、
//     クラス → オブジェクト表のハンドル（null は 0）。文字列の戻り値は末尾の `(byte** out_ptr, int* out_len)`
//   - 5-5: `byte[]` → 文字列と同じ形の bytes、`IntPtr` → `long`（Arrow は借用の Ptr[void]）、数値の配列 →
//     `ArPtrProtocol*`（引数は Arrow が組み立てる・戻り値はアンマネージドへ複製して解放関数をつける・D-16）、
//     `List<T>` / `string[]` など → cs-proc と同じタグつきの JSON を文字列で（`ArrowJson`）。数値の配列には
//     `bridge/ptr_protocol/ArPtrProtocol.cs` をプロジェクトに入れること（`<Compile Include=… Link=… />`）
//   - エラー: C# の例外と引数のエラー（整数の幅・死んだハンドル）を捕まえて `arrow_bridge_take_error` に預ける。
//     Arrow は呼び出しのたびに引き取って例外にする。⚠ `[UnmanagedCallersOnly]` から例外が漏れるとプロセスが落ちる
//     （手書きの export は捕まえていなかった）
//
// 型スタブと同じ一覧（`assembly_model`）を読むので、Arrow が呼ぶ名前と型の export だけが並ぶ。スタブが未対応とした
// メンバー（コレクションなど）と、この生成器が扱えないもの（`object`・`ref` / `out`・ジェネリック・演算子）は
// 作らず、理由をコメントで残す（Arrow から呼ぶと「export が無い」エラーになる）。

use std::collections::{HashMap, HashSet};

use super::*;

/// C# の引数 1 つ分の受け取り方。
struct ParamAbi {
    /// export の引数の宣言（文字列は 2 つ）
    decls: Vec<String>,
    /// 受け取った値から C# の値を作る式
    expr: String,
}

/// 戻り値の返し方。
enum RetAbi {
    Void,
    /// `long` で返す。中身は C# の値（`$r`）から `long` を作る式
    Long(String),
    /// 文字列（`(byte** out_ptr, int* out_len)` へ書く）。中身は C# の値（`$r`）から `string?` を作る式
    Str(String),
    /// 出力引数へ書く（5-5）: 追加する引数の宣言・`$r` を書く文・例外のときの後始末
    Out { decls: Vec<String>, stmt: String, on_error: String },
}

/// `ArPtrProtocol` のコピー（利用者のプロジェクトに `bridge/ptr_protocol/ArPtrProtocol.cs` を入れる）。
const PROTOCOL: &str = "global::ArrowInterop.ArPtrProtocol";

/// 数値の型の C# の名前（`ptr_elem` の型）。
fn cs_num_name(ty: &CsTy) -> Option<&'static str> {
    Some(match ty {
        CsTy::Int { bits: 8, signed: true } => "sbyte",
        CsTy::Int { bits: 8, signed: false } => "byte",
        CsTy::Int { bits: 16, signed: true } => "short",
        CsTy::Int { bits: 16, signed: false } => "ushort",
        CsTy::Int { bits: 32, signed: true } => "int",
        CsTy::Int { bits: 32, signed: false } => "uint",
        CsTy::Int { bits: 64, signed: true } => "long",
        CsTy::Int { bits: 64, signed: false } => "ulong",
        CsTy::Float { bits: 32 } => "float",
        CsTy::Float { .. } => "double",
        _ => return None,
    })
}

/// list で受け渡す型（`List<T>` / `IList<T>` / `IEnumerable<T>` … と、数値でない要素の配列）の要素。2 つ目は配列か。
fn list_elem(ty: &CsTy) -> Option<(&CsTy, bool)> {
    match ty {
        CsTy::Array(e) if e.ptr_elem().is_none() && **e != (CsTy::Int { bits: 8, signed: false }) => Some((e, true)),
        CsTy::Generic { base, args, .. }
            if args.len() == 1
                && matches!(
                    base.as_str(),
                    "System.Collections.Generic.List"
                        | "System.Collections.Generic.IList"
                        | "System.Collections.Generic.ICollection"
                        | "System.Collections.Generic.IEnumerable"
                        | "System.Collections.Generic.IReadOnlyList"
                        | "System.Collections.Generic.IReadOnlyCollection"
                ) =>
        {
            Some((&args[0], false))
        }
        _ => None,
    }
}

/// list の要素の C# の型・JSON から読む式（`e` / `k`・引数の番号 `n`）・JSON へ書く文（`$x`）。
fn list_elem_code(e: &CsTy, n: usize, classes: &HashMap<String, String>) -> Result<(String, String, String), String> {
    Ok(match e {
        CsTy::Int { bits: 64, signed: true } => {
            ("long".into(), format!("ArrowJson.RInt(e, k, {n}, what)"), "ArrowJson.WInt(w, $x)".into())
        }
        CsTy::Int { bits: 64, signed: false } => (
            "ulong".into(),
            format!("ArrowAbi.ToUInt64(ArrowJson.RInt(e, k, {n}, what), {n}, what)"),
            "ArrowJson.WUInt(w, $x)".into(),
        ),
        CsTy::Int { bits, signed } => (
            cs_num_name(e).unwrap_or("long").to_string(),
            format!("ArrowAbi.{}(ArrowJson.RInt(e, k, {n}, what), {n}, what)", int_conv(*bits, *signed)),
            "ArrowJson.WInt(w, (long)$x)".into(),
        ),
        CsTy::Float { bits: 32 } => ("float".into(), format!("(float)ArrowJson.RFloat(e, k, {n}, what)"), "ArrowJson.WFloat(w, $x)".into()),
        CsTy::Float { .. } => ("double".into(), format!("ArrowJson.RFloat(e, k, {n}, what)"), "ArrowJson.WFloat(w, $x)".into()),
        CsTy::Bool => ("bool".into(), format!("ArrowJson.RBool(e, k, {n}, what)"), "ArrowJson.WBool(w, $x)".into()),
        CsTy::Str => ("string".into(), format!("ArrowJson.RStr(e, k, {n}, what)"), "ArrowJson.WStr(w, $x)".into()),
        CsTy::Char => ("char".into(), format!("ArrowJson.RChar(e, k, {n}, what)"), "ArrowJson.WStr(w, $x.ToString())".into()),
        CsTy::Named { name, .. } => match classes.get(name) {
            Some(cs) => (cs.clone(), format!("ArrowJson.RObj<{cs}>(e, k, {n}, what)"), "ArrowJson.WObj(w, $x)".into()),
            None => return Err(format!("a list of `{name}`, not a public class of this assembly")),
        },
        // `List<long?>` など
        CsTy::Generic { base, args, .. } if base == "System.Nullable" && args.len() == 1 => {
            let (t, r, wr) = list_elem_code(&args[0], n, classes)?;
            (
                format!("{t}?"),
                format!("ArrowJson.IsNone(e) ? null : ({t}?)({r})"),
                format!("if ($x is null) ArrowJson.WNone(w); else {}", wr.replace("$x", "$x.Value")),
            )
        }
        other => return Err(format!("a list of `{}`, which the generator cannot pass", other.arrow())),
    })
}

/// 生成する C# のソース。`source` はメッセージ用の DLL の名前。
pub(crate) fn generate_cs_exports(pa: &ParsedAssembly, source: &str) -> String {
    let model = assembly_model(pa, CsBridge::Dll);
    // 型スタブにクラスとして出す、ジェネリックでない型（ハンドルで受け渡す）: スタブの名前 → C# の名前
    let classes: HashMap<String, String> = model
        .iter()
        .filter(|c| !c.is_interface && c.generic_param_names.is_empty())
        .map(|c| (c.name.clone(), format!("global::{}", c.cs_name)))
        .collect();

    let mut out = String::new();
    out.push_str(&header(source));
    for c in &model {
        out.push_str(&format!("\n    // ── {} ──\n", c.name));
        if c.is_interface {
            out.push_str("    // skipped: an interface (its objects are called through their own classes)\n");
            continue;
        }
        if !c.generic_param_names.is_empty() {
            out.push_str("    // skipped: a generic class (Arrow cannot give its type arguments)\n");
            continue;
        }
        let cs_class = format!("global::{}", c.cs_name);
        let mut seen: HashSet<String> = HashSet::new();
        for m in &c.members {
            let entry = match m.role {
                MemberRole::Ctor => format!("{}_new_{}", c.name, m.params.len()),
                _ if m.is_static => format!("{}_{}", c.name, m.arrow_name),
                _ => format!("{}_inst_{}", c.name, m.arrow_name),
            };
            let label = format!("{}.{}", c.name, m.arrow_name);
            if !seen.insert(entry.clone()) {
                out.push_str(&format!("    // skipped {label}: an overload (Arrow calls the first one with this name)\n"));
                continue;
            }
            match member_export(c, &cs_class, m, &entry, &classes) {
                Ok(code) => out.push_str(&code),
                Err(why) => out.push_str(&format!("    // skipped {label}: {why}\n")),
            }
        }
    }
    out.push_str("}\n");
    out
}

/// メンバー 1 つの export。作れなければ理由。
fn member_export(
    c: &CsClassModel,
    cs_class: &str,
    m: &CsMemberModel,
    entry: &str,
    classes: &HashMap<String, String>,
) -> Result<String, String> {
    if let Some(why) = &m.unsupported {
        return Err(format!("{why} (the type stub marks it unsupported)"));
    }
    if !m.generic_param_names.is_empty() {
        return Err("a generic method".to_string());
    }
    if matches!(m.role, MemberRole::Operator(_)) {
        return Err("an operator (Arrow does not call C# operators)".to_string());
    }
    if m.role == MemberRole::Ctor && c.is_abstract {
        return Err("a constructor of an abstract class".to_string());
    }
    if matches!(m.role, MemberRole::Setter(_)) && m.sig_len != 1 {
        return Err("an indexer setter".to_string());
    }
    let what = format!("{}.{}", c.name, m.arrow_name);
    let mut decls: Vec<String> = Vec::new();
    let mut args: Vec<String> = Vec::new();
    if !m.is_static && m.role != MemberRole::Ctor {
        decls.push("long self".to_string());
    }
    for (i, p) in m.params.iter().enumerate() {
        let a = param_abi(&p.ty, p.ann.starts_with("Option[") || p.ann.ends_with(", None]"), i, classes)
            .map_err(|why| format!("parameter `{}` is {why}", p.name))?;
        decls.extend(a.decls);
        args.push(a.expr);
    }
    let ret = match m.role {
        MemberRole::Ctor | MemberRole::Setter(_) => RetAbi::Long(String::new()),
        _ => ret_abi(&m.ret, classes).map_err(|why| format!("it returns {why}"))?,
    };
    // C# の呼び出し式
    let target = if m.is_static { cs_class.to_string() } else { "obj".to_string() };
    let call = match &m.role {
        MemberRole::Ctor => format!("new {cs_class}({})", args.join(", ")),
        MemberRole::Getter(prop) if args.is_empty() => format!("{target}.{prop}"),
        MemberRole::Getter(_) => format!("{target}[{}]", args.join(", ")),
        MemberRole::Setter(prop) => format!("{target}.{prop} = {}", args.join(", ")),
        _ => format!("{target}.{}({})", m.cs_name, args.join(", ")),
    };
    let (ret_ty, body, on_error): (&str, String, String) = match (&m.role, &ret) {
        (MemberRole::Ctor, _) => ("long", format!("return ArrowObjects.Store({call});"), "return 0;".into()),
        (MemberRole::Setter(_), _) => ("void", format!("{call};"), "return;".into()),
        (_, RetAbi::Void) => ("void", format!("{};", await_task(&m.ret, &call)), "return;".into()),
        (_, RetAbi::Long(conv)) => {
            let conv = conv.replace("$r", "r");
            ("long", format!("var r = {};\n            return {conv};", await_task(&m.ret, &call)), "return 0;".into())
        }
        (_, RetAbi::Str(conv)) => {
            decls.push("byte** outPtr".to_string());
            decls.push("int* outLen".to_string());
            let conv = conv.replace("$r", "r");
            ("void", format!("var r = {};\n            ArrowAbi.WriteStr({conv}, outPtr, outLen);", await_task(&m.ret, &call)),
             "*outPtr = null; *outLen = -1; return;".into())
        }
        (_, RetAbi::Out { decls: out, stmt, on_error }) => {
            decls.extend(out.iter().cloned());
            ("void", format!("var r = {};\n            {};", await_task(&m.ret, &call), stmt.replace("$r", "r")),
             on_error.clone())
        }
    };
    let get_obj = if !m.is_static && m.role != MemberRole::Ctor {
        format!("var obj = ArrowObjects.Get<{cs_class}>(self, 0, what);\n            ")
    } else {
        String::new()
    };
    Ok(format!(
        "    [UnmanagedCallersOnly(EntryPoint = \"{entry}\")]\n    public static {ret_ty} {entry}({})\n    {{\n        const string what = \"{what}\";\n        try\n        {{\n            {get_obj}{body}\n        }}\n        catch (Exception e) {{ ArrowAbi.SetError(e); {on_error} }}\n    }}\n\n",
        decls.join(", ")
    ))
}

/// `Task<T>` / `ValueTask<T>` は待ってから返す（型スタブは `T`・ブリッジは同期で呼ぶ）。
fn await_task(ret: &CsTy, call: &str) -> String {
    match ret {
        CsTy::Generic { base, .. } if is_task(base) => format!("{call}.GetAwaiter().GetResult()"),
        _ => call.to_string(),
    }
}

fn is_task(base: &str) -> bool {
    matches!(base, "System.Threading.Tasks.Task" | "System.Threading.Tasks.ValueTask")
}

/// 引数の受け取り方（`i` は 0 始まり。メッセージは 1 始まり）。`nullable` は型スタブが `Option[T]` のとき。
fn param_abi(ty: &CsTy, nullable: bool, i: usize, classes: &HashMap<String, String>) -> Result<ParamAbi, String> {
    let n = i + 1;
    let a = format!("a{i}");
    let long = |expr: String| Ok(ParamAbi { decls: vec![format!("long {a}")], expr });
    match ty {
        CsTy::Bool => long(format!("{a} != 0")),
        CsTy::Int { bits: 64, signed: true } => long(a.clone()),
        CsTy::Int { bits, signed } => long(format!("ArrowAbi.{}({a}, {n}, what)", int_conv(*bits, *signed))),
        CsTy::NInt { signed: true } => long(format!("(nint){a}")),
        CsTy::NInt { signed: false } => long(format!("(nuint)ArrowAbi.ToUInt64({a}, {n}, what)")),
        CsTy::Float { bits: 32 } => long(format!("(float)BitConverter.Int64BitsToDouble({a})")),
        CsTy::Float { .. } => long(format!("BitConverter.Int64BitsToDouble({a})")),
        CsTy::Char => Ok(ParamAbi {
            decls: vec![format!("byte* {a}"), format!("int {a}n")],
            expr: format!("ArrowAbi.Char({a}, {a}n, {n}, what)"),
        }),
        CsTy::Str => Ok(ParamAbi {
            decls: vec![format!("byte* {a}"), format!("int {a}n")],
            expr: if nullable { format!("ArrowAbi.Str({a}, {a}n)") } else { format!("ArrowAbi.Str({a}, {a}n)!") },
        }),
        CsTy::Named { name, .. } => match classes.get(name) {
            Some(cs) if nullable => long(format!("{a} == 0 ? null : ArrowObjects.Get<{cs}>({a}, {n}, what)")),
            Some(cs) => long(format!("ArrowObjects.Get<{cs}>({a}, {n}, what)")),
            None => Err(format!("`{name}`, not a public class of this assembly")),
        },
        // `int?` などの値型の nullable（型スタブは `Option[int]`。ブリッジは null を渡さない）
        CsTy::Generic { base, args, .. } if base == "System.Nullable" && args.len() == 1 => {
            let inner = param_abi(&args[0], false, i, classes)?;
            Ok(ParamAbi { decls: inner.decls, expr: format!("({})({})", cs_value_type(&args[0])?, inner.expr) })
        }
        CsTy::Object => Err("`object` (the bridge lays it out by the value's kind, so the export has no fixed signature)".to_string()),
        // byte[] → bytes（5-5）
        CsTy::Array(e) if **e == (CsTy::Int { bits: 8, signed: false }) => Ok(ParamAbi {
            decls: vec![format!("byte* {a}"), format!("int {a}n")],
            expr: if nullable { format!("ArrowAbi.Bytes({a}, {a}n)") } else { format!("ArrowAbi.Bytes({a}, {a}n)!") },
        }),
        // 数値の配列 → ArPtrProtocol（Ptr[T] か list のコピー・5-5・D-16）
        CsTy::Array(e) if e.ptr_elem().is_some() => {
            let t = cs_num_name(e).unwrap_or("long");
            let name = e.ptr_elem().unwrap_or("int64");
            let call = format!("ArrowAbi.Array<{t}>({a}, \"{name}\", {n}, what)");
            Ok(ParamAbi {
                decls: vec![format!("{PROTOCOL}* {a}")],
                expr: if nullable { call } else { format!("{call}!") },
            })
        }
        // list（5-5）: タグつきの JSON
        _ if list_elem(ty).is_some() => {
            let (e, is_array) = list_elem(ty).unwrap_or((ty, false));
            let (t, reader, _) = list_elem_code(e, n, classes)?;
            let mut call = format!("ArrowJson.ParseList<{t}>({a}, {a}n, {n}, what, (e, k) => {reader})");
            if is_array {
                call = format!("{call}?.ToArray()");
            }
            Ok(ParamAbi {
                decls: vec![format!("byte* {a}"), format!("int {a}n")],
                expr: if nullable { call } else { format!("{call}!") },
            })
        }
        other => Err(format!("`{}`, which the generator cannot pass", other.arrow())),
    }
}

/// 戻り値の返し方。
fn ret_abi(ty: &CsTy, classes: &HashMap<String, String>) -> Result<RetAbi, String> {
    Ok(match ty {
        CsTy::Void => RetAbi::Void,
        CsTy::Bool => RetAbi::Long("$r ? 1L : 0L".to_string()),
        CsTy::Int { bits: 64, signed: false } => RetAbi::Long("ArrowAbi.FromUInt64($r, what)".to_string()),
        CsTy::Int { .. } | CsTy::NInt { signed: true } => RetAbi::Long("(long)$r".to_string()),
        CsTy::NInt { signed: false } => RetAbi::Long("ArrowAbi.FromUInt64((ulong)$r, what)".to_string()),
        CsTy::Float { .. } => RetAbi::Long("BitConverter.DoubleToInt64Bits((double)$r)".to_string()),
        CsTy::Char => RetAbi::Str("$r.ToString()".to_string()),
        CsTy::Str => RetAbi::Str("$r".to_string()),
        CsTy::Named { name, .. } => match classes.get(name) {
            Some(_) => RetAbi::Long("ArrowObjects.Store($r)".to_string()),
            None => return Err(format!("`{name}`, not a public class of this assembly")),
        },
        CsTy::Generic { base, args, .. } if is_task(base) && args.len() == 1 => ret_abi(&args[0], classes)?,
        // `int?` などは null を返す取り決めがブリッジに無い（Arrow は呼ぶ前に TypeError にする）。null が来たらエラー
        CsTy::Generic { base, args, .. } if base == "System.Nullable" && args.len() == 1 => match ret_abi(&args[0], classes)? {
            RetAbi::Long(conv) => RetAbi::Long(format!(
                "$r is null ? throw new ArrowBridgeError(\"TypeError: C# method '\" + what + \"' returned null\") : {}",
                conv.replace("$r", "$r.Value")
            )),
            _ => return Err(format!("`{}`, which the generator cannot pass", ty.arrow())),
        },
        CsTy::Object => return Err("`object`, which the bridge cannot read".to_string()),
        // byte[] → bytes（5-5）
        CsTy::Array(e) if **e == (CsTy::Int { bits: 8, signed: false }) => RetAbi::Out {
            decls: vec!["byte** outPtr".into(), "int* outLen".into()],
            stmt: "ArrowAbi.WriteBytes($r, outPtr, outLen)".into(),
            on_error: "*outPtr = null; *outLen = -1; return;".into(),
        },
        // 数値の配列 → アンマネージドへ複製した ArPtrProtocol（Arrow の所有の Ptr[T]・5-5・D-16）
        CsTy::Array(e) if e.ptr_elem().is_some() => RetAbi::Out {
            decls: vec![format!("{PROTOCOL}* outArr")],
            stmt: format!(
                "ArrowAbi.WriteArray<{}>($r, \"{}\", outArr)",
                cs_num_name(e).unwrap_or("long"),
                e.ptr_elem().unwrap_or("int64")
            ),
            on_error: format!("*outArr = default({PROTOCOL}); return;"),
        },
        // list（5-5）: タグつきの JSON（cs-proc と同じ表現）
        _ if list_elem(ty).is_some() => {
            let (e, _) = list_elem(ty).unwrap_or((ty, false));
            let (t, _, writer) = list_elem_code(e, 0, classes)?;
            RetAbi::Out {
                decls: vec!["byte** outPtr".into(), "int* outLen".into()],
                stmt: format!(
                    "ArrowJson.WriteList<{t}>($r, (w, x) => {{ {}; }}, outPtr, outLen)",
                    writer.replace("$x", "x")
                ),
                on_error: "*outPtr = null; *outLen = -1; return;".into(),
            }
        }
        other => return Err(format!("`{}`, which the generator cannot pass", other.arrow())),
    })
}

/// `long` から C# の整数型へ（幅を確かめる `ArrowAbi` の関数の名前）。
fn int_conv(bits: u8, signed: bool) -> &'static str {
    match (bits, signed) {
        (8, true) => "ToSByte",
        (8, false) => "ToByte",
        (16, true) => "ToInt16",
        (16, false) => "ToUInt16",
        (32, true) => "ToInt32",
        (32, false) => "ToUInt32",
        _ => "ToUInt64",
    }
}

/// 値型の C# の名前（`Nullable<T>` の中身）。
fn cs_value_type(ty: &CsTy) -> Result<&'static str, String> {
    Ok(match ty {
        CsTy::Bool => "bool?",
        CsTy::Int { bits: 8, signed: true } => "sbyte?",
        CsTy::Int { bits: 8, signed: false } => "byte?",
        CsTy::Int { bits: 16, signed: true } => "short?",
        CsTy::Int { bits: 16, signed: false } => "ushort?",
        CsTy::Int { bits: 32, signed: true } => "int?",
        CsTy::Int { bits: 32, signed: false } => "uint?",
        CsTy::Int { bits: 64, signed: true } => "long?",
        CsTy::Int { .. } => "ulong?",
        CsTy::NInt { signed: true } => "nint?",
        CsTy::NInt { signed: false } => "nuint?",
        CsTy::Float { bits: 32 } => "float?",
        CsTy::Float { .. } => "double?",
        CsTy::Char => "char?",
        other => return Err(format!("`{}?`, which the generator cannot pass", other.arrow())),
    })
}

/// 生成するファイルの先頭（オブジェクト表・ABI の補助・共通の export）。ひな形は `export_header.cs` で、`{source}` を置き換える。
fn header(source: &str) -> String {
    // 作業ツリーの改行が CRLF でも、生成するファイルの改行は LF にそろえる
    include_str!("export_header.cs").replace("\r\n", "\n").replacen("{source}", source, 1)
}
