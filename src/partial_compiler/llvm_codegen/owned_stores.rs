// llvm_codegen/owned_stores.rs — 作りたての子をフィールドへ番地のまま移す格納（object_memory_plan.md 3-10 の ⅸ）。
//
// `p.c = C(..)` を、子をアリーナに積まずに作り（3-10 の ⅰ・`owned_built`）、親の塊の欄へ番地のまま移す。当てはまるのは:
// - `p` が番地で持つ `mut` のローカル（3-10 の ⅱ）か、番地で受け取る `mut` 仮引数（3-10 の ⅶ）
// - `c` が欄を持つクラスの `mut` の子のインスタンスの欄（[`GenCtx::child_field_class`]）で、`C` はその宣言のクラスそのもの（`__copy__` を
//   持たない）
// - 値が位置引数だけの `C(..)` か、`C` を持っている番地で返す関数の呼び出し（3-10 の ⅳ）。どちらも作りたてで、誰とも共有していない
//   （今までの道の `copy_for_store` も写さない）。⚠ 変数の値（`p.c = q`）は写すので、参照を足して移すだけでは済まない（対象外）
//
// 出すコード:
// - 速い道: 親の塊が取れ（番地で持つローカルは置き場の番地。`mut` 仮引数は誤りが積まれていれば空になる置き場 `%_ip_p`）、子を番地で
//   作れ、親の不変の印が倒れて欄の初期化の印が立ち（欄の可変の印は生成コードが書かないので、初期化済みの `mut` の欄だけ）、親の
//   管理用の語に書き・読みの借用の印と共有中の印が無いとき: 欄の古い子の番地を読み、新しい子の番地を書き（子の参照を欄へ移す・足さない）、
//   一時の置き場を空にし、古い子の参照を手放す（最後の参照なら `CB_OBJ_RC_SLOW` が放す）。VM の格納（`store_field_checked`）と同じ結果
// - 外れた道: 子の参照をアリーナへ移したハンドル（今までの道で作ったならそのハンドル）を、親のハンドルへ今までの格納
//   （`CB_ASSIGN_ATTR_FRESH`）で入れる。道の中で積んだハンドルは巻き戻す（格納が値を取り出すので残す値は無い）
// - 共有中の親は、格納した値に共有中の印を立てる必要があるので今までの道（`InstWriteGuard` が立てる）。不変の印・未初期化の欄も
//   今までの道（同じ誤り）
//
// 子の番地を覚えた置き場は、格納の後で新しい子（速い道）か空（外れた道）にする: 番地で持つローカルの `child_block_slots`（3-10 の ⅵ）と、
// `mut` 仮引数の `ap_vars`（3-10 の ⅶ）。番地で持つ `mut` のローカルを番地で受け取る `mut` 仮引数へ渡した呼び出しの後も、呼ばれた側が
// 子を差し替えうるので、そのローカルの子の置き場を空にする（[`GenCtx::forget_passed_children`]）。

use crate::ast::{CallArg, Expr};
use crate::interpreter::value::owned_addr::HeapKind;
use std::collections::HashMap;
use super::*;

impl<'a> GenCtx<'a> {
    /// `class.c` へ `ctor(..)` を作りたてのまま移せるか（このファイルの先頭の条件・走査の判定）。`decls` は本体の宣言の数（`ctor` が
    /// ローカルの名前なら外す）。
    ///
    /// 例: `class Body: mut pos: Vec3 ..` の `child_store_ok("Body", "pos", "Vec3", ..)` は真
    pub(super) fn child_store_ok(&self, class: &str, c: &str, ctor: &str, decls: &HashMap<String, usize>) -> bool {
        let Some(cc) = self.child_field_class(class, c) else { return false };
        !decls.contains_key(ctor) && self.child_store_field(class, c, &cc) && self.produces_class(ctor, &cc)
    }

    /// 走査の格納 `p.c = f(..)`（`p` のクラス `class`）が候補の条件を満たす使い方か: `mutable`（`mut` の変数・仮引数）で作りたての子を
    /// 移せる格納（[`Self::child_store_ok`]）か、`c` が番地から読み書きする数のフィールド（関数の結果を書く・3-10 の ⅱ と同じ）。
    pub(super) fn store_use_ok(&self, class: &str, c: &str, ctor: &str, decls: &HashMap<String, usize>, mutable: bool) -> bool {
        (mutable && self.child_store_ok(class, c, ctor, decls)) || self.num_field_readable(class, c)
    }

    /// `class.c`（子のクラス `cc`）が、作りたての子を移せる欄か: `mut` の欄で、`cc` が `__copy__` を持たない。
    fn child_store_field(&self, class: &str, c: &str, cc: &str) -> bool {
        let mutable = self
            .slot_classes
            .get(class)
            .is_some_and(|sc| sc.fields.iter().any(|(n, m)| n == c && *m));
        mutable && !self.copy_hook_classes.contains(cc)
    }

    /// 名前 `f` の呼び出しが `cc` の作りたての値を作るか（`cc` の生成か、`cc` を持っている番地で返す関数・3-10 の ⅳ）。
    fn produces_class(&self, f: &str, cc: &str) -> bool {
        f == cc || self.owned_ret_fns.get(f).is_some_and(|rc| rc == cc)
    }

    /// `object.attr = value` を作りたての子を欄へ移す格納として出す（このファイルの先頭）。当てはまらなければ何も出さずに `false`
    /// （呼ぶ側が今までの道を使う）。
    pub(super) fn gen_owned_child_store(&mut self, object: &Expr, attr: &str, value: &Expr) -> bool {
        if self.typed_mode || self.blk_mode || self.terminated {
            return false;
        }
        let Some(name) = ident_name(object).map(str::to_string) else { return false };
        // 親: 番地で持つ `mut` のローカルか、番地で受け取る `mut` 仮引数
        let (pclass, local) = match self.addr_local_of(object) {
            Some(al) if !al.is_let => (al.class.clone(), Some(al)),
            Some(_) => return false,
            None => match self.mut_addr_param_of(object) {
                Some(c) => (c, None),
                None => return false,
            },
        };
        let Some(cc) = self.child_field_class(&pclass, attr) else { return false };
        if !self.child_store_field(&pclass, attr, &cc) {
            return false;
        }
        let Expr::Call { func, args, .. } = value else { return false };
        let ctor_ok = args.iter().all(|a| matches!(a, CallArg::Positional(_)))
            && ident_name(func).is_some_and(|f| self.produces_class(f, &cc));
        if !ctor_ok {
            return false;
        }
        let Some((idx, offset)) = self.inst_slot_of(&pclass, attr, &cc) else { return false };
        // ここから先は `false` を返さない。値を先に評価し、受け手を後に読む（VM と同じ順・known_bugs.md #70）
        let key = &**func as *const Expr as usize;
        self.owned_build_for.insert(key);
        let (v, vt) = self.gen_expr(value);
        self.owned_build_for.remove(&key);
        let (p, real, h) = match &local {
            Some(al) => {
                let (p, h) = self.load_addr_local(al);
                (p.clone(), p, h)
            }
            None => self.addr_param_src(&name).expect("a registered parameter"),
        };
        let cache = match &local {
            Some(_) if self.addr_local_children.get(&name).is_some_and(|cs| cs.iter().any(|c| c == attr)) => {
                Some(self.child_block_slot(&name, attr))
            }
            Some(_) => None,
            // 後で読む所が同じ置き場を使うよう、無ければ作る（入口で空）
            None => self.mut_param_child_slot(&name, attr, &cc),
        };
        let Some((blk, tmp)) = self.owned_built.get(&v).cloned() else {
            // 子を今までの道で作った（番地で作らない生成）: 親のハンドルへ今までの格納（作りたての値は写さない）
            if !self.terminated {
                let ph = self.owned_inst_handle(&real, &h);
                self.emit_attr_assign_typed(&ph, attr, &v, vt);
                if let Some(slot) = &cache {
                    self.ec(&format!("store ptr null, ptr {slot}"));
                }
            }
            return true;
        };
        self.emit_owned_child_move(&p, &real, &h, attr, (idx, offset), &v, (&blk, &tmp), cache.as_deref());
        self.owned_built.remove(&v);
        self.forget_owned_slot(&tmp);
        true
    }

    /// 速い道と外れた道を出す（[`Self::gen_owned_child_store`]）。`p` は速い道の親の塊（空なら外れる）、`real` / `h` は外れた道で親の
    /// ハンドルを作る塊とハンドル、`loc` は欄の (番号, 塊の先頭からの位置)、`v` は子の値（今までの道で作ったならそのハンドル）、`child` は
    /// (子の持っている番地〔今までの道なら空〕, 一時の置き場)、`cache` は子の番地を覚えた置き場。
    #[allow(clippy::too_many_arguments)]
    fn emit_owned_child_move(
        &mut self,
        p: &str,
        real: &str,
        h: &str,
        attr: &str,
        loc: (usize, usize),
        v: &str,
        child: (&str, &str),
        cache: Option<&str>,
    ) {
        use crate::interpreter::value::{block, mgmt};
        if self.terminated {
            return;
        }
        let (idx, offset) = loc;
        let (blk, tmp) = child;
        let init_bit = block::init_bit(idx);
        let (bchk, bword, bfast, bslow, bdone) =
            (self.fresh_blk(), self.fresh_blk(), self.fresh_blk(), self.fresh_blk(), self.fresh_blk());
        // 親の塊と子の番地がどちらも空でない
        let (pnull, cnull, either) = (self.fresh_reg(), self.fresh_reg(), self.fresh_reg());
        self.ec(&format!("{pnull} = icmp eq ptr {p}, null"));
        self.ec(&format!("{cnull} = icmp eq ptr {blk}, null"));
        self.ec(&format!("{either} = or i1 {pnull}, {cnull}"));
        self.br_cond(&either, &bslow, &bchk);

        // 不変の印が倒れ、欄の初期化の印が立っている
        self.start_block(&bchk);
        let flp = self.block_flags_ptr(p);
        let (head, m, ok) = (self.fresh_reg(), self.fresh_reg(), self.fresh_reg());
        self.ec(&format!("{head} = load i64, ptr {flp}, align 8"));
        // LLVM の整数の定数は符号つきの 10 進で書く
        self.ec(&format!("{m} = and i64 {head}, {}", (block::IMMUTABLE | init_bit) as i64));
        self.ec(&format!("{ok} = icmp eq i64 {m}, {}", init_bit as i64));
        self.br_cond(&ok, &bword, &bslow);

        // 管理用の語に書き・読みの借用の印と共有中の印が無い
        self.start_block(&bword);
        let (w, f, free) = (self.fresh_reg(), self.fresh_reg(), self.fresh_reg());
        self.ec(&format!("{w} = load atomic i64, ptr {p} monotonic, align 8"));
        self.ec(&format!("{f} = and i64 {w}, {}", (mgmt::WRITE | mgmt::SHARED | mgmt::READ_MASK) as i64));
        self.ec(&format!("{free} = icmp eq i64 {f}, 0"));
        self.br_cond(&free, &bfast, &bslow);

        // 古い子と入れ替え、子の参照を欄へ移す（足さない）。古い子の参照を手放す
        self.start_block(&bfast);
        let (fp, old) = (self.fresh_reg(), self.fresh_reg());
        self.ec(&format!("{fp} = getelementptr inbounds i8, ptr {p}, i64 {offset}"));
        self.ec(&format!("{old} = load ptr, ptr {fp}, align 8"));
        self.ec(&format!("store ptr {blk}, ptr {fp}, align 8"));
        self.ec(&format!("store ptr null, ptr {tmp}"));
        self.emit_rc(&old, HeapKind::Instance, -1);
        // 覚えた子の番地は新しい子（手放す呼び出しの後で書く: 呼び出しの後で置き場を空にする命令より後）
        if let Some(slot) = cache {
            self.ec(&format!("store ptr {blk}, ptr {slot}"));
        }
        self.br(&bdone);

        // 今までの道: 子をアリーナへ移したハンドルを親のハンドルへ格納する（作りたての値は取り出して入れる）
        self.start_block(&bslow);
        let region = self.begin_fallback_region();
        let vh = self.settle_owned(v, false);
        let ph = self.owned_inst_handle(real, h);
        self.emit_attr_assign(&ph, attr, &vh);
        self.end_fallback_region(region);
        if let Some(slot) = cache {
            self.ec(&format!("store ptr null, ptr {slot}"));
        }
        self.br(&bdone);

        self.start_block(&bdone);
    }

    /// 自由関数の直接呼び出しの引数 `args` のうち番地で持つ `mut` のローカルの名前（[`Self::forget_passed_children`] へ渡す）。
    pub(super) fn passed_mut_locals(&self, args: &[CallArg]) -> Vec<String> {
        args.iter()
            .filter_map(|a| {
                let n = ident_name(a.expr())?;
                self.addr_locals.get(n).filter(|al| !al.is_let).map(|_| n.to_string())
            })
            .collect()
    }

    /// 呼び出しの後: 番地で持つ `mut` のローカル `names` の子の番地の置き場を空にする（番地で受け取る `mut` 仮引数へ渡したなら、呼ばれた側が
    /// 子を差し替えうる・3-10 の ⅸ）。
    pub(super) fn forget_passed_children(&mut self, names: &[String]) {
        if self.terminated {
            return;
        }
        for n in names {
            for c in self.addr_local_children.get(n).cloned().unwrap_or_default() {
                let slot = self.child_block_slot(n, &c);
                self.ec(&format!("store ptr null, ptr {slot}"));
            }
        }
    }
}
