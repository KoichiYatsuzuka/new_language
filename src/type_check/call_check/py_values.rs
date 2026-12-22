// type_check/call_check/py_values.rs — Python の値との境界: `py_list` などのメソッドの型と、Arrow のコレクションを渡すエラー。

use super::*;

impl TypeChecker {
    /// CPython のオブジェクトと型で分かるか（Python のモジュール・そのクラスとインスタンス・`py_list` など・D-12・2-11）。
    pub(in crate::type_check) fn is_python_value(&self, ty: &InferredType) -> bool {
        match ty {
            InferredType::PyNamespace(_) => true,
            InferredType::PyList(_) | InferredType::PyDict(..) | InferredType::PySet(_) => true,
            InferredType::NamedInstance(n) | InferredType::GenericInstance { name: n, .. } => self.registry.is_cpython_class(n),
            InferredType::TypeValOf(inner) => self.is_python_value(inner),
            _ => false,
        }
    }

    /// Python へ渡す値の型 `ty` が Arrow の list / dict / set を含めば `ArrowCollectionToPython`（D-12・2-11）。リテラルも同じ
    /// （`np.array([1, 2] => py_list[int])` と書く）。
    pub(in crate::type_check) fn check_no_arrow_collection_to_python(&mut self, ty: &InferredType, context: String) {
        if let Some(convert_to) = crate::type_check::builtin_method_types::arrow_collection_as_python(ty) {
            self.report_error(StaticTypeError {
                kind: TypeErrorKind::Operation(OperationError::ArrowCollectionToPython { got: ty.clone(), convert_to, context }),
                span: None,
            });
        }
    }
}
