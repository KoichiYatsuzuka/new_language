// type_check/meta_members.rs — メタ情報（`reflect(..)` が返す値と、その要素）が持つ名前の表（metafn_env_plan.md の 2-1・D-2）。
//
// どの種別がどの名前を持ち、何の型を返すかは**この表だけ**が決める。実行時（`interpreter::value::meta_projection`）は名前から射影を引くのに、
// 型検査は本体の検査に、拡張は補完とホバーに読む。
//
// ⚠ 射影を足すときは [`Projection`] と [`META_MEMBERS`] に足す。値を作る `project` は網羅 match なので、合わせ忘れるとビルドが止まる。
//   表の種別・型が実際の値と合うことは、テスト（`meta_expand/tests/meta_members.rs`）が全部の行で確かめる。

use super::types::{InferredType, MetaKind};

/// `reflect(..)` に書ける射影（引数を取らないもの）の一覧（参考B・D12）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Projection {
    Name,
    Kind,
    Params,
    ReturnType,
    IsStatic,
    IsClassMethod,
    IsAbstract,
    Access,
    Conditions,
    Decorators,
    Fields,
    Methods,
    GenMethods,
    StaticFields,
    TemplateParams,
    ValueParams,
    Bases,
    Variants,
    VariantValues,
    BaseType,
    Type,
    Mutable,
    HasDefault,
    DeclaredAt,
    Preconditions,
    Owner,
    Args,
    Kwargs,
    Ref,
}

/// 名前が返す値の型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetaType {
    Str,
    Int,
    Bool,
    Code,
    /// 型の値（`int`・`list[int]`）。
    Type,
    /// 型の値か、注釈が無ければ `None`（`self` の仮引数の `.type`）。
    OptionType,
    /// `Code` か、無ければ `None`（仮引数の `.default`）。
    OptionCode,
    Meta(MetaKind),
    /// メタ情報か、無ければ `None`（型の値の `.class_info`）。
    OptionMeta(MetaKind),
    /// `list[str]`
    Names,
    /// `list[int]`
    Ints,
    /// `list[Code]`
    Codes,
    /// 種別 1 つのメタ情報の列。
    ListOf(MetaKind),
}

// ⚠ 型検査が本体を見るまで（2-2）は、テストだけが使う
#[allow(dead_code)]
impl MetaType {
    pub fn to_inferred(self) -> InferredType {
        match self {
            MetaType::Str => InferredType::Str,
            MetaType::Int => InferredType::Int,
            MetaType::Bool => InferredType::Bool,
            MetaType::Code => InferredType::Code,
            MetaType::Type => InferredType::TypeVal,
            MetaType::OptionType => InferredType::Union(vec![InferredType::TypeVal, InferredType::None]),
            MetaType::OptionCode => InferredType::Union(vec![InferredType::Code, InferredType::None]),
            MetaType::Meta(kind) => InferredType::Meta(kind),
            MetaType::OptionMeta(kind) => InferredType::Union(vec![InferredType::Meta(kind), InferredType::None]),
            MetaType::Names => InferredType::ListOf(Box::new(InferredType::Str)),
            MetaType::Ints => InferredType::ListOf(Box::new(InferredType::Int)),
            MetaType::Codes => InferredType::ListOf(Box::new(InferredType::Code)),
            MetaType::ListOf(kind) => InferredType::ListOf(Box::new(InferredType::Meta(kind))),
        }
    }
}

/// 名前の引き方。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetaAccess {
    /// 射影（`m.fields`）。値は `project` が作る。
    Projection(Projection),
    /// 列の要素が持つ値（`p.name`）。値を作る側（`param_record` など）が全部の名前を入れる。
    Element,
    /// 呼ぶ形（`m.has_field("x")`）。中身は仮引数の名前（表示に使う。名前つきでは渡せない）と型。
    Method(&'static [(&'static str, MetaType)]),
}

/// 表の 1 行。
#[derive(Debug, Clone, Copy)]
#[allow(dead_code)] // `ty` / `doc` を読むのは型検査（2-2）と拡張（7-2・7-3）
pub struct MetaMember {
    pub name: &'static str,
    /// この名前を持つ種別。
    pub of: &'static [MetaKind],
    pub access: MetaAccess,
    pub ty: MetaType,
    /// 補完とホバーに出す説明。
    pub doc: &'static str,
}

use MetaKind::{Class, Condition, Function, Instance, Location, Member, NewType, Param, TemplateParam, ValueParam};
use Projection as P;

const fn projection(name: &'static str, of: &'static [MetaKind], p: Projection, ty: MetaType, doc: &'static str) -> MetaMember {
    MetaMember { name, of, access: MetaAccess::Projection(p), ty, doc }
}

const fn element(name: &'static str, of: &'static [MetaKind], ty: MetaType, doc: &'static str) -> MetaMember {
    MetaMember { name, of, access: MetaAccess::Element, ty, doc }
}

const fn method(name: &'static str, of: &'static [MetaKind], params: &'static [(&'static str, MetaType)], ty: MetaType, doc: &'static str) -> MetaMember {
    MetaMember { name, of, access: MetaAccess::Method(params), ty, doc }
}

/// 全部の名前。同じ名前が種別で違う引き方・型になるものは、行を分ける。
pub const META_MEMBERS: &[MetaMember] = &[
    projection("name", &[Instance, Function, Class, Member, NewType], P::Name, MetaType::Str, "宣言の名前"),
    projection("ref", &[Instance, Function, Class, NewType], P::Ref, MetaType::Code, "宣言そのものを指す名前（import したものは、置いた先で同じ名前が見えなくても、別のものでも、元の宣言を指す）"),
    projection("kind", &[Instance, Function, Class, Member, NewType], P::Kind, MetaType::Str, "種別の名前（`\"meta_class\"` など）"),
    projection("params", &[Function], P::Params, MetaType::ListOf(Param), "仮引数の列"),
    projection("args", &[Function], P::Args, MetaType::Code, "仮引数をそのまま渡す引数の並び（`a, b, ... = *local::args`・`self` は除く）"),
    projection("kwargs", &[Function], P::Kwargs, MetaType::Code, "仮引数を名前つきで渡す引数の並び（`a = a, b = b, ... = *local::args`・`self` は除く）"),
    projection("return_type", &[Function], P::ReturnType, MetaType::OptionType, "戻り値の型（注釈が無ければ `None`）"),
    projection("is_static", &[Function], P::IsStatic, MetaType::Bool, "`static fn` か"),
    projection("is_class_method", &[Function], P::IsClassMethod, MetaType::Bool, "`class_method fn` か"),
    projection("is_abstract", &[Function], P::IsAbstract, MetaType::Bool, "trait の本体の無いメソッドか"),
    projection("conditions", &[Function], P::Conditions, MetaType::ListOf(Condition), "呼ぶ側が示す条件の列"),
    projection("preconditions", &[Function], P::Preconditions, MetaType::Codes, "`{ }` に書いた前提条件の式の列"),
    projection("decorators", &[Function], P::Decorators, MetaType::Names, "`@` 装飾子の名前の列"),
    projection("access", &[Function, Member], P::Access, MetaType::Str, "`\"public\"` / `\"private\"` / `\"protected\"`"),
    projection("fields", &[Class], P::Fields, MetaType::ListOf(Member), "`let` / `mut` フィールドの列"),
    projection("methods", &[Class], P::Methods, MetaType::ListOf(Function), "メソッドの列"),
    projection("gen_methods", &[Class], P::GenMethods, MetaType::ListOf(Function), "ジェネレータのメソッドの列"),
    projection("static_fields", &[Class], P::StaticFields, MetaType::ListOf(Member), "`const` / `static mut` フィールドの列"),
    projection("bases", &[Class], P::Bases, MetaType::Names, "継ぐ trait の名前の列"),
    projection("variants", &[Class], P::Variants, MetaType::Names, "enum のメンバーの名前の列"),
    projection("variant_values", &[Class], P::VariantValues, MetaType::Ints, "enum のメンバーの値の列（`.variants` と同じ並び）"),
    projection("template_params", &[Function, Class], P::TemplateParams, MetaType::ListOf(TemplateParam), "テンプレートの型パラメータの列"),
    projection("value_params", &[Function, Class], P::ValueParams, MetaType::ListOf(ValueParam), "値テンプレート `<|N: int|>` の仮引数の列"),
    projection("base_type", &[NewType], P::BaseType, MetaType::Type, "`new_type` の元の型"),
    projection("type", &[Instance, Member], P::Type, MetaType::Type, "型"),
    projection("mutable", &[Member], P::Mutable, MetaType::Bool, "`mut` か"),
    projection("has_default", &[Member], P::HasDefault, MetaType::Bool, "既定値を持つか"),
    projection("owner", &[Member], P::Owner, MetaType::Meta(Class), "フィールドを宣言したクラス・trait（装飾子の中では、書いたままのもの）"),
    projection("declared_at", &[Function, Class, Member, NewType], P::DeclaredAt, MetaType::Meta(Location), "宣言の位置"),
    method("code", &[Function, Class, Member, NewType], &[], MetaType::Code, "宣言の元のコード（本体ごと）"),
    method("has_field", &[Class], &[("name", MetaType::Str)], MetaType::Bool, "その名前のフィールドを持つか"),
    method("has_method", &[Class], &[("name", MetaType::Str)], MetaType::Bool, "その名前のメソッドを持つか"),
    method("implements", &[Class], &[("name", MetaType::Str)], MetaType::Bool, "その名前の trait を継ぐか"),
    element("name", &[Param], MetaType::Str, "仮引数の名前"),
    element("type", &[Param], MetaType::OptionType, "仮引数の型（`self` は `None`）"),
    element("mutable", &[Param], MetaType::Bool, "`mut` か"),
    element("has_default", &[Param], MetaType::Bool, "既定値を持つか"),
    element("default", &[Param], MetaType::OptionCode, "既定値の式（無ければ `None`）"),
    element("variadic", &[Param], MetaType::Bool, "可変長（`...`）か"),
    element("code", &[Condition], MetaType::Code, "確かめる式"),
    element("text", &[Condition], MetaType::Str, "書いたままの条件"),
    element("message", &[Condition], MetaType::Code, "満たさないときの文面（文字列リテラル）"),
    element("name", &[TemplateParam], MetaType::Str, "型パラメータの名前"),
    element("constraints", &[TemplateParam], MetaType::Names, "制約の trait の名前の列"),
    element("name", &[ValueParam], MetaType::Str, "値テンプレートの仮引数の名前"),
    element("type", &[ValueParam], MetaType::Type, "値テンプレートの仮引数の型"),
    element("file", &[Location], MetaType::Str, "ファイル"),
    element("line", &[Location], MetaType::Int, "行（1 から）"),
    element("col", &[Location], MetaType::Int, "桁（1 から）"),
];

/// `Code` のメソッド。値を作るのは `meta_expand::code` の `code_method`。
pub const CODE_MEMBERS: &[MetaMember] = &[
    method("indent", &[], &[], MetaType::Code, "全部の行を 1 段深くする"),
    method("dedent", &[], &[], MetaType::Code, "全部の行を 1 段浅くする"),
    method("replace_name", &[], &[("name", MetaType::Str), ("by", MetaType::Code)], MetaType::Code, "名前を 1 行の `Code` に置き換える"),
];

/// メタ関数の中で、型の値（`f.type` など）が持つ名前。値を作るのは `Interpreter::eval_attr` と `value::meta_instance` の `class_info`。
pub const TYPE_MEMBERS: &[MetaMember] = &[
    element("name", &[], MetaType::Str, "型の名前（`\"list[int]\"`）"),
    element("without_values", &[], MetaType::Type, "値テンプレートを除いた型（`list[int]<|N|>` なら `list[int]`）"),
    element("class_info", &[], MetaType::OptionMeta(Class), "クラス・trait・enum なら、そのメタ情報（import したものも。ほかの型は `None`）"),
];

impl Projection {
    /// 射影の名前から引く。無ければ `None`（呼び出し側が「そんな射影は無い」と言う）。
    pub fn from_name(attr: &str) -> Option<Self> {
        META_MEMBERS.iter().find_map(|m| match m.access {
            MetaAccess::Projection(p) if m.name == attr => Some(p),
            _ => None,
        })
    }
}
