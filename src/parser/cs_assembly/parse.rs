// cs_assembly/parse.rs — アセンブリ解析の中核と公開 API: parse_assembly、load_cs_assembly、generate_cs_stub_text。

use {
    std::collections::HashMap, std::path::Path,
    crate::ast::Stmt,
};
use super::*;


// ---------------------------------------------------------------------------
// Main reader — parses all needed tables and builds CsTypeDef list
// ---------------------------------------------------------------------------

/// アセンブリの表の読み手（中身・ストリームの位置・表の配置を束ねる）。
struct Tables<'a> {
    data: &'a [u8],
    streams: &'a Streams,
    layout: &'a TildeLayout,
}

impl Tables<'_> {
    /// 表 `table` の行の（1 始まりの番号, 位置）を順に返す。
    fn rows(&self, table: usize) -> impl Iterator<Item = (u32, usize)> {
        let (start, size) = (self.layout.table_offsets[table], self.layout.table_row_sizes[table]);
        (0..self.layout.rows[table] as usize).map(move |row| (row as u32 + 1, start + row * size))
    }

    /// 位置 `off` にある `size` バイトの索引。
    fn idx(&self, off: usize, size: usize) -> u32 {
        self.layout.read_idx(self.data, off, size)
    }

    /// 位置 `off` にある索引が指す #Strings の文字列。
    fn name(&self, off: usize) -> &str {
        read_string(self.data, self.streams.strings_off, self.idx(off, self.layout.str_idx_size()))
    }
}

/// ジェネリック引数の（番号, 名前）を、持ち主（型かメソッド）の行ごとに集めたもの。
type GenericParams = HashMap<u32, Vec<(u16, String)>>;

/// 持ち主 `row` のジェネリック引数の名前を番号の順に取り出す。
fn take_generic_names(params: &mut GenericParams, row: u32) -> Vec<String> {
    let mut found = params.remove(&row).unwrap_or_default();
    found.sort_by_key(|(n, _)| *n);
    found.into_iter().map(|(_, name)| name).collect()
}

/// 型の名前から、ジェネリック引数の個数の印（`` `1 `` など）を除く。
fn without_arity(name: &str) -> &str {
    name.split('`').next().unwrap_or(name)
}

/// Parse a .NET assembly binary into intermediate tables.
/// Shared by `load_cs_assembly` and `generate_cs_stub_text`.
pub(crate) fn parse_assembly(path: &Path) -> Result<ParsedAssembly, String> {
    let data = crate::import_fs::read(path)
        .map_err(|e| format!("CsImport: cannot read '{}': {e}", path.display()))?;

    let (meta_off, _sections) = find_metadata_root(&data)?;
    let streams = find_streams(&data, meta_off)?;
    let layout = parse_tilde(&data, streams.tilde_off);
    let tables = Tables { data: &data, streams: &streams, layout: &layout };

    let mut type_names = read_type_refs(&tables);
    let (mut type_params, mut method_params) = read_generic_params(&tables);
    let mut typedefs = read_type_defs(&tables, &mut type_names, &mut type_params);
    read_interfaces(&tables, &type_names, &mut typedefs);
    let all_params: Vec<CsParam> = tables
        .rows(T_PARAM)
        .map(|(_, off)| CsParam { sequence: u16le(&data, off + 2), name: tables.name(off + 4).to_string() })
        .collect();
    let all_methods = read_methods(&tables, &mut method_params, read_method_roles(&tables));
    let nullable = read_nullable(&data, &streams, &layout, &typedefs, &type_names);

    Ok(ParsedAssembly { data, streams, typedefs, all_methods, all_params, type_names, nullable })
}

/// TypeRef の表: coded index → 名前空間つきの名前。
fn read_type_refs(t: &Tables) -> HashMap<u32, String> {
    let res_sz = t.layout.coded_idx(&[T_MODULE, T_MODULEREF, T_ASSEMBLYREF, T_TYPEREF], 2);
    t.rows(T_TYPEREF)
        .map(|(row, off)| {
            let simple = without_arity(t.name(off + res_sz));
            let ns = t.name(off + res_sz + t.layout.str_idx_size());
            let full = if ns.is_empty() { simple.to_string() } else { format!("{ns}.{simple}") };
            ((row << 2) | 1, full)
        })
        .collect()
}

/// GenericParam の表:（型のもの, メソッドのもの）。
fn read_generic_params(t: &Tables) -> (GenericParams, GenericParams) {
    let owner_sz = t.layout.coded_idx(&[T_TYPEDEF, T_METHODDEF], 1);
    let (mut of_types, mut of_methods) = (GenericParams::new(), GenericParams::new());
    for (_, off) in t.rows(T_GENERICPARAM) {
        let owner = t.idx(off + 4, owner_sz);
        let of = if owner & 1 == 0 { &mut of_types } else { &mut of_methods };
        of.entry(owner >> 1).or_default().push((u16le(t.data, off), t.name(off + 4 + owner_sz).to_string()));
    }
    (of_types, of_methods)
}

/// TypeDef の表。型の名前を `type_names` にも足す。
fn read_type_defs(
    t: &Tables,
    type_names: &mut HashMap<u32, String>,
    params: &mut GenericParams,
) -> Vec<CsTypeDef> {
    let l = t.layout;
    let s_sz = l.str_idx_size();
    let methods_off = 4 + s_sz + s_sz + l.coded_idx(&[T_TYPEDEF, T_TYPEREF, T_TYPESPEC], 2) + l.tbl_idx(T_FIELD);
    let mut typedefs: Vec<CsTypeDef> = Vec::with_capacity(l.rows[T_TYPEDEF] as usize);
    for (row, off) in t.rows(T_TYPEDEF) {
        let name = without_arity(t.name(off + 4)).to_string();
        type_names.insert(row << 2, name.clone());
        typedefs.push(CsTypeDef {
            name,
            namespace: t.name(off + 4 + s_sz).to_string(),
            flags: u32le(t.data, off),
            method_list_start: t.idx(off + methods_off, l.tbl_idx(T_METHODDEF)),
            method_list_end: l.rows[T_METHODDEF] as u32 + 1,
            generic_param_names: take_generic_names(params, row),
            interface_names: Vec::new(),
        });
    }
    // メソッドの範囲の終わりは、次の型の範囲の始まり（最後の型は表の終わり）
    for i in 1..typedefs.len() {
        typedefs[i - 1].method_list_end = typedefs[i].method_list_start;
    }
    typedefs
}

/// InterfaceImpl の表: 型が実装するインターフェースの単純名を足す。
fn read_interfaces(t: &Tables, type_names: &HashMap<u32, String>, typedefs: &mut [CsTypeDef]) {
    let td_sz = t.layout.tbl_idx(T_TYPEDEF);
    let iface_sz = t.layout.coded_idx(&[T_TYPEDEF, T_TYPEREF, T_TYPESPEC], 2);
    for (_, off) in t.rows(T_INTERFACEIMPL) {
        let Some(full) = type_names.get(&t.idx(off + td_sz, iface_sz)) else { continue };
        let simple = full.rsplit('.').next().unwrap_or(full);
        if !simple.is_empty() && simple != "IDisposable" {
            if let Some(td) = typedefs.get_mut((t.idx(off, td_sz) as usize).saturating_sub(1)) {
                td.interface_names.push(simple.to_string());
            }
        }
    }
}

/// PropertyDef と MethodSemantics の表: メソッドの行 → プロパティ・イベントでの役割。
fn read_method_roles(t: &Tables) -> HashMap<u32, PropertyRole> {
    let mut roles = HashMap::new();
    if t.layout.rows[T_PROPERTY] == 0 {
        return roles;
    }
    let prop_names: HashMap<u32, &str> = t.rows(T_PROPERTY).map(|(row, off)| (row, t.name(off + 2))).collect();
    let md_sz = t.layout.tbl_idx(T_METHODDEF);
    let assoc_sz = t.layout.coded_idx(&[0x14, T_PROPERTY], 1);
    for (_, off) in t.rows(T_METHODSEMANTICS) {
        let sem = u16le(t.data, off);
        let assoc = t.idx(off + 2 + md_sz, assoc_sz);
        let role = if assoc & 1 == 1 {
            match prop_names.get(&(assoc >> 1)) {
                Some(p) if p.is_empty() => continue,
                Some(p) if sem & SEM_GETTER != 0 => PropertyRole::Getter(p.to_string()),
                Some(p) => PropertyRole::Setter(p.to_string()),
                None => continue,
            }
        } else if sem & (SEM_ADDON | SEM_REMOVEON) != 0 {
            PropertyRole::EventAdder
        } else {
            continue;
        };
        roles.insert(t.idx(off + 2, md_sz), role);
    }
    roles
}

/// MethodDef の表。
fn read_methods(
    t: &Tables,
    params: &mut GenericParams,
    mut roles: HashMap<u32, PropertyRole>,
) -> Vec<CsMethod> {
    let l = t.layout;
    let sig_off = 8 + l.str_idx_size();
    let mut methods: Vec<CsMethod> = Vec::with_capacity(l.rows[T_METHODDEF] as usize);
    for (row, off) in t.rows(T_METHODDEF) {
        let flags = u16le(t.data, off + 6) as u32;
        methods.push(CsMethod {
            name: t.name(off + 8).to_string(),
            is_static: flags & MD_STATIC != 0,
            is_public: flags & 0x07 == 6,
            flags,
            sig_blob_idx: t.idx(off + sig_off, l.blob_idx_size()),
            param_list_start: t.idx(off + sig_off + l.blob_idx_size(), l.tbl_idx(T_PARAM)),
            param_list_end: l.rows[T_PARAM] as u32 + 1,
            generic_param_names: take_generic_names(params, row),
            property_role: roles.remove(&row),
        });
    }
    // 引数の範囲の終わりは、次のメソッドの範囲の始まり（最後のメソッドは表の終わり）
    for i in 1..methods.len() {
        methods[i - 1].param_list_end = methods[i].param_list_start;
    }
    methods
}


/// nullable 注釈の属性（`NullableAttribute` / `NullableContextAttribute`）を CustomAttribute の表から読む（2-1）。
///
/// 属性の型は、同じアセンブリに埋め込まれた型（コンストラクタが MethodDef）か、参照した型（MemberRef）の
/// どちらか。名前空間は `System.Runtime.CompilerServices` だが、型の単純名で見分ける。
fn read_nullable(
    data: &[u8],
    streams: &Streams,
    layout: &TildeLayout,
    typedefs: &[CsTypeDef],
    type_names: &HashMap<u32, String>,
) -> NullableInfo {
    let mut info = NullableInfo::default();

    // 入れ子の型 → 外側の型
    let td_sz = layout.tbl_idx(T_TYPEDEF);
    for row in 0..layout.rows[T_NESTEDCLASS] as usize {
        let off = layout.table_offsets[T_NESTEDCLASS] + row * layout.table_row_sizes[T_NESTEDCLASS];
        let nested = layout.read_idx(data, off, td_sz);
        let outer = layout.read_idx(data, off + td_sz, td_sz);
        info.enclosing.insert(nested, outer);
    }

    let ca_rows = layout.rows[T_CUSTOMATTRIBUTE] as usize;
    if ca_rows == 0 {
        return info;
    }
    let b_sz = layout.blob_idx_size();
    let mrp_sz = layout.member_ref_parent_idx();
    let parent_sz = layout.has_custom_attribute_idx();
    let type_sz = layout.custom_attribute_type_idx();

    // 型の単純名（TypeDef の行 / TypeRef の行から）
    let typedef_name = |row1: u32| -> Option<&str> {
        typedefs.get((row1 as usize).checked_sub(1)?).map(|t| t.name.as_str())
    };
    let typeref_name = |row1: u32| -> Option<&str> {
        type_names.get(&((row1 << 2) | 1)).map(|n| n.rsplit('.').next().unwrap_or(n))
    };
    // メソッドの行 → それを持つ型の行
    let owner_of_method = |m1: u32| -> Option<u32> {
        typedefs
            .iter()
            .position(|t| t.method_list_start <= m1 && m1 < t.method_list_end)
            .map(|i| i as u32 + 1)
    };
    let member_ref_class = |row1: u32| -> Option<&str> {
        let off = layout.table_offsets[T_MEMBERREF]
            + (row1 as usize).checked_sub(1)? * layout.table_row_sizes[T_MEMBERREF];
        let class = layout.read_idx(data, off, mrp_sz);
        match class & 0x7 {
            0 => typedef_name(class >> 3),
            1 => typeref_name(class >> 3),
            _ => None,
        }
    };

    for row in 0..ca_rows {
        let off = layout.table_offsets[T_CUSTOMATTRIBUTE] + row * layout.table_row_sizes[T_CUSTOMATTRIBUTE];
        let parent = layout.read_idx(data, off, parent_sz);
        let ty = layout.read_idx(data, off + parent_sz, type_sz);
        let value = layout.read_idx(data, off + parent_sz + type_sz, b_sz);
        let attr = match ty & 0x7 {
            2 => owner_of_method(ty >> 3).and_then(typedef_name),
            3 => member_ref_class(ty >> 3),
            _ => None,
        };
        // `[UnmanagedCallersOnly]` のメソッドは C ABI の入口（手書きの export）。マネージドのコードからは呼べない（5-1）
        if attr == Some("UnmanagedCallersOnlyAttribute") && parent & 0x1F == 0 {
            info.unmanaged_entries.insert(parent >> 5);
            continue;
        }
        let is_context = match attr {
            Some("NullableContextAttribute") => true,
            Some("NullableAttribute") => false,
            _ => continue,
        };
        let Some(flag) = first_nullable_flag(read_blob(data, streams.blob_off, value)) else { continue };
        let (tag, prow) = (parent & 0x1F, parent >> 5);
        match (tag, is_context) {
            (0, true) => { info.method_ctx.insert(prow, flag); }
            (3, true) => { info.type_ctx.insert(prow, flag); }
            (4, false) => { info.param.insert(prow, flag); }
            _ => {}
        }
    }
    info
}


/// 属性の値の blob（`01 00` の後に固定引数・最後に名前付き引数の個数 2 バイト）から、先頭の値を取る。
/// `NullableAttribute(byte)` / `NullableContextAttribute(byte)` は 1 バイト、`NullableAttribute(byte[])` は
/// 要素数（4 バイト）の後に並ぶ。配列の先頭が、いちばん外側の型の値。
fn first_nullable_flag(blob: &[u8]) -> Option<u8> {
    if blob.len() < 5 || blob[0] != 1 || blob[1] != 0 {
        return None;
    }
    if blob.len() == 5 {
        return Some(blob[2]);
    }
    let count = u32::from_le_bytes(blob.get(2..6)?.try_into().ok()?);
    if count == 0 || count == u32::MAX {
        return None;
    }
    blob.get(6).copied()
}


impl NullableInfo {
    /// メソッドの戻り値（`seq` = 0）か `seq` 番目の引数の nullable の値（2-1）。
    /// 引数自身の注釈 → メソッドの既定値 → 型の既定値 → 外側の型の既定値 → 0（注釈なし）の順に探す。
    /// ⚠ 値型（`int` など・`Nullable<T>` も）には意味が無い。参照型にだけ使うこと。
    pub(crate) fn flag(&self, m: &CsMethod, method_row: u32, td_row: u32, params: &[CsParam], seq: u16) -> u8 {
        for r in m.param_list_start..m.param_list_end {
            let Some(p) = (r as usize).checked_sub(1).and_then(|i| params.get(i)) else { continue };
            if p.sequence == seq {
                if let Some(f) = self.param.get(&r) {
                    return *f;
                }
                break;
            }
        }
        if let Some(f) = self.method_ctx.get(&method_row) {
            return *f;
        }
        let mut td = td_row;
        for _ in 0..32 {
            if let Some(f) = self.type_ctx.get(&td) {
                return *f;
            }
            match self.enclosing.get(&td) {
                Some(outer) => td = *outer,
                None => break,
            }
        }
        0
    }
}


/// Read a .NET assembly and return a map of (type_coded_index → Arrow type name)
/// plus all type definitions for stub generation.
/// `bridge` で受け渡せる型が違う（cs-proc はコレクションと `bytes` をコピーで運ぶ・5-2）。
pub fn load_cs_assembly(path: &Path, bridge: CsBridge) -> Result<Vec<Stmt>, String> {
    let pa = parse_assembly(path)?;
    generate_stubs(&pa, bridge)
}


/// Generate a `.ars` stub text from a .NET DLL, including XML doc comments if a
/// companion `{stem}.xml` documentation file is present alongside the DLL.
/// Returns `(stmts, stub_text)` where `stmts` is used by the interpreter at runtime
/// and `stub_text` is written to the `.ars` file.
pub fn generate_cs_stub_text(path: &Path) -> Result<(Vec<Stmt>, String), String> {
    let pa = parse_assembly(path)?;
    let stmts = generate_stubs(&pa, CsBridge::Dll)?;
    let xml_path = path.with_extension("xml");
    let docs = parse_xml_docs(&xml_path);
    let text = render_cs_ars_text(&pa, &docs);
    Ok((stmts, text))
}


/// cs-dll の export（`[UnmanagedCallersOnly]` の中継関数）の C# を、マネージドの DLL から作る（`--gen-cs-exports`・5-1）。
#[cfg(not(feature = "editor"))]
pub fn generate_cs_exports_text(path: &Path) -> Result<String, String> {
    let pa = parse_assembly(path)?;
    let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    Ok(generate_cs_exports(&pa, &name))
}


#[cfg(test)]
mod probe_tests;
