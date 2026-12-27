// vm/disasm.rs — Chunk の逆アセンブラ（開発・デバッグ用, Phase V）。

use super::chunk::Chunk;
use super::op::{Op, Operand};

/// Chunk を人間可読な逆アセンブル文字列にする（`AR_VM_DUMP=1` の出力）。
pub fn disassemble(chunk: &Chunk, name: &str) -> String {
    let mut out = format!("== chunk {name} (n_locals={}) ==\n", chunk.n_locals);
    for (i, op) in chunk.code.iter().enumerate() {
        out.push_str(&format!("{i:4}  {}\n", fmt_op(op, chunk)));
    }
    // 例外の表（speed_plan.md 3-12）: 本体の範囲 → landing pad
    for r in &chunk.try_ranges {
        let depth = match r.depth {
            super::chunk::TryDepth::Fixed(d) => format!("depth={d}"),
            super::chunk::TryDepth::Slot(s) => format!("depth=local[{s}]"),
        };
        out.push_str(&format!("  try [{}, {}) -> {} {depth} id={} body_last={}\n", r.start, r.end, r.handler, r.id, r.body_last));
    }
    out
}

/// メソッド呼び出しの `mut_mask` を (引数の分, レシーバの注記) に分ける（6-1）。
/// レシーバが `let` の名前（bit 31）なら ` recv=let` を添え、引数の分からはそのビットを除く。
fn split_recv(mask: u32, argc: u16) -> (u32, &'static str) {
    if super::op::recv_is_mut(mask, argc as usize) {
        (mask, "")
    } else {
        (mask & !super::op::MASK_RECV_LET, " recv=let")
    }
}

/// 命令が値を読む場所（[`Operand`]）の表示。
fn operand(o: Operand, chunk: &Chunk) -> String {
    let name = |i: u32| chunk.names.get(i as usize).map_or("?", String::as_str);
    match o {
        Operand::Member(i) => match chunk.global_members.get(i as usize) {
            Some(m) => {
                let global = chunk.global_refs.get(m.global as usize).map_or("?", |(n, _)| name(*n));
                format!("global[{global}.{}]", name(m.attr))
            }
            None => format!("global[<bad idx {i}>]"),
        },
        Operand::Stack => "stack".to_string(),
        Operand::Local(s) => format!("local[{s}]"),
        Operand::Const(i) => format!("const[{i}]"),
    }
}

fn fmt_op(op: &Op, chunk: &Chunk) -> String {
    match op {
        Op::Const(i) => format!("CONST {i} = {:?}", chunk.consts.get(*i as usize)),
        Op::Nil => "NIL".to_string(),
        Op::LoadLocal(s) => format!("LOAD_LOCAL {s}"),
        Op::TakeLocal(s) => format!("TAKE_LOCAL {s}"),
        Op::LoadGlobal(n, _) => format!("LOAD_GLOBAL {:?}", chunk.names.get(*n as usize)),
        Op::StoreGlobal(n, _) => format!("STORE_GLOBAL {:?}", chunk.names.get(*n as usize)),
        Op::Call(argc, mask, n, _, _) => {
            format!("CALL {:?} argc={argc} mut_mask={mask:#x}", chunk.names.get(*n as usize))
        }
        Op::CallLocal(s, argc, n, mask, _, _) => {
            format!("CALL_LOCAL {s} {:?} argc={argc} mut_mask={mask:#x}", chunk.names.get(*n as usize))
        }
        Op::CallGlobal(argc, n, _, mask, _, _) => {
            format!("CALL_GLOBAL {:?} argc={argc} mut_mask={mask:#x}", chunk.names.get(*n as usize))
        }
        Op::CallMethod(n, argc, mask, _, _) => {
            let (mask, recv) = split_recv(*mask, *argc);
            format!("CALL_METHOD {:?} argc={argc} mut_mask={mask:#x}{recv}", chunk.names.get(*n as usize))
        }
        Op::StoreLocal(s) => format!("STORE_LOCAL {s}"),
        Op::StoreLocalDeepCopy(s) => format!("STORE_LOCAL_DEEPCOPY {s}"),
        Op::StoreLocalCopyFreeze(s) => format!("STORE_LOCAL_COPYFREEZE {s}"),
        Op::StoreLocalFreezeInstance(s) => format!("STORE_LOCAL_FREEZE_INST {s}"),
        Op::StoreLocalFromIdent(s, n) => format!("STORE_LOCAL_FROM_IDENT {s} src={:?}", chunk.names.get(*n as usize)),
        Op::StoreLocalImplicit(s, n) => {
            format!("STORE_LOCAL_IMPLICIT {s} binding={:?}", chunk.names.get(*n as usize))
        }
        Op::CallBuiltinKw(i) => match chunk.kw_calls.get(*i as usize) {
            Some(kw) => format!(
                "CALL_BUILTIN_KW {:?} argc={} names={:?}",
                chunk.names.get(kw.name_idx as usize),
                kw.argc,
                kw.arg_names
            ),
            None => format!("CALL_BUILTIN_KW <bad idx {i}>"),
        },
        Op::StaticInit(s, after) => format!("STATIC_INIT {:?} after={after}", chunk.spans.get(*s as usize)),
        Op::StaticStore(s) => format!("STATIC_STORE {:?}", chunk.spans.get(*s as usize)),
        Op::LoadStatic(s) => format!("LOAD_STATIC {:?}", chunk.spans.get(*s as usize)),
        Op::LoadCell(i) => format!("LOAD_CELL {i}"),
        Op::StoreCell(i) => format!("STORE_CELL {i}"),
        Op::StoreCellDeepCopy(i) => format!("STORE_CELL_DEEPCOPY {i}"),
        Op::FreshCell(i) => format!("FRESH_CELL {i}"),
        Op::StoreStatic(s) => format!("STORE_STATIC {:?}", chunk.spans.get(*s as usize)),
        Op::CallMethodKw(i) => match chunk.kw_calls.get(*i as usize) {
            Some(kw) => format!(
                "CALL_METHOD_KW {:?} argc={} names={:?}{}",
                chunk.names.get(kw.name_idx as usize),
                kw.argc,
                kw.arg_names,
                split_recv(kw.mut_mask, kw.argc).1
            ),
            None => format!("CALL_METHOD_KW <bad idx {i}>"),
        },
        Op::Pop => "POP".to_string(),
        Op::CoerceFloat => "COERCE_FLOAT".to_string(),
        Op::Bin(o) => format!("BIN {o:?}"),
        Op::BinLocalLocal(a, b, o) => format!("BIN_LL {a} {b} {o:?}"),
        Op::BinLocalConst(a, c, o) => format!("BIN_LC {a} const[{c}] {o:?}"),
        Op::Test(o, a, b) => format!("TEST {} {} {o:?}", operand(*a, chunk), operand(*b, chunk)),
        Op::IntBinLL(a, b, o) => format!("IBIN_LL {a} {b} {o:?}"),
        Op::IntBinLC(a, c, o) => format!("IBIN_LC {a} const[{c}] {o:?}"),
        // #70: グローバル融合。`global_refs` の index から名前を引いて表示する
        //（生の index だけだと dump を読んでも何の変数か分からない）。
        Op::IntBinGG(ga, gb, o) => format!(
            "IBIN_GG {:?} {:?} {o:?}",
            chunk.global_refs.get(*ga as usize).and_then(|(n, _)| chunk.names.get(*n as usize)),
            chunk.global_refs.get(*gb as usize).and_then(|(n, _)| chunk.names.get(*n as usize))
        ),
        Op::IntBinGC(ga, c, o) => format!(
            "IBIN_GC {:?} const[{c}] {o:?}",
            chunk.global_refs.get(*ga as usize).and_then(|(n, _)| chunk.names.get(*n as usize))
        ),
        Op::FloatBinLL(a, b, o) => format!("FBIN_LL {a} {b} {o:?}"),
        Op::FloatBinLC(a, c, o) => format!("FBIN_LC {a} const[{c}] {o:?}"),
        Op::GetAttrLocal(s, n, c) => format!("GET_ATTR_L {s} name[{n}] cache[{c}]"),
        Op::GetAttrLocal2(s, a, b) => format!("GET_ATTR_L2 {s} name[{a}] name[{b}]"),
        Op::CallMethodLocal(s, n, a, m, _, _) => {
            let (m, recv) = split_recv(*m, *a);
            format!("CALL_METHOD_L {s} name[{n}] argc={a} mut={m:b}{recv}")
        }
        Op::MustBe(t, s) => format!("MUSTBE name[{t}] span[{s}]"),
        Op::Cast(t) => format!("CAST name[{t}]"),
        Op::IntBinSS(o) => format!("IBIN_SS {o:?}"),
        Op::FloatBinSS(o) => format!("FBIN_SS {o:?}"),
        Op::Un(o) => format!("UN {o:?}"),
        Op::GetAttr(n, _) => format!("GET_ATTR {:?}", chunk.names.get(*n as usize)),
        Op::SetAttr(n, c) => format!("SET_ATTR {:?} cache={c}", chunk.names.get(*n as usize)),
        Op::SetAttrLocal(s, n) => format!("SET_ATTR_L {s} {:?} cache={n}", chunk.names.get(*n as usize)),
        Op::Swap => "SWAP".to_string(),
        Op::IsType(a, i) => match chunk.type_tests.get(*i as usize) {
            Some(t) => {
                let not = if t.negated { "not " } else { "" };
                format!("IS_TYPE {} {not}{:?}", operand(*a, chunk), chunk.names.get(t.name as usize))
            }
            None => format!("IS_TYPE <bad idx {i}>"),
        },
        Op::CallBuiltin(n, argc, _) => {
            format!("CALL_BUILTIN {:?} argc={argc}", chunk.names.get(*n as usize))
        }
        Op::CallBuiltin1(_, a, n) => {
            format!("CALL_BUILTIN1 {:?} {}", chunk.names.get(*n as usize), operand(*a, chunk))
        }
        Op::CallType(_, n, mask, _, _) => {
            format!("CALL_TYPE {:?} mut_mask={mask:#x}", chunk.names.get(*n as usize))
        }
        Op::Yield => "YIELD".to_string(),
        Op::AsyncSubmit(i) => format!("ASYNC_SUBMIT block={i}"),
        Op::GetIter => "GET_ITER".to_string(),
        Op::GetIterChecked(n) => format!("GET_ITER_CHECKED node={n}"),
        Op::CheckPyRead(n) => format!("CHECK_PY_READ node={n}"),
        Op::StrConcat(n) => format!("STR_CONCAT {n}"),
        Op::StrAppendLocal(s, n) => format!("STR_APPEND_LOCAL {s} {n}"),
        Op::StrAppendGlobal(ni, _, n) => format!("STR_APPEND_GLOBAL {:?} {n}", chunk.names.get(*ni as usize)),
        Op::CheckArgTypes(n, m) => format!("CHECK_ARG_TYPES {n} {:?}", m.checked_sub(1).and_then(|i| chunk.names.get(i as usize))),
        Op::CheckPyAttr(n, a) => format!(
            "CHECK_PY_ATTR {} {:?}",
            chunk.py_attr_checks.get(*n as usize).map_or("<bad idx>".to_string(), |t| t.to_string()),
            chunk.names.get(*a as usize)
        ),
        Op::ForIter(it, tgt, exit) => format!("FOR_ITER iter={it} target={tgt} exit={exit}"),
        Op::ForIterPair(it, sink, exit) => format!("FOR_ITER_PAIR iter={it} sink={sink} exit={exit}"),
        Op::ForRangePrep(s, argc) => format!("FOR_RANGE_PREP slot={s} argc={argc}"),
        Op::ForRange(s, tgt, exit) => format!("FOR_RANGE slot={s} target={tgt} exit={exit}"),
        Op::SubscriptLocal(s) => format!("SUBSCRIPT_L {s}"),
        Op::SetIndexLocal(s) => format!("SET_INDEX_L {s}"),
        Op::SubscriptLocalConst(s, k) => format!("SUBSCRIPT_LC {s} const[{k}]"),
        Op::SetAttrLocal2(s, a, b) => format!("SET_ATTR_L2 {s} name[{a}] name[{b}]"),
        Op::Jump(t) => format!("JUMP {t}"),
        Op::JumpIfFalse(t) => format!("JUMP_IF_FALSE {t}"),
        Op::JumpIfFalseOrPop(t) => format!("JUMP_IF_FALSE_OR_POP {t}"),
        Op::JumpIfTrueOrPop(t) => format!("JUMP_IF_TRUE_OR_POP {t}"),
        Op::Return => "RETURN".to_string(),
        Op::ReturnNil => "RETURN_NIL".to_string(),
        Op::SaveStackLen(s) => format!("SAVE_STACK_LEN {s}"),
        Op::EndHandling => "END_HANDLING".to_string(),
        Op::Raise(s) => format!("RAISE span={s}"),
        Op::Reraise => "RERAISE".to_string(),
        Op::Dup => "DUP".to_string(),
        Op::ExcMatch(n) => format!("EXC_MATCH {:?}", chunk.names.get(*n as usize)),
        Op::Fail(n) => format!("FAIL {:?}", chunk.names.get(*n as usize)),
        Op::StoreName(n) => format!("STORE_NAME {:?}", chunk.names.get(*n as usize)),
        Op::CheckBlockReturn(n, t) => {
            format!("CHECK_BLOCK_RETURN {:?} tag={t:?}", chunk.names.get(*n as usize))
        }
        Op::CheckLoopYield(n, t) => {
            format!("CHECK_LOOP_YIELD {:?} tag={t:?}", chunk.names.get(*n as usize))
        }
        Op::BuildEmptyList => "BUILD_EMPTY_LIST".to_string(),
        Op::ListAppendLocal(s) => format!("LIST_APPEND_LOCAL {s}"),
        Op::ListOrNone => "LIST_OR_NONE".to_string(),
        Op::LoadName(n) => format!("LOAD_NAME {:?}", chunk.names.get(*n as usize)),
        Op::DeclareName(n) => format!("DECLARE_NAME {:?}", chunk.names.get(*n as usize)),
        Op::MakeFn(i) => format!("MAKE_FN def[{i}]"),
        Op::EnumDef(i) => format!(
            "ENUM_DEF {:?} -> slot {}",
            chunk.enum_defs.get(*i as usize).map(|d| d.name.as_str()),
            chunk.enum_defs.get(*i as usize).map_or(u16::MAX, |d| d.slot),
        ),
        Op::UnpackTuple(s, n) => format!("UNPACK_TUPLE slot={s} n={n}"),
        Op::DeclareGlobal(n, k) => format!("DECLARE_GLOBAL {:?} {k:?}", chunk.names.get(*n as usize)),
        Op::LoadSelfClass => "LOAD_SELF_CLASS".to_string(),
        Op::GetTraitAttr(t, a) => format!("GET_TRAIT_ATTR {:?}::{:?}", chunk.names.get(*t as usize), chunk.names.get(*a as usize)),
        Op::SetTraitAttr(t, a) => format!("SET_TRAIT_ATTR {:?}::{:?}", chunk.names.get(*t as usize), chunk.names.get(*a as usize)),
        Op::BreakPoint(s) => format!("BREAK_POINT span={s}"),
        Op::Subscript => "SUBSCRIPT".to_string(),
        Op::SetIndex => "SET_INDEX".to_string(),
        Op::MetaInfo(n) => format!("META_INFO {n}"),
        Op::MakeCode(c) => format!("MAKE_CODE {c}"),
        Op::BuildList(n) => format!("BUILD_LIST {n}"),
        Op::BuildListOf(n, k) => format!("BUILD_LIST_OF {n} {k}"),
        Op::BuildTuple(n) => format!("BUILD_TUPLE {n}"),
        Op::BuildSlice => "BUILD_SLICE".to_string(),
        Op::SubscriptSlice => "SUBSCRIPT_SLICE".to_string(),
        Op::FreezeVar(n) => format!("FREEZE_VAR #{n}"),
        Op::LetTuple(i) => format!("LET_TUPLE decl#{i}"),
        Op::LetTupleParts(i, n) => format!("LET_TUPLE_PARTS decl#{i} n={n}"),
        Op::DictItems(t) => format!("DICT_ITEMS {t}"),
        Op::EventSubscribe(once, is_async) => format!("EVENT_SUBSCRIBE once={once} async={is_async}"),
        Op::EventUnsubscribe => "EVENT_UNSUBSCRIBE".to_string(),
        Op::CallTemplate(t, argc, _) => format!("CALL_TEMPLATE tmpl#{t} argc={argc}"),
        Op::CallKw(i) => format!("CALL_KW site#{i}"),
        Op::BuildSet(n) => format!("BUILD_SET {n}"),
        Op::BuildDict(n) => format!("BUILD_DICT {n}"),
        Op::BuildDictOver(n, i) => format!("BUILD_DICT_OVER {n} #{i}"),
        Op::DictMerge => "DICT_MERGE".to_string(),
        Op::SeqExtend => "SEQ_EXTEND".to_string(),
        Op::SeqFinish(k) => format!("SEQ_FINISH {k}"),
        Op::PackElems(k) => format!("PACK_ELEMS {k}"),
        Op::BuildEmptyListOf(k) => format!("BUILD_EMPTY_LIST_OF {k}"),
        Op::NewTypeValue(steps) => format!("NEW_TYPE_VALUE {steps}"),
        Op::NewTypeAsBase(i) => format!("NEW_TYPE_AS_BASE name#{i}"),
        Op::ResultInner(ok) => format!("RESULT_INNER {}", if *ok { "ok" } else { "err" }),
        Op::UIntToInt => "UINT_TO_INT".to_string(),
        Op::CopyForAssign => "COPY_FOR_ASSIGN".to_string(),
    }
}
