// vm/call_mask.rs — 呼び出しに付ける 32 ビットのマスク（`mut_mask`）: 引数ごとの「`mut` の値か」と、呼び出しのフラグ。
//
// VM の命令と、生成コードのコールバック（`native_api`）が同じ形で渡し、`interpreter/functions` が読む。VM の無いビルド
// （full_compile_plan.md 6-3）にも入る。

/// メソッド呼び出し（`CallMethod` / `CallMethodLocal` / `CallMethodKw`）の `mut_mask` の bit 31:
/// レシーバが `let` の名前であること（`arg_is_mutable` が偽・native_object_access_plan.md 6-1・D-8）。
/// 立っていれば `let self` はレシーバを共有し、立っていなければ（`mut` の名前・名前でない式）複製する。
/// ⚠ 「立っていない＝複製」の向きにしてある（ビットを知らない作り手は保守的に複製になる）。
/// ⚠ 引数が 32 個以上の呼び出しでは立てず、読む側も見ない（[`recv_is_mut`]。以前 bit 31 が引数 31 のフラグだった名残・[`MUT_ARG_BITS`]）。
pub(crate) const MASK_RECV_LET: u32 = 1 << 31;

/// この呼び出しに「レシーバ・ほかの引数と重ならない引数」のフラグがある（型検査の注釈 `AstAnnotations::disjoint_args`・
/// copy_alloc_speed_plan.md 4-6）。立っていれば、実行時に呼び出しの `node_id` でフラグを引く（立っていない呼び出しは
/// 表を引かない）。⚠ 引数が 30 個以上の呼び出しでは立てない（以前 bit 30 が引数のフラグだった名残・[`MUT_ARG_BITS`]）。
/// 引数が [`DISJOINT_PACK_MAX`] 個以下の呼び出しは、フラグそのものを `mut_mask` のビット [`DISJOINT_SHIFT`] から上に詰めて運び、
/// 表を引かない（[`packed_disjoint`]・call_speed_plan.md 7-2）。
pub(crate) const MASK_DISJOINT_INFO: u32 = 1 << 30;

/// 重ならない引数のフラグを `mut_mask` に詰める位置（ビット 14〜27・call_speed_plan.md 7-2）。引数ごとの `mut` の値かのフラグ（ビット 0〜）は
/// 引数が [`DISJOINT_PACK_MAX`] 個以下なら 13 までしか使わず、フラグ（ビット 29〜31）とも重ならない。
pub(crate) const DISJOINT_SHIFT: u32 = 14;

/// 重ならない引数のフラグを `mut_mask` に詰める呼び出しの引数の数の上限（[`DISJOINT_SHIFT`]）。⚠ 引数の数は命令の数（焼き入れた既定値を含む）。
pub(crate) const DISJOINT_PACK_MAX: usize = 14;

/// `mut_mask` に詰めた重ならない引数のフラグ（[`MASK_DISJOINT_INFO`] が立ち、引数が [`DISJOINT_PACK_MAX`] 個以下の呼び出し）。
/// 詰めていない呼び出し（引数が多い）は `None` で、呼ぶ側が今までどおり `AstAnnotations::disjoint_args` を引く。
#[inline(always)]
pub(crate) fn packed_disjoint(mut_mask: u32, argc: usize) -> Option<u32> {
    (argc <= DISJOINT_PACK_MAX).then(|| (mut_mask >> DISJOINT_SHIFT) & ((1u32 << argc) - 1))
}

/// この呼び出しは束縛で何もしない（型検査の注釈 `AstAnnotations::trivial_binds`・call_speed_plan.md 5-4）: 呼び先が静的に決まり、
/// どの引数も数・真偽値・文字列で仮引数の型と同じ。立っていれば、段を積むとき引数の走査と仮引数ごとの束縛を飛ばす（debug ビルドは
/// 今までの確かめと突き合わせる）。⚠ 引数が 29 個以上の呼び出しでは立てない（以前 bit 29 が引数のフラグだった名残・[`MUT_ARG_BITS`]）。
pub(crate) const MASK_TRIVIAL_BIND: u32 = 1 << 29;

/// `mut_mask` に引数ごとの「`mut` の値か」のフラグを持てる引数の数（ビット 0〜28。ビット 29〜31 はフラグ）。これより後ろの引数
/// （30 個目から）はフラグを持たず、保守的に「`mut` の値」（`let` の仮引数へは写す・名前でない式の引数と同じ扱い）と読む
/// （open_bugs.md #64）。⚠ 以前は引数 29〜31 のフラグがフラグのビットに入り（`mut` の引数 29 が [`MASK_TRIVIAL_BIND`] に読めた）、
/// 引数 33 個以上の呼び出しは VM に載らなかった（`too-many-args`）。
pub(crate) const MUT_ARG_BITS: usize = 29;

/// 引数 `i` のフラグ（[`MUT_ARG_BITS`] より後ろは 0）。`mut_mask` を作る側（コンパイラ）が使う。
#[inline(always)]
pub(crate) const fn mut_arg_bit(i: usize) -> u32 {
    if i < MUT_ARG_BITS {
        1 << i
    } else {
        0
    }
}

/// 引数ごとのフラグだけ（フラグを除く）のビット。
pub(crate) const MUT_ARG_MASK: u32 = (1 << MUT_ARG_BITS) - 1;

/// 引数 `i` が `mut` の値か（[`MUT_ARG_BITS`] より後ろは保守的に真）。`mut_mask` を読む側が使う。
#[inline(always)]
pub(crate) fn arg_is_mut(mut_mask: u32, i: usize) -> bool {
    i >= MUT_ARG_BITS || (mut_mask >> i) & 1 == 1
}

/// メソッド呼び出しのレシーバが `mut` の値か（`let self` で複製が要るか）。[`MASK_RECV_LET`] を参照。
#[inline(always)]
pub(crate) fn recv_is_mut(mut_mask: u32, argc: usize) -> bool {
    argc >= 32 || mut_mask & MASK_RECV_LET == 0
}
