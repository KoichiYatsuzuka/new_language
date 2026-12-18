// ast_value.rs — Convert Rust AST nodes into Arrow Value::Namespace trees.
//
// `stmts_to_value` is called by the `parse_ar()` built-in.  Every field name
// mirrors what converter.ar and node_utils.ar expect:
//
//  * __type__   — the node-type discriminator (replaces Python's __class__.__name__)
//  * op         — BinOp as operator-string ("+", "==", …); UnaryOp as name ("NEG", …)
//  * branches   — list of (cond, body) Tuple pairs (indexed with [0]/[1])
//  * pairs      — list of (key, value) Tuple pairs (for dict / from-import names)

use std::collections::HashMap;

use crate::ast::{
    BinOp, CallArg, Expr, ExceptHandler, FieldKind, MatchArm, MatchPattern, Param, Stmt,
    TemplateParam, TupleTarget, UnaryOp,
};

use super::value::{NamespaceData, TupleData, Value};

// ---------------------------------------------------------------------------
// Low-level helpers
// ---------------------------------------------------------------------------

fn ns(type_name: &str, fields: Vec<(&str, Value)>) -> Value {
    let mut members = HashMap::new();
    members.insert("__type__".to_string(), Value::str(type_name.to_string()));
    for (k, v) in fields {
        members.insert(k.to_string(), v);
    }
    Value::Namespace(crate::interpreter::value::ShRc::new(NamespaceData { id: Default::default(),
        name: type_name.to_string(),
        members,
        live: None,
    }))
}

/// Wrap two values as a 2-tuple (for branch / pair / variant lists).
fn pair(a: Value, b: Value) -> Value {
    Value::Tuple(crate::interpreter::ShRc::new(TupleData::new(vec![a, b])))
}

fn stmts_list(stmts: &[Stmt]) -> Value {
    Value::List(crate::interpreter::ListRef::new(
        stmts.iter().map(stmt_to_value).collect(),
    ))
}

fn exprs_list(exprs: &[Expr]) -> Value {
    Value::List(crate::interpreter::ListRef::new(
        exprs.iter().map(expr_to_value).collect(),
    ))
}

fn str_list(strings: &[String]) -> Value {
    Value::List(crate::interpreter::ListRef::new(
        strings
            .iter()
            .map(|s| Value::str(s.as_str()))
            .collect(),
    ))
}

fn opt_expr(e: Option<&Expr>) -> Value {
    match e {
        Some(expr) => expr_to_value(expr),
        None => Value::None,
    }
}

fn opt_str(s: &Option<String>) -> Value {
    match s {
        Some(s) => Value::str(s.as_str()),
        None => Value::None,
    }
}

fn opt_stmts(stmts: Option<&Vec<Stmt>>) -> Value {
    match stmts {
        Some(v) => stmts_list(v),
        None => Value::None,
    }
}

fn template_params_list(params: &[TemplateParam]) -> Value {
    Value::List(crate::interpreter::ListRef::new(
        params
            .iter()
            .map(|p| ns("TemplateParam", vec![("name", Value::str(p.name.as_str()))]))
            .collect(),
    ))
}

fn params_list(params: &[Param]) -> Value {
    Value::List(crate::interpreter::ListRef::new(
        params
            .iter()
            .map(|p| {
                ns(
                    "Param",
                    vec![
                        ("name", Value::str(p.name.as_str())),
                        ("mutable", Value::Bool(p.mutable)),
                        ("type_ann", opt_str(&p.type_ann)),
                        ("default", opt_expr(p.default.as_ref())),
                    ],
                )
            })
            .collect(),
    ))
}

fn match_arms_list(arms: &[MatchArm]) -> Value {
    Value::List(crate::interpreter::ListRef::new(
        arms.iter()
            .map(|arm| {
                let pattern = match &arm.pattern {
                    MatchPattern::Case(expr) => {
                        ns("MatchPatternCase", vec![("expr", expr_to_value(expr))])
                    }
                    MatchPattern::IsType(type_name) => ns(
                        "MatchPatternIsType",
                        vec![("type_name", Value::str(type_name.as_str()))],
                    ),
                };
                ns(
                    "MatchArm",
                    vec![
                        ("pattern", pattern),
                        ("body", stmts_list(&arm.body)),
                    ],
                )
            })
            .collect(),
    ))
}

fn binop_str(op: &BinOp) -> Value {
    Value::str(op.as_str().to_string())
}

fn unaryop_str(op: &UnaryOp) -> Value {
    let s = match op {
        UnaryOp::Neg => "NEG",
        UnaryOp::Not => "NOT",
        UnaryOp::BitNot => "BIT_NOT",
    };
    Value::str(s.to_string())
}

/// 列リテラルの要素列を `eval()`/`exec()` のツール用ビューへ落とす。
///
/// ⚠ `*other` は `ExprSpread` で包んで表す（形が読めることを優先。往復はしない）。
fn seq_entries_list(entries: &[crate::ast::SeqEntry]) -> Value {
    Value::List(crate::interpreter::ListRef::new(
        entries
            .iter()
            .map(|e| match e {
                crate::ast::SeqEntry::Item(x) => expr_to_value(x),
                crate::ast::SeqEntry::Spread(x) => {
                    ns("ExprSpread", vec![("expr", expr_to_value(x))])
                }
            })
            .collect(),
    ))
}

fn call_args_list(args: &[CallArg]) -> Value {
    Value::List(crate::interpreter::ListRef::new(
        args.iter()
            .map(|arg| match arg {
                CallArg::Positional(expr) => {
                    ns("CallArgPositional", vec![("expr", expr_to_value(expr))])
                }
                CallArg::Keyword { name, value } => ns(
                    "CallArgKeyword",
                    vec![
                        ("name", Value::str(name.as_str())),
                        ("value", expr_to_value(value)),
                    ],
                ),
                CallArg::Spread(expr) => {
                    ns("CallArgSpread", vec![("expr", expr_to_value(expr))])
                }
                CallArg::KwSpread(expr) => {
                    ns("CallArgKwSpread", vec![("expr", expr_to_value(expr))])
                }
                CallArg::Variadic(exprs) => ns(
                    "CallArgVariadic",
                    vec![("exprs", Value::List(crate::interpreter::ListRef::new(
                        exprs.iter().map(expr_to_value).collect()
                    )))],
                ),
            })
            .collect(),
    ))
}

fn branches_list(branches: &[(Expr, Vec<Stmt>)]) -> Value {
    Value::List(crate::interpreter::ListRef::new(
        branches
            .iter()
            .map(|(cond, body)| pair(expr_to_value(cond), stmts_list(body)))
            .collect(),
    ))
}

fn field_kind_value(kind: &FieldKind) -> Value {
    let name = match kind {
        FieldKind::Mut => "MUT",
        FieldKind::Let => "LET",
        FieldKind::Const => "CONST",
        FieldKind::StaticMut => "STATIC_MUT",
    };
    ns("FieldKind", vec![("name", Value::str(name.to_string()))])
}

fn tuple_targets_list(targets: &[TupleTarget]) -> Value {
    Value::List(crate::interpreter::ListRef::new(
        targets
            .iter()
            .map(|t| match t {
                TupleTarget::Let(name) => {
                    ns("TupleTargetLet", vec![("name", Value::str(name.as_str()))])
                }
                TupleTarget::Mut(name) => {
                    ns("TupleTargetMut", vec![("name", Value::str(name.as_str()))])
                }
                TupleTarget::Wildcard => ns("TupleTargetWildcard", vec![]),
                TupleTarget::Bare(name) => {
                    ns("TupleTargetBare", vec![("name", Value::str(name.as_str()))])
                }
            })
            .collect(),
    ))
}

fn handlers_list(handlers: &[ExceptHandler]) -> Value {
    Value::List(crate::interpreter::ListRef::new(
        handlers
            .iter()
            .map(|h| {
                ns(
                    "ExceptHandler",
                    vec![
                        ("exc_type", opt_str(&h.exc_type)),
                        ("name", opt_str(&h.name)),
                        ("body", stmts_list(&h.body)),
                    ],
                )
            })
            .collect(),
    ))
}

// ---------------------------------------------------------------------------
// Public entry point
// ---------------------------------------------------------------------------

pub fn stmts_to_value(stmts: &[Stmt]) -> Value {
    stmts_list(stmts)
}

// ---------------------------------------------------------------------------
// Statement conversion
// ---------------------------------------------------------------------------

pub(crate) fn stmt_to_value(stmt: &Stmt) -> Value {
    match stmt {
        Stmt::Expr(expr, ..) => ns("StmtExpr", vec![("expr", expr_to_value(expr))]),

        Stmt::Let(name, _, expr, _) => ns(
            "StmtLet",
            vec![
                ("name", Value::str(name.as_str())),
                ("expr", expr_to_value(expr)),
            ],
        ),
        Stmt::Const(name, _, expr, _) => ns(
            "StmtConst",
            vec![
                ("name", Value::str(name.as_str())),
                ("expr", expr_to_value(expr)),
            ],
        ),
        Stmt::Mut(name, _, expr, _) => ns(
            "StmtMut",
            vec![
                ("name", Value::str(name.as_str())),
                ("expr", expr_to_value(expr)),
            ],
        ),
        Stmt::Static(name, expr, _) => ns(
            "StmtStatic",
            vec![
                ("name", Value::str(name.as_str())),
                ("expr", expr_to_value(expr)),
            ],
        ),
        Stmt::LetTuple { targets, value, .. } => ns(
            "StmtLetTuple",
            vec![
                ("targets", tuple_targets_list(targets)),
                ("value", expr_to_value(value)),
            ],
        ),

        Stmt::Assign { name, value, .. } => ns(
            "StmtAssign",
            vec![
                ("name", Value::str(name.as_str())),
                ("value", expr_to_value(value)),
            ],
        ),
        Stmt::AttrAssign { target, value, span: _ } => ns(
            "StmtAttrAssign",
            vec![
                ("target", expr_to_value(target)),
                ("value", expr_to_value(value)),
            ],
        ),
        Stmt::AttrCompoundAssign { target, op, value, span: _ } => ns(
            "StmtAttrCompoundAssign",
            vec![
                ("target", expr_to_value(target)),
                ("op", binop_str(op)),
                ("value", expr_to_value(value)),
            ],
        ),
        Stmt::CompoundAssign { name, op, value, .. } => ns(
            "StmtCompoundAssign",
            vec![
                ("name", Value::str(name.as_str())),
                ("op", binop_str(op)),
                ("value", expr_to_value(value)),
            ],
        ),

        Stmt::If { branches, else_body, span: _ } => ns(
            "StmtIf",
            vec![
                ("branches", branches_list(branches)),
                ("else_body", opt_stmts(else_body.as_ref())),
            ],
        ),
        Stmt::While { cond, body, span: _ } => ns(
            "StmtWhile",
            vec![
                ("cond", expr_to_value(cond)),
                ("body", stmts_list(body)),
            ],
        ),
        Stmt::For { targets, mut_targets, iter, body, span: _ } => ns(
            "StmtFor",
            vec![
                ("targets", str_list(targets)),
                ("mut_targets", Value::Bool(*mut_targets)),
                ("iter", expr_to_value(iter)),
                ("body", stmts_list(body)),
            ],
        ),
        Stmt::Match { subject, arms, .. } => ns(
            "StmtMatch",
            vec![
                ("subject", expr_to_value(subject)),
                ("arms", match_arms_list(arms)),
            ],
        ),
        Stmt::Block(stmts) => ns("StmtBlock", vec![("stmts", stmts_list(stmts))]),

        Stmt::Return(e, _) => ns("StmtReturn", vec![("expr", opt_expr(e.as_ref()))]),
        Stmt::Break(_) => ns("StmtBreak", vec![]),
        Stmt::Continue(_) => ns("StmtContinue", vec![]),
        Stmt::Pass => ns("StmtPass", vec![]),

        Stmt::BlockReturn(expr, _) => {
            ns("StmtBlockReturn", vec![("expr", expr_to_value(expr))])
        }
        Stmt::LoopYield(expr, _) => ns("StmtLoopYield", vec![("expr", expr_to_value(expr))]),
        Stmt::Yield(expr, _) => ns("StmtYield", vec![("expr", expr_to_value(expr))]),
        Stmt::Freeze(name, _) => ns("StmtFreeze", vec![("name", Value::str(name.as_str()))]),

        Stmt::FnDef {
            name,
            template_params,
            params,
            return_type,
            body,
            is_abstract,
            is_static,
            is_class_method,
            decorators,
            ..
        } => ns(
            "StmtFnDef",
            vec![
                ("name", Value::str(name.as_str())),
                ("template_params", template_params_list(template_params)),
                ("params", params_list(params)),
                ("return_type", opt_str(return_type)),
                ("body", stmts_list(body)),
                ("is_abstract", Value::Bool(*is_abstract)),
                ("is_static", Value::Bool(*is_static)),
                ("is_class_method", Value::Bool(*is_class_method)),
                ("decorators", exprs_list(decorators)),
            ],
        ),
        Stmt::GenDef {
            name,
            template_params,
            params,
            yield_type,
            body,
            ..
        } => ns(
            "StmtGenDef",
            vec![
                ("name", Value::str(name.as_str())),
                ("template_params", template_params_list(template_params)),
                ("params", params_list(params)),
                ("yield_type", opt_str(yield_type)),
                ("body", stmts_list(body)),
            ],
        ),
        // ⚠ `base_args`（基底 trait の具体型引数・タスク 9.9）は**公開しない**。
        //   `parse_ar` が返す形はメタ関数から見える API なので、静的検査の内部事情で
        //   フィールドを増やさない。必要になったらそのとき足す。
        Stmt::ClassDef { src: _,
            name,
            template_params,
            bases,
            base_args: _,
            decorators,
            body,
        } => ns(
            "StmtClassDef",
            vec![
                ("name", Value::str(name.as_str())),
                ("template_params", template_params_list(template_params)),
                ("bases", str_list(bases)),
                ("decorators", exprs_list(decorators)),
                ("body", stmts_list(body)),
            ],
        ),
        Stmt::TraitDef { src: _,
            name,
            template_params,
            body,
        } => ns(
            "StmtTraitDef",
            vec![
                ("name", Value::str(name.as_str())),
                ("template_params", template_params_list(template_params)),
                ("body", stmts_list(body)),
            ],
        ),
        Stmt::ProtocolDef { name, template_params, body } => ns(
            "StmtProtocolDef",
            vec![
                ("name", Value::str(name.as_str())),
                ("template_params", template_params_list(template_params)),
                ("body", stmts_list(body)),
            ],
        ),
        Stmt::Field {
            name,
            kind,
            type_ann,
            default,
            ..
        } => ns(
            "StmtField",
            vec![
                ("name", Value::str(name.as_str())),
                ("kind", field_kind_value(kind)),
                ("type_ann", Value::str(type_ann.as_str())),
                ("default", opt_expr(default.as_ref())),
            ],
        ),
        // ⚠ メタ関数と `quote` も AST 値として見せる（`parse_ar` の消費者が
        //   「知らない `__type__`」で落ちないように）。`code:` の中身はトークン列
        //   なので、行数だけを見せる（値としては再構成できない）。
        Stmt::MetaDecorated { decorators, spans: _, target } => ns(
            "StmtMetaDecorated",
            vec![
                ("decorators", exprs_list(decorators)),
                ("target", stmt_to_value(target)),
            ],
        ),
        Stmt::MetaFnDef { name, params, return_type, body, is_placing } => ns(
            "StmtMetaFnDef",
            vec![
                ("name", Value::str(name.as_str())),
                ("params", params_list(params)),
                ("return_type", opt_str(return_type)),
                ("body", stmts_list(body)),
                ("is_placing", Value::Bool(*is_placing)),
            ],
        ),
        Stmt::Quote(e) => ns("StmtQuote", vec![("value", expr_to_value(e))]),
        Stmt::NewTypeDef { name, original } => ns(
            "StmtNewTypeDef",
            vec![
                ("name", Value::str(name.as_str())),
                ("original", Value::str(original.as_str())),
            ],
        ),
        Stmt::EnumDef { src: _, name, variants, .. } => {
            let variants_val = Value::List(crate::interpreter::ListRef::new(
                variants
                    .iter()
                    .map(|(vname, vval)| {
                        pair(
                            Value::str(vname.as_str()),
                            vval.as_ref().map(expr_to_value).unwrap_or(Value::None),
                        )
                    })
                    .collect(),
            ));
            ns(
                "StmtEnumDef",
                vec![
                    ("name", Value::str(name.as_str())),
                    ("variants", variants_val),
                ],
            )
        }
        Stmt::Try {
            body,
            handlers,
            finally_body,
            span: _,
        } => ns(
            "StmtTry",
            vec![
                ("body", stmts_list(body)),
                ("handlers", handlers_list(handlers)),
                ("finally_body", opt_stmts(finally_body.as_ref())),
            ],
        ),
        Stmt::Raise { exc, .. } => ns("StmtRaise", vec![("exc", opt_expr(exc.as_ref()))]),

        Stmt::Import {
            lang,
            module,
            alias,
            ..
        } => ns(
            "StmtImport",
            vec![
                ("lang", Value::str(lang.as_str())),
                ("module", str_list(module)),
                ("alias", opt_str(alias)),
            ],
        ),
        Stmt::FromImport {
            lang,
            module,
            names,
            ..
        } => {
            let names_val = Value::List(crate::interpreter::ListRef::new(
                names
                    .iter()
                    .map(|(nm, al)| pair(Value::str(nm.as_str()), opt_str(al)))
                    .collect(),
            ));
            ns(
                "StmtFromImport",
                vec![
                    ("lang", Value::str(lang.as_str())),
                    ("module", str_list(module)),
                    ("names", names_val),
                ],
            )
        }
        Stmt::AsyncAssign {
            target,
            return_type,
            stmts,
        } => ns(
            "StmtAsyncAssign",
            vec![
                ("target", Value::str(target.as_str())),
                ("return_type", opt_str(return_type)),
                ("stmts", stmts_list(stmts)),
            ],
        ),

        Stmt::BreakPoint { .. } => ns("StmtBreakPoint", vec![]),
        Stmt::DebugLet(name, expr) => ns(
            "StmtDebugLet",
            vec![
                ("name", Value::str(name.as_str())),
                ("expr", expr_to_value(expr)),
            ],
        ),

        Stmt::EventSubscribe { source, handler, is_once, is_async, .. } => ns(
            "StmtEventSubscribe",
            vec![
                ("source", expr_to_value(source)),
                ("handler", expr_to_value(handler)),
                ("is_once", Value::Bool(*is_once)),
                ("is_async", Value::Bool(*is_async)),
            ],
        ),
        Stmt::EventUnsubscribe { source, handler, .. } => ns(
            "StmtEventUnsubscribe",
            vec![
                ("source", expr_to_value(source)),
                ("handler", expr_to_value(handler)),
            ],
        ),
    }
}

// ---------------------------------------------------------------------------
// Expression conversion
// ---------------------------------------------------------------------------

fn expr_to_value(expr: &Expr) -> Value {
    match expr {
        Expr::Int(v) => ns("ExprInt", vec![("value", Value::Int(*v))]),
        Expr::Float(v) | Expr::ImaginaryLit(v) => {
            ns("ExprFloat", vec![("value", Value::Float(*v))])
        }
        // v は既に SharedText。clone は参照カウント加算のみで確保しない（#15）。
        Expr::Str(v) => ns("ExprStr", vec![("value", Value::Str(v.clone()))]),
        Expr::Bool(v) => ns("ExprBool", vec![("value", Value::Bool(*v))]),
        Expr::None => ns("ExprNone", vec![]),
        Expr::Undefined => ns("ExprUndefined", vec![]),
        // 解決状態（`res`）は AST 値としては見せない（parse_ar は実行時に新規パースするので常に未解決）。
        Expr::CodeBlock(lines) => ns(
            "ExprCodeBlock",
            vec![
                ("line_count", Value::Int(lines.len() as i64)),
                (
                    "splice_count",
                    Value::Int(
                        lines
                            .iter()
                            .flat_map(|l| l.pieces.iter())
                            .filter(|p| matches!(p, crate::ast::CodePiece::Splice(_)))
                            .count() as i64,
                    ),
                ),
            ],
        ),
        Expr::Ident { name, .. } => {
            ns("ExprIdent", vec![("name", Value::str(name.as_str()))])
        }

        Expr::List(elements, _) => ns("ExprList", vec![("elements", seq_entries_list(elements))]),
        Expr::Dict(entries, _) => {
            // ⚠ `**other` は「キーが `None`」の組で表す（`eval()`/`exec()` のツール用
            //   ビューなので、往復できることより形が読めることを優先する）。
            let pairs_val = Value::List(crate::interpreter::ListRef::new(
                entries
                    .iter()
                    .map(|e| match e {
                        crate::ast::DictEntry::Pair(k, v) => {
                            pair(expr_to_value(k), expr_to_value(v))
                        }
                        crate::ast::DictEntry::Spread(src) => {
                            pair(Value::None, expr_to_value(src))
                        }
                    })
                    .collect(),
            ));
            ns("ExprDict", vec![("pairs", pairs_val)])
        }
        Expr::Tuple(elements) => ns("ExprTuple", vec![("elements", seq_entries_list(elements))]),
        Expr::Set(elements) => ns("ExprSet", vec![("elements", seq_entries_list(elements))]),

        Expr::BinOp { op, left, right, .. } => ns(
            "ExprBinOp",
            vec![
                ("op", binop_str(op)),
                ("left", expr_to_value(left)),
                ("right", expr_to_value(right)),
            ],
        ),
        Expr::MetaInfo(target) => {
            ns("ExprMetaInfo", vec![("target", expr_to_value(target))])
        }
        Expr::UnaryOp { op, operand } => ns(
            "ExprUnaryOp",
            vec![
                ("op", unaryop_str(op)),
                ("operand", expr_to_value(operand)),
            ],
        ),
        Expr::Call { func, args, .. } => ns(
            "ExprCall",
            vec![
                ("func", expr_to_value(func)),
                ("args", call_args_list(args)),
            ],
        ),

        Expr::Attr { object, attr, .. } => ns(
            "ExprAttr",
            vec![
                ("object", expr_to_value(object)),
                ("attr", Value::str(attr.as_str())),
            ],
        ),
        Expr::TraitAccess {
            object, attr, ..
        } => ns(
            "ExprTraitAccess",
            vec![
                ("object", expr_to_value(object)),
                ("attr", Value::str(attr.as_str())),
            ],
        ),
        Expr::Subscript { object, index, .. } => ns(
            "ExprSubscript",
            vec![
                ("object", expr_to_value(object)),
                ("index", expr_to_value(index)),
            ],
        ),
        Expr::Slice { begin, end, step } => ns(
            "ExprSlice",
            vec![
                ("begin", begin.as_deref().map(expr_to_value).unwrap_or(Value::None)),
                ("end", end.as_deref().map(expr_to_value).unwrap_or(Value::None)),
                ("step", step.as_deref().map(expr_to_value).unwrap_or(Value::None)),
            ],
        ),
        Expr::TemplateInstantiate { base, type_args } => ns(
            "ExprTemplateInstantiate",
            vec![
                ("base", expr_to_value(base)),
                ("type_args", str_list(type_args)),
            ],
        ),
        Expr::IsType {
            expr,
            negated,
            type_name,
            ..
        } => ns(
            "ExprIsType",
            vec![
                ("expr", expr_to_value(expr)),
                ("negated", Value::Bool(*negated)),
                ("type_name", Value::str(type_name.as_str())),
            ],
        ),
        Expr::Cast { object, type_name, .. } => ns(
            "ExprCast",
            vec![
                ("object", expr_to_value(object)),
                ("type_name", Value::str(type_name.as_str())),
            ],
        ),

        Expr::Block { stmts, .. } => ns("ExprBlock", vec![("stmts", stmts_list(stmts))]),
        Expr::IfExpr {
            branches,
            else_body,
            ..
        } => ns(
            "ExprIfExpr",
            vec![
                ("branches", branches_list(branches)),
                ("else_body", opt_stmts(else_body.as_ref())),
            ],
        ),
        Expr::ForExpr {
            targets,
            iter,
            body,
            ..
        } => ns(
            "ExprForExpr",
            vec![
                ("target", str_list(targets)),
                ("iter", expr_to_value(iter)),
                ("body", stmts_list(body)),
            ],
        ),
        Expr::WhileExpr { cond, body, .. } => ns(
            "ExprWhileExpr",
            vec![
                ("cond", expr_to_value(cond)),
                ("body", stmts_list(body)),
            ],
        ),
        Expr::MatchExpr { subject, arms, .. } => ns(
            "ExprMatchExpr",
            vec![
                ("subject", expr_to_value(subject)),
                ("arms", match_arms_list(arms)),
            ],
        ),

        Expr::DebugVar(name) => ns("ExprDebugVar", vec![("name", Value::str(name.as_str()))]),
        Expr::LocalVar(name) => ns("ExprLocalVar", vec![("name", Value::str(name.as_str()))]),
        Expr::MustBe { expr, guard_type, .. } => ns(
            "ExprMustBe",
            vec![
                ("expr", expr_to_value(expr)),
                ("guard_type", Value::str(guard_type.as_str())),
            ],
        ),
    }
}
