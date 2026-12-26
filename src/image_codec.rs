// image_codec.rs — プログラムの写し（`crate::program_image`・full_compile_plan.md 6-2）のバイト列。serde の読み書きの形の 1 つ。
//
// 書いた arrow と同じビルドだけが読む（`standalone.json` の `runtime` が照らす）ので、項目の名前も型の印も書かない。順番だけで決まる。
//
// ```text
// [文字列の数][長さ][UTF-8] ..    文字列の表（同じ文字列は 1 つ）
// [値]
// ```
//
// - 整数は可変長（7 bit ずつ・下位から）。符号つきは絶対値の小さいものが短くなるように並べ替える（zigzag）。`f64` は 8 バイト
// - 文字列は表の番号。`Option` は 0 / 1 と中身、列と表は個数と中身、`enum` は何番目かと中身、構造体と組は中身だけ
//
// ファイル名（`Span::file`）と探索の起点（`ImportOrigin::base_dir`）は、作った機械のパスを書かない。書くときに入口のディレクトリからの相対に
// 変え（[`write_with_paths`]）、読むときに今の入口のディレクトリに付け直す（[`read_with_paths`]）。

use crate::shared_text::SharedText;
use crate::build_target::Target;
use serde::de::{self, DeserializeOwned, DeserializeSeed, IntoDeserializer, Visitor};
use serde::ser::{self, Serialize};
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Debug)]
pub struct Error(String);

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

impl ser::Error for Error {
    fn custom<T: std::fmt::Display>(msg: T) -> Self {
        Error(msg.to_string())
    }
}

impl de::Error for Error {
    fn custom<T: std::fmt::Display>(msg: T) -> Self {
        Error(msg.to_string())
    }
}

type Result<T> = std::result::Result<T, Error>;

// ── 書く ─────────────────────────────────────────────────────────────────────

/// 値をバイト列にする。
pub fn to_bytes<T: Serialize>(value: &T) -> Result<Vec<u8>> {
    let mut w = Writer::default();
    value.serialize(&mut w)?;
    let mut out = Vec::with_capacity(w.out.len() + w.strings.len() * 12);
    put_uint(&mut out, w.order.len() as u64);
    for s in &w.order {
        put_uint(&mut out, s.len() as u64);
        out.extend_from_slice(s.as_bytes());
    }
    out.extend_from_slice(&w.out);
    Ok(out)
}

#[derive(Default)]
struct Writer {
    out: Vec<u8>,
    strings: HashMap<Arc<str>, u64>,
    order: Vec<Arc<str>>,
}

fn put_uint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push(v as u8 | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

impl Writer {
    fn uint(&mut self, v: u64) -> Result<()> {
        put_uint(&mut self.out, v);
        Ok(())
    }

    fn int(&mut self, v: i64) -> Result<()> {
        self.uint(((v << 1) ^ (v >> 63)) as u64)
    }

    fn len(&mut self, len: Option<usize>) -> Result<()> {
        self.uint(len.ok_or_else(|| Error("a sequence of unknown length".to_string()))? as u64)
    }
}

impl<'a> ser::Serializer for &'a mut Writer {
    type Ok = ();
    type Error = Error;
    type SerializeSeq = Self;
    type SerializeTuple = Self;
    type SerializeTupleStruct = Self;
    type SerializeTupleVariant = Self;
    type SerializeMap = Self;
    type SerializeStruct = Self;
    type SerializeStructVariant = Self;

    fn serialize_bool(self, v: bool) -> Result<()> {
        self.uint(u64::from(v))
    }
    fn serialize_i8(self, v: i8) -> Result<()> {
        self.int(i64::from(v))
    }
    fn serialize_i16(self, v: i16) -> Result<()> {
        self.int(i64::from(v))
    }
    fn serialize_i32(self, v: i32) -> Result<()> {
        self.int(i64::from(v))
    }
    fn serialize_i64(self, v: i64) -> Result<()> {
        self.int(v)
    }
    fn serialize_u8(self, v: u8) -> Result<()> {
        self.uint(u64::from(v))
    }
    fn serialize_u16(self, v: u16) -> Result<()> {
        self.uint(u64::from(v))
    }
    fn serialize_u32(self, v: u32) -> Result<()> {
        self.uint(u64::from(v))
    }
    fn serialize_u64(self, v: u64) -> Result<()> {
        self.uint(v)
    }
    fn serialize_f32(self, v: f32) -> Result<()> {
        self.serialize_f64(f64::from(v))
    }
    fn serialize_f64(self, v: f64) -> Result<()> {
        self.out.extend_from_slice(&v.to_bits().to_le_bytes());
        Ok(())
    }
    fn serialize_char(self, v: char) -> Result<()> {
        self.uint(u64::from(u32::from(v)))
    }
    fn serialize_str(self, v: &str) -> Result<()> {
        let id = match self.strings.get(v) {
            Some(&id) => id,
            None => {
                let (id, s) = (self.order.len() as u64, Arc::<str>::from(v));
                self.order.push(s.clone());
                self.strings.insert(s, id);
                id
            }
        };
        self.uint(id)
    }
    fn serialize_bytes(self, v: &[u8]) -> Result<()> {
        self.uint(v.len() as u64)?;
        self.out.extend_from_slice(v);
        Ok(())
    }
    fn serialize_none(self) -> Result<()> {
        self.uint(0)
    }
    fn serialize_some<T: ?Sized + Serialize>(self, value: &T) -> Result<()> {
        self.uint(1)?;
        value.serialize(self)
    }
    fn serialize_unit(self) -> Result<()> {
        Ok(())
    }
    fn serialize_unit_struct(self, _name: &'static str) -> Result<()> {
        Ok(())
    }
    fn serialize_unit_variant(self, _name: &'static str, index: u32, _variant: &'static str) -> Result<()> {
        self.uint(u64::from(index))
    }
    fn serialize_newtype_struct<T: ?Sized + Serialize>(self, _name: &'static str, value: &T) -> Result<()> {
        value.serialize(self)
    }
    fn serialize_newtype_variant<T: ?Sized + Serialize>(
        self,
        _name: &'static str,
        index: u32,
        _variant: &'static str,
        value: &T,
    ) -> Result<()> {
        self.uint(u64::from(index))?;
        value.serialize(self)
    }
    fn serialize_seq(self, len: Option<usize>) -> Result<Self> {
        self.len(len)?;
        Ok(self)
    }
    fn serialize_tuple(self, _len: usize) -> Result<Self> {
        Ok(self)
    }
    fn serialize_tuple_struct(self, _name: &'static str, _len: usize) -> Result<Self> {
        Ok(self)
    }
    fn serialize_tuple_variant(self, _name: &'static str, index: u32, _variant: &'static str, _len: usize) -> Result<Self> {
        self.uint(u64::from(index))?;
        Ok(self)
    }
    fn serialize_map(self, len: Option<usize>) -> Result<Self> {
        self.len(len)?;
        Ok(self)
    }
    fn serialize_struct(self, _name: &'static str, _len: usize) -> Result<Self> {
        Ok(self)
    }
    fn serialize_struct_variant(self, _name: &'static str, index: u32, _variant: &'static str, _len: usize) -> Result<Self> {
        self.uint(u64::from(index))?;
        Ok(self)
    }
}

impl ser::SerializeSeq for &mut Writer {
    type Ok = ();
    type Error = Error;
    fn serialize_element<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<()> {
        value.serialize(&mut **self)
    }
    fn end(self) -> Result<()> {
        Ok(())
    }
}

impl ser::SerializeTuple for &mut Writer {
    type Ok = ();
    type Error = Error;
    fn serialize_element<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<()> {
        value.serialize(&mut **self)
    }
    fn end(self) -> Result<()> {
        Ok(())
    }
}

impl ser::SerializeTupleStruct for &mut Writer {
    type Ok = ();
    type Error = Error;
    fn serialize_field<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<()> {
        value.serialize(&mut **self)
    }
    fn end(self) -> Result<()> {
        Ok(())
    }
}

impl ser::SerializeTupleVariant for &mut Writer {
    type Ok = ();
    type Error = Error;
    fn serialize_field<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<()> {
        value.serialize(&mut **self)
    }
    fn end(self) -> Result<()> {
        Ok(())
    }
}

impl ser::SerializeMap for &mut Writer {
    type Ok = ();
    type Error = Error;
    fn serialize_key<T: ?Sized + Serialize>(&mut self, key: &T) -> Result<()> {
        key.serialize(&mut **self)
    }
    fn serialize_value<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<()> {
        value.serialize(&mut **self)
    }
    fn end(self) -> Result<()> {
        Ok(())
    }
}

impl ser::SerializeStruct for &mut Writer {
    type Ok = ();
    type Error = Error;
    fn serialize_field<T: ?Sized + Serialize>(&mut self, _key: &'static str, value: &T) -> Result<()> {
        value.serialize(&mut **self)
    }
    fn end(self) -> Result<()> {
        Ok(())
    }
}

impl ser::SerializeStructVariant for &mut Writer {
    type Ok = ();
    type Error = Error;
    fn serialize_field<T: ?Sized + Serialize>(&mut self, _key: &'static str, value: &T) -> Result<()> {
        value.serialize(&mut **self)
    }
    fn end(self) -> Result<()> {
        Ok(())
    }
}

// ── 読む ─────────────────────────────────────────────────────────────────────

/// [`to_bytes`] が書いたバイト列を読む。途中で終わる・余る・範囲の外を指すものはエラー。
pub fn from_bytes<T: DeserializeOwned>(data: &[u8]) -> Result<T> {
    let mut r = Reader { data, pos: 0, strings: Vec::new() };
    let n = r.len()?;
    for _ in 0..n {
        let len = r.len()?;
        let s = std::str::from_utf8(r.take(len)?).map_err(|_| Error("a string is not UTF-8".to_string()))?;
        r.strings.push(s);
    }
    let value = T::deserialize(&mut r)?;
    if r.pos != data.len() {
        return Err(Error(format!("{} byte(s) are left over", data.len() - r.pos)));
    }
    Ok(value)
}

struct Reader<'de> {
    data: &'de [u8],
    pos: usize,
    strings: Vec<&'de str>,
}

impl<'de> Reader<'de> {
    fn take(&mut self, n: usize) -> Result<&'de [u8]> {
        let end = self.pos.checked_add(n).filter(|&e| e <= self.data.len()).ok_or_else(|| Error("unexpected end".to_string()))?;
        let s = &self.data[self.pos..end];
        self.pos = end;
        Ok(s)
    }

    fn uint(&mut self) -> Result<u64> {
        let (mut v, mut shift) = (0u64, 0);
        loop {
            let b = self.take(1)?[0];
            if shift > 63 {
                return Err(Error("an integer is too long".to_string()));
            }
            v |= u64::from(b & 0x7f) << shift;
            if b & 0x80 == 0 {
                return Ok(v);
            }
            shift += 7;
        }
    }

    fn int(&mut self) -> Result<i64> {
        let v = self.uint()?;
        Ok((v >> 1) as i64 ^ -((v & 1) as i64))
    }

    /// 後ろに続くものの数。中身は 1 つ 1 バイト以上とは限らない（単位型）が、残りのバイト数より大きい数を前もって確保しない（[`Items`]）
    fn len(&mut self) -> Result<usize> {
        usize::try_from(self.uint()?).map_err(|_| Error("a length is too large".to_string()))
    }

    fn string(&mut self) -> Result<&'de str> {
        let i = self.len()?;
        self.strings.get(i).copied().ok_or_else(|| Error("a string number is out of range".to_string()))
    }
}

macro_rules! read_int {
    ($($method:ident $visit:ident $read:ident)*) => {$(
        fn $method<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
            visitor.$visit(self.$read()?)
        }
    )*};
}

impl<'de> de::Deserializer<'de> for &mut Reader<'de> {
    type Error = Error;

    read_int! {
        deserialize_i8 visit_i64 int
        deserialize_i16 visit_i64 int
        deserialize_i32 visit_i64 int
        deserialize_i64 visit_i64 int
        deserialize_u8 visit_u64 uint
        deserialize_u16 visit_u64 uint
        deserialize_u32 visit_u64 uint
        deserialize_u64 visit_u64 uint
    }

    fn deserialize_any<V: Visitor<'de>>(self, _visitor: V) -> Result<V::Value> {
        Err(Error("the format does not record types".to_string()))
    }
    fn deserialize_ignored_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        self.deserialize_any(visitor)
    }
    fn deserialize_identifier<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        self.deserialize_any(visitor)
    }
    fn deserialize_bool<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        match self.uint()? {
            0 => visitor.visit_bool(false),
            1 => visitor.visit_bool(true),
            n => Err(Error(format!("{n} is not a bool"))),
        }
    }
    fn deserialize_f32<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        self.deserialize_f64(visitor)
    }
    fn deserialize_f64<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        let b = self.take(8)?;
        visitor.visit_f64(f64::from_bits(u64::from_le_bytes(b.try_into().expect("8 bytes"))))
    }
    fn deserialize_char<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        let c = u32::try_from(self.uint()?).ok().and_then(char::from_u32);
        visitor.visit_char(c.ok_or_else(|| Error("not a character".to_string()))?)
    }
    fn deserialize_str<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        visitor.visit_borrowed_str(self.string()?)
    }
    fn deserialize_string<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        self.deserialize_str(visitor)
    }
    fn deserialize_bytes<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        let n = self.len()?;
        visitor.visit_borrowed_bytes(self.take(n)?)
    }
    fn deserialize_byte_buf<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        self.deserialize_bytes(visitor)
    }
    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        match self.uint()? {
            0 => visitor.visit_none(),
            1 => visitor.visit_some(self),
            n => Err(Error(format!("{n} is not an option tag"))),
        }
    }
    fn deserialize_unit<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        visitor.visit_unit()
    }
    fn deserialize_unit_struct<V: Visitor<'de>>(self, _name: &'static str, visitor: V) -> Result<V::Value> {
        visitor.visit_unit()
    }
    fn deserialize_newtype_struct<V: Visitor<'de>>(self, _name: &'static str, visitor: V) -> Result<V::Value> {
        visitor.visit_newtype_struct(self)
    }
    fn deserialize_seq<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        let left = self.len()?;
        visitor.visit_seq(Items { r: self, left })
    }
    fn deserialize_tuple<V: Visitor<'de>>(self, len: usize, visitor: V) -> Result<V::Value> {
        visitor.visit_seq(Items { r: self, left: len })
    }
    fn deserialize_tuple_struct<V: Visitor<'de>>(self, _name: &'static str, len: usize, visitor: V) -> Result<V::Value> {
        self.deserialize_tuple(len, visitor)
    }
    fn deserialize_map<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        let left = self.len()?;
        visitor.visit_map(Items { r: self, left })
    }
    fn deserialize_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value> {
        self.deserialize_tuple(fields.len(), visitor)
    }
    fn deserialize_enum<V: Visitor<'de>>(
        self,
        _name: &'static str,
        _variants: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value> {
        visitor.visit_enum(self)
    }
    fn is_human_readable(&self) -> bool {
        false
    }
}

/// 列・表・構造体の中身を順に読む。
struct Items<'a, 'de> {
    r: &'a mut Reader<'de>,
    left: usize,
}

impl Items<'_, '_> {
    /// 前もって確保してよい数（壊れたデータの大きな数で確保しないよう、残りのバイト数まで）
    fn hint(&self) -> Option<usize> {
        Some(self.left.min(self.r.data.len() - self.r.pos))
    }
}

impl<'de> de::SeqAccess<'de> for Items<'_, 'de> {
    type Error = Error;
    fn next_element_seed<T: DeserializeSeed<'de>>(&mut self, seed: T) -> Result<Option<T::Value>> {
        if self.left == 0 {
            return Ok(None);
        }
        self.left -= 1;
        seed.deserialize(&mut *self.r).map(Some)
    }
    fn size_hint(&self) -> Option<usize> {
        self.hint()
    }
}

impl<'de> de::MapAccess<'de> for Items<'_, 'de> {
    type Error = Error;
    fn next_key_seed<K: DeserializeSeed<'de>>(&mut self, seed: K) -> Result<Option<K::Value>> {
        de::SeqAccess::next_element_seed(self, seed)
    }
    fn next_value_seed<V: DeserializeSeed<'de>>(&mut self, seed: V) -> Result<V::Value> {
        seed.deserialize(&mut *self.r)
    }
    fn size_hint(&self) -> Option<usize> {
        self.hint()
    }
}

impl<'de> de::EnumAccess<'de> for &mut Reader<'de> {
    type Error = Error;
    type Variant = Self;
    fn variant_seed<V: DeserializeSeed<'de>>(self, seed: V) -> Result<(V::Value, Self)> {
        let index = u32::try_from(self.uint()?).map_err(|_| Error("a variant number is too large".to_string()))?;
        let index: de::value::U32Deserializer<Error> = index.into_deserializer();
        Ok((seed.deserialize(index)?, self))
    }
}

impl<'de> de::VariantAccess<'de> for &mut Reader<'de> {
    type Error = Error;
    fn unit_variant(self) -> Result<()> {
        Ok(())
    }
    fn newtype_variant_seed<T: DeserializeSeed<'de>>(self, seed: T) -> Result<T::Value> {
        seed.deserialize(self)
    }
    fn tuple_variant<V: Visitor<'de>>(self, len: usize, visitor: V) -> Result<V::Value> {
        de::Deserializer::deserialize_tuple(self, len, visitor)
    }
    fn struct_variant<V: Visitor<'de>>(self, fields: &'static [&'static str], visitor: V) -> Result<V::Value> {
        de::Deserializer::deserialize_tuple(self, fields.len(), visitor)
    }
}

// ── パス ─────────────────────────────────────────────────────────────────────

/// 書くときのファイル名とディレクトリの変え方。
pub struct WritePaths {
    /// 構文解析に渡したファイル名 → 書くファイル名
    pub files: HashMap<String, String>,
    /// 入口のディレクトリ（絶対パス）
    pub entry_dir: PathBuf,
    /// 写しを読む機械（パスの区切りをその OS のものにする・full_compile_plan.md 8-2）
    pub target: Target,
}

impl WritePaths {
    /// 書くファイル名。表に無いもの（Python の型スタブなど）は、実在するファイルなら入口のディレクトリからの相対、ほか（`<builtins>` や空）は
    /// そのまま。
    pub fn shown(&self, file: &str) -> String {
        if let Some(s) = self.files.get(file) {
            return s.clone();
        }
        let path = Path::new(file);
        if path.is_file() { self.target.path_text(&self.relative(path)) } else { file.to_string() }
    }

    fn relative(&self, path: &Path) -> PathBuf {
        crate::module_path::relative_to(&crate::module_path::absolute(path), &self.entry_dir)
    }
}

/// 読むときの状態。
struct ReadPaths {
    entry_dir: PathBuf,
    /// 読んだファイル名（文字列の表の中の位置 → 共有する文字列）。式の位置は数が多いので、1 つずつ確保しない
    files: Vec<(usize, Arc<str>)>,
}

thread_local! {
    static WRITING: RefCell<Option<WritePaths>> = const { RefCell::new(None) };
    static READING: RefCell<Option<ReadPaths>> = const { RefCell::new(None) };
}

/// `paths` でファイル名とディレクトリを変えながら [`to_bytes`] で書く。
pub fn write_with_paths<T: Serialize>(value: &T, paths: WritePaths) -> Result<Vec<u8>> {
    WRITING.with(|w| *w.borrow_mut() = Some(paths));
    let out = to_bytes(value);
    WRITING.with(|w| *w.borrow_mut() = None);
    out
}

/// 入口のディレクトリを `entry_dir`（絶対パス）として [`from_bytes`] で読む。
pub fn read_with_paths<T: DeserializeOwned>(data: &[u8], entry_dir: &Path) -> Result<T> {
    READING.with(|r| *r.borrow_mut() = Some(ReadPaths { entry_dir: entry_dir.to_path_buf(), files: Vec::new() }));
    let value = from_bytes(data);
    READING.with(|r| *r.borrow_mut() = None);
    value
}

/// `Span::file`。
pub mod file_name {
    use super::*;

    pub fn serialize<S: ser::Serializer>(file: &Arc<str>, s: S) -> std::result::Result<S::Ok, S::Error> {
        WRITING.with(|w| match &mut *w.borrow_mut() {
            Some(p) => {
                if !p.files.contains_key(&**file) {
                    // 覚えておく（同じ名前は何度も出る。ファイルを見るのは 1 度だけ）
                    let shown = p.shown(file);
                    p.files.insert(file.to_string(), shown);
                }
                s.serialize_str(&p.files[&**file])
            }
            None => s.serialize_str(file),
        })
    }

    pub fn deserialize<'de, D: de::Deserializer<'de>>(d: D) -> std::result::Result<Arc<str>, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Arc<str>;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a file name")
            }
            fn visit_borrowed_str<E: de::Error>(self, s: &'de str) -> std::result::Result<Arc<str>, E> {
                READING.with(|r| {
                    let mut r = r.borrow_mut();
                    let Some(p) = r.as_mut() else { return Ok(s.into()) };
                    // 直前と同じファイルのことが多いので、後ろから探す
                    let at = s.as_ptr() as usize;
                    if let Some(i) = p.files.iter().rposition(|(a, f)| *a == at && f.len() == s.len()) {
                        let last = p.files.len() - 1;
                        p.files.swap(i, last);
                        return Ok(p.files[last].1.clone());
                    }
                    let f: Arc<str> = s.into();
                    p.files.push((at, f.clone()));
                    Ok(f)
                })
            }
        }
        d.deserialize_str(V)
    }
}

/// `ImportOrigin::base_dir`。
pub mod base_dir {
    use super::*;

    pub fn serialize<S: ser::Serializer>(dir: &Option<PathBuf>, s: S) -> std::result::Result<S::Ok, S::Error> {
        let rel = dir.as_ref().map(|d| {
            let (rel, target) = WRITING.with(|w| w.borrow().as_ref().map_or_else(|| (d.clone(), Target::HOST), |p| (p.relative(d), p.target)));
            let unicode = rel.to_str().is_some();
            unicode.then(|| target.path_text(&rel)).ok_or_else(|| ser::Error::custom(format!("'{}' is not a Unicode path", d.display())))
        });
        rel.transpose()?.serialize(s)
    }

    pub fn deserialize<'de, D: de::Deserializer<'de>>(d: D) -> std::result::Result<Option<PathBuf>, D::Error> {
        let rel: Option<String> = de::Deserialize::deserialize(d)?;
        Ok(rel.map(|rel| {
            READING.with(|r| match &*r.borrow() {
                Some(p) => crate::module_path::normalize(&p.entry_dir.join(rel)),
                None => PathBuf::from(rel),
            })
        }))
    }
}

/// 並びの決まらない表と集合を、鍵の順に書く（同じプログラムから同じバイト列を作る）。
pub mod sorted {
    use super::*;
    use std::collections::HashSet;

    pub trait Sorted {
        fn write<S: ser::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error>;
    }

    impl<K: Ord + Serialize, V: Serialize> Sorted for HashMap<K, V> {
        fn write<S: ser::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
            let mut items: Vec<(&K, &V)> = self.iter().collect();
            items.sort_by(|a, b| a.0.cmp(b.0));
            s.collect_map(items)
        }
    }

    impl<K: Ord + Serialize> Sorted for HashSet<K> {
        fn write<S: ser::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
            let mut items: Vec<&K> = self.iter().collect();
            items.sort();
            s.collect_seq(items)
        }
    }

    pub fn serialize<T: Sorted, S: ser::Serializer>(t: &T, s: S) -> std::result::Result<S::Ok, S::Error> {
        t.write(s)
    }

    pub fn deserialize<'de, T: de::Deserialize<'de>, D: de::Deserializer<'de>>(d: D) -> std::result::Result<T, D::Error> {
        T::deserialize(d)
    }
}

/// `Arc` に入れた値は、中身を書く（読んだ側は新しく包む）。`#[serde(with = "crate::image_codec::shared")]`
pub mod shared {
    use super::*;
    use std::sync::Arc;

    pub fn serialize<T: Serialize, S: ser::Serializer>(t: &Arc<T>, s: S) -> std::result::Result<S::Ok, S::Error> {
        T::serialize(t, s)
    }

    pub fn deserialize<'de, T: de::Deserialize<'de>, D: de::Deserializer<'de>>(d: D) -> std::result::Result<Arc<T>, D::Error> {
        T::deserialize(d).map(Arc::new)
    }
}

impl Serialize for SharedText {
    fn serialize<S: ser::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        s.serialize_str(self)
    }
}

impl<'de> de::Deserialize<'de> for SharedText {
    fn deserialize<D: de::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        Ok(<&'de str>::deserialize(d)?.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::token::Span;

    #[test]
    fn values_come_back() {
        let ints = vec![0i64, 1, -1, 63, -64, 64, i64::MAX, i64::MIN];
        let text = vec![Some("あ".to_string()), None, Some(String::new()), Some("あ".to_string())];
        let map: HashMap<String, (bool, f64)> = [("a".to_string(), (true, -0.5)), ("b".to_string(), (false, f64::INFINITY))].into();
        let value = (ints, text, map, u64::MAX, 'x');
        let bytes = to_bytes(&value).unwrap();
        type T = (Vec<i64>, Vec<Option<String>>, HashMap<String, (bool, f64)>, u64, char);
        assert_eq!(from_bytes::<T>(&bytes).unwrap(), value);
        // 途中で終わる・余る
        assert!(from_bytes::<T>(&bytes[..bytes.len() - 1]).is_err());
        assert!(from_bytes::<T>(&[&bytes[..], &[0]].concat()).is_err());
    }

    /// ファイル名は書くときに変わり、読んだものは 1 つの文字列を共有する。
    #[test]
    fn file_names_are_mapped_and_shared() {
        let span = |line| Span { file: "C:/work/run.ar".into(), line, col: 1 };
        let paths = WritePaths { files: [("C:/work/run.ar".to_string(), "run.ar".to_string())].into(), entry_dir: "C:/work".into(), target: Target::HOST };
        let bytes = write_with_paths(&vec![span(1), span(2)], paths).unwrap();
        let back: Vec<Span> = read_with_paths(&bytes, Path::new("C:/other")).unwrap();
        assert_eq!((&*back[0].file, back[1].line), ("run.ar", 2));
        assert!(Arc::ptr_eq(&back[0].file, &back[1].file));
    }
}
