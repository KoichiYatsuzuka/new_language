// stmt/check.rs — 文の静的型検査の中核: check_stmts / check_stmt。

use {
    crate::ast::{BinOp, Expr, FieldKind, MatchArm, MatchPattern, Param, Stmt, TupleTarget},
    crate::token::Span,
    crate::type_check::errors::{AnnotationError, DefinitionError, MutabilityError, OperationError, StaticTypeError, StaticTypeWarning, TypeErrorKind, TypeWarningKind},
    crate::type_check::decorator::DecoratorTarget,
    crate::type_check::types::{ClosedModule, InferredType},
    crate::type_check::state::JumpFrame,
    crate::type_check::BinOperandKind,
    crate::type_check::TypeChecker,
};

mod branches;
mod assign;
mod functions;
mod field_init;
mod field_types;
mod bindings;
mod fallthrough;
mod jumps;
mod definitions;
mod exceptions;
mod imports;
mod loops;

pub(crate) use imports::closed_module;
pub(in crate::type_check) use loops::ForHead;

impl TypeChecker {
    /// クラス・trait の本体のメソッド `name` の検査 `f` を走らせ、trait の既定のメソッドの本体のエラーを 1 回だけにする
    /// （open_bugs.md #33）。
    ///
    /// 既定のメソッドの本体は、trait の本体（`self` は trait の型）と、実装するクラスごとの 2 つの写し（`T::m` と `m`・
    /// `inject_trait_default_methods`）で検査する。写しは元と同じ位置を持つので、同じ種類・位置の診断は最初の 1 件だけ残す
    /// （以前は写しの数だけ並んだ）。クラスが自分で書いたメソッドは位置が違うので、まとめる対象にならない。
    /// ⚠ 写しの検査は省けない: クラスごとの型の注釈（コードを作る元）を焼く。
    fn with_trait_body_dedup(&mut self, name: &str, src: &Option<crate::ast::SrcRange>, f: impl FnOnce(&mut Self)) {
        if !self.state.in_class_body() {
            return f(self);
        }
        let mark = self.diags.mark();
        let copy = src.as_ref().is_some_and(|s| self.state.home_copies.iter().any(|h| h.same_place(s)));
        let outer = std::mem::replace(&mut self.state.in_home_copy, copy);
        f(self);
        self.state.in_home_copy = outer;
        let add = self.state.in_trait_body || name.contains("::");
        self.diags.merge_trait_body(mark, &mut self.trait_body_reported, add);
    }

    /// 文のスライスを順に型検査する。
    pub(crate) fn check_stmts(&mut self, stmts: &[Stmt]) {
        let mut group_end = 0;
        for (i, stmt) in stmts.iter().enumerate() {
            // 間に文を挟まずに続く `fn` / `gen` の定義は 1 つの組（name_scope_plan.md のフェーズ 3・3-2）。
            // 組の名前とシグネチャを、最初の定義より前に全部宣言しておく（組の中の前方参照・相互再帰を通す）。
            if i >= group_end && !self.state.in_class_body() {
                let len = crate::decl_names::fn_group_len(&stmts[i..]);
                group_end = i + len;
                if len >= 2 {
                    self.predeclare_fn_group(&stmts[i..group_end]);
                }
            }
            self.check_stmt(stmt);
        }
        // 同じブロックの同名の `fn` が実引数で見分けられるか（known_bugs.md #67）。⚠ デコレータを掛けた後の型で比べるので、文を検査した後で見る
        self.check_overload_groups(stmts);
    }

    /// 組（`decl_names::fn_group_len`）の関数の名前とシグネチャを先に宣言する。各定義の検査（`check_fn_def` / `check_gen_def`）は
    /// `group_predeclared` に残った名前の宣言を飛ばす（同じスコープに 2 回積まない）。
    /// ⚠ 組の外の名前は今までどおり定義の時点のスコープで引く（D-1 = (a)）。
    fn predeclare_fn_group(&mut self, group: &[Stmt]) {
        for st in group {
            let (name, params, ret, decorated) = match st {
                Stmt::FnDef { name, params, return_type, template_params, decorators, .. } if template_params.is_empty() => (
                    name,
                    params,
                    return_type.as_deref().and_then(InferredType::from_ann).map(|t| self.registry.resolve_protocol_ann(t)),
                    !decorators.is_empty(),
                ),
                Stmt::GenDef { name, params, yield_type, template_params, .. } if template_params.is_empty() => (
                    name,
                    params,
                    yield_type
                        .as_deref()
                        .and_then(InferredType::from_ann)
                        .map(|t| InferredType::IteratorOf(Box::new(self.registry.resolve_protocol_ann(t)))),
                    false,
                ),
                Stmt::FnDef { name, .. } | Stmt::GenDef { name, .. } => {
                    if self.state.scope_depth() > 0 {
                        self.state.declare_local_template(name);
                    }
                    self.group_predeclared.push(name.clone());
                    continue;
                }
                _ => continue,
            };
            if self.state.in_deferred_body() {
                let sig = crate::type_check::types::FnSig { decorated, ..self.resolve_self_in_sig(self.registry.sig_of(params, ret)) };
                self.state.declare_local_fn(name.clone(), sig);
            }
            self.group_predeclared.push(name.clone());
        }
        for name in self.group_predeclared.clone() {
            let ty = self.fn_value_type(&name).unwrap_or(InferredType::Unresolved);
            self.declare(name, ty, false);
        }
    }

    /// 単一の文を型検査する。変数宣言・代入・制御構文・定義文・例外処理・import を網羅する。
    ///
    /// ⚠ 検査の間は**今の文の位置**を控える（フェーズ10 10-17）。位置を持たないエラーのうち、推論中の式の
    ///   錨（`expr_anchor`）が無いもの（推論が終わってから出す `let z: str = s` の不一致など）はこの位置で
    ///   報告する（`report_error`）。位置を持たない文（`pass` など）は外側の文の位置を引き継ぐ。
    pub(crate) fn check_stmt(&mut self, stmt: &Stmt) {
        // 式文は式そのものの位置（呼び出しの `(` など）を先に使い、無ければ文の位置（open_bugs.md #78 で足した）。
        let here = match stmt {
            Stmt::Expr(e, ..) => e.own_span().or_else(|| stmt.position()),
            _ => stmt.position(),
        };
        let outer = match here {
            Some(p) => self.stmt_pos.replace(p.clone()),
            None => self.stmt_pos.clone(),
        };
        // 式の中の文（`if` 式の本体など）は外側の式の錨を引き継がない（diagnostic_position_plan.md の 2-1）。
        let outer_anchor = self.expr_anchor.take();
        // 束縛の記録に付ける位置（`bind_pos` の doc）。`Stmt::position` だけを見る。
        // 記録しない検査（CLI）では張り替えない。
        let outer_bind = match (self.bindings.is_some(), stmt.position()) {
            (true, Some(p)) => Some(self.bind_pos.replace(p.clone())),
            _ => None,
        };
        self.check_stmt_inner(stmt);
        if let Some(prev) = outer_bind {
            self.bind_pos = prev;
        }
        self.stmt_pos = outer;
        self.expr_anchor = outer_anchor;
    }

    fn check_stmt_inner(&mut self, stmt: &Stmt) {
        match stmt {
            // --- 変数宣言 ---
            // Let / Const は不変、Mut は可変。それ以外のロジックは共通。
            Stmt::Let(name, type_ann, expr, _) | Stmt::Const(name, type_ann, expr, _) => {
                self.check_var_decl(name, type_ann.as_deref(), expr, stmt, false);
            }
            Stmt::Mut(name, type_ann, expr, _) => {
                self.check_var_decl(name, type_ann.as_deref(), expr, stmt, true);
            }
            Stmt::Static(name, type_ann, expr, span, _) => {
                self.check_static_place(name, span);
                self.check_var_decl(name, type_ann.as_deref(), expr, stmt, true);
            }
            Stmt::LetTuple {
                targets,
                value,
                span,
            } => self.check_let_tuple(targets, value, span),

            // --- 代入 ---
            Stmt::Assign { name, value, span, .. } => self.check_assign(name, value, span),
            Stmt::CompoundAssign { name, op, value, span, node_id, .. } => {
                self.check_compound_assign_stmt(name, op, value, span, *node_id);
            }
            // 可変性・アクセス制御の検査は通常・複合で同一。
            // ⚠ **フィールドの型検査の仕方が違う**（0-2）。複合代入で格納されるのは
            //    `v` ではなく `f <op> v` の結果で、その型は二項演算の規則で決まる。
            //    `v` をそのままフィールド型と突き合わせると嘘の判定になる。
            //    ⇒ タスク 5.1 で**二段検査**（D-8）に置き換えた。以前はここで
            //      検査を**丸ごと省いて**いたので `c.n += "s"` が実行時まで判らなかった
            //      （検体 `F2`）。
            Stmt::AttrAssign { target, value, span: _ } => {
                self.check_attr_assign(target, value, None);
            }
            Stmt::AttrCompoundAssign { target, op, value, span: _ } => {
                self.check_attr_assign(target, value, Some(op));
            }

            // --- 式文 ---
            // ⚠ 結果を捨てる文なので型義務は無い。
            Stmt::Expr(expr, ..) => {
                self.walk(expr);
            }

            // --- 制御構文 ---
            Stmt::If {
                branches,
                else_body,
                span: _,
            } => self.check_if(branches, else_body),
            Stmt::Match { subject, arms, .. } => self.check_match(subject, arms),
            Stmt::While { cond, body, .. } => self.check_while(cond, body),
            Stmt::For { targets, mut_targets, iter, body, .. } => self.check_for(targets, *mut_targets, iter, body),
            Stmt::Block(body) => {
                self.push_scope();
                self.with_jump_frame(JumpFrame::BlockStmt, |c| c.check_stmts(body));
                self.pop_scope();
            }

            // --- 関数定義 ---
            Stmt::FnDef { name, params, return_type, body, decorators, template_params, dep, src, .. } => {
                self.hold_method_instance(name, |c| {
                    c.with_trait_body_dedup(name, src, |c| {
                        c.check_fn_def(name, params, return_type.as_deref(), body, decorators, template_params, dep.as_deref())
                    })
                });
            }

            // --- クラス・trait 定義 ---
            Stmt::ClassDef { name, bases, body, decorators, template_params, .. } => {
                let outer = std::mem::replace(&mut self.state.home_copies, crate::trait_home::copies(bases, body));
                self.check_class_def(name, body, decorators, template_params);
                self.state.home_copies = outer;
            }
            Stmt::TraitDef { name, template_params, body, .. } => self.check_trait_def(name, template_params, body),
            Stmt::ProtocolDef { name, template_params, body } => {
                self.check_protocol_conditions(name, template_params, body);
                self.check_overload_groups(body);
                // プロトコルは型値としてスコープに登録する（インスタンス化試行を検出するため）
                self.declare(
                    name.clone(),
                    InferredType::TypeValOf(Box::new(InferredType::Protocol(name.clone(), Vec::new()))),
                    false,
                );
                // collect_fn_sigs で already registered in known_protocols
            }

            // --- ジャンプ文 ---
            Stmt::Return(expr, _) => self.check_return(stmt, expr.as_ref()),
            Stmt::BlockReturn(expr, span) => self.check_block_return(stmt, expr, span),
            // ⚠ `loop_yield` は `for`/`while` 式のものでジェネレータとは別物。制限しない。
            Stmt::LoopYield(expr, _) => self.check_loop_yield(stmt, expr),
            Stmt::Yield(expr, _) => self.check_yield(expr),

            // --- クラスフィールド宣言 ---
            Stmt::Field { name, kind, type_ann, default, .. } => {
                self.check_field_decl(name, kind, type_ann, default.as_ref());
            }

            // --- ジェネレータ関数定義 ---
            Stmt::GenDef {
                name,
                template_params,
                params,
                yield_type,
                body,
                src,
                ..
            } => self.hold_method_instance(name, |c| {
                c.with_trait_body_dedup(name, src, |c| c.check_gen_def(name, template_params, params, yield_type.as_deref(), body))
            }),

            Stmt::MetaFnDef { name, return_type, is_placing, .. } => {
                crate::type_check::meta_bodies::declare_meta_fn(self, name, return_type.as_deref(), *is_placing);
            }
            Stmt::Quote(expr, _) => crate::type_check::meta_bodies::check_quote(self, expr),
            Stmt::TagDef { .. } => unreachable!("{}", crate::dep_syntax::not_lowered()),
            // ⚠ `!装飾子` は**包みなので透かして対象を検査する**。透かさないと
            //   装飾された宣言だけが型検査から抜け落ち、退行が緑のまま通る。
            //   装飾子式そのものの検査（メタ関数かどうか）は展開器（2-0）の仕事。
            Stmt::MetaDecorated { target, .. } => self.check_stmt(target),

            // --- new_type 定義 ---
            Stmt::NewTypeDef { name, .. } => self.declare_type_name(name),

            // --- enum 定義 ---
            Stmt::EnumDef { name, variants, .. } => self.check_enum_def(name, variants),

            // --- 副作用のない文 ---
            // `break` / `continue` はループの中だけ（open_bugs.md #34）
            Stmt::Break(_) | Stmt::Continue(_) => self.check_jump_place(stmt),
            Stmt::Pass | Stmt::BreakPoint { .. } | Stmt::DebugLet(..) => {}

            // ⚠ `freeze x` は**再束縛だけ**を禁じる（タスク 7.2・検体 `Z7`）。
            //    `examples/basics/variable.ar` が
            //    `# temp = 0  # would be StaticTypeError after freeze` と仕様を明記している。
            // ⚠⚠ `freeze x` は **`mut` を `let` へ降格**する（タスク 9.2・利用者の決定）。
            //    再束縛だけでなく `x.append(..)` / `x[0] = ..` / `x.f = ..` も
            //    `let` と同じ規則で弾かれるようになる。
            Stmt::Freeze(name, _) => {
                // Python のオブジェクトは `let` へ降格できない（D-3・1-2）
                if let Some(ty) = self.lookup(name).map(|i| i.ty.clone()) {
                    self.require_mut_for_python_object(name, "freeze", &ty);
                }
                self.state.freeze_var(name)
            }

            // --- 例外処理 ---
            Stmt::Try { body, handlers, finally_body, .. } => self.check_try(body, handlers, finally_body.as_deref()),
            Stmt::Raise { exc, span } => self.check_raise(exc.as_ref(), span),

            // --- import ---
            //
            // ⚠ 束縛は AST の `bind`（パーサが決める・CPython 準拠・2026-10-02）。`import a.b.c` は
            //   **パッケージ `a`** を束縛し、その型はパッケージのメンバーと子モジュールから組み立てる
            //   （`namespace_type`）。`bind: None` は束縛しない文（パッケージの連鎖を読み込むために
            //   パーサが足した文）で、メンバーの型を控えるだけ。
            Stmt::Import { lang, module, body, bind, origin, .. } => {
                self.check_import(lang, module, body, bind.as_ref(), origin);
            }

            Stmt::FromImport { lang, module, names, body, origin, .. } => {
                self.check_from_import(lang, module, names, body, origin);
            }

            // タスクの本体はブロック式と同じく、`->T` を `block_return` の照合先として積む（open_bugs.md の #42。以前は
            // 積まず、`m <- async ->int: block_return "s"` が通って `m.results` に `'s'` が入った）
            Stmt::AsyncAssign { stmts, return_type, .. } => {
                let ann = self.ann_or_none(return_type);
                // タスクの本体は別のスレッドで走るので、外のループ・関数へは跳べない（仕切り・open_bugs.md #34）
                self.with_jump_frame(JumpFrame::Fn, |c| {
                    c.with_block_expr(ann, |c| {
                        c.push_scope();
                        c.check_stmts(stmts);
                        c.pop_scope();
                    })
                });
            }

            Stmt::EventSubscribe { .. } | Stmt::EventUnsubscribe { .. } => {
                // イベント購読/解除文: 現時点では型チェックをスキップ
            }
        }
    }
}

