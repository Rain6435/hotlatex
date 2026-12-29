//! Conversion helpers between Rust DTOs and JavaScript values / typed arrays.

use js_sys::{Object, Reflect, Uint8Array, Uint8ClampedArray};
use serde::Serialize;
use serde::de::DeserializeOwned;
use wasm_bindgen::JsValue;

use crate::error::WasmError;
use crate::types::{ConvertedFigure, OpenRootResult, PatchResult, RenderedBitmap, WasmSourceHit};

/// Deserializes an optional JS object into `T`, returning `T::default()` for `undefined`/`null`.
pub(crate) fn from_optional_js<T>(value: JsValue, context: &str) -> Result<T, WasmError>
where
    T: DeserializeOwned + Default,
{
    if value.is_undefined() || value.is_null() {
        return Ok(T::default());
    }
    serde_wasm_bindgen::from_value(value).map_err(|err| WasmError::InvalidArgument {
        message: format!("invalid {context}: {err}"),
    })
}

/// Serializes `value` using `json_compatible()` so `Option::None` becomes `null` and plain JS
/// objects/arrays are produced without BigInt surprises.
pub(crate) fn to_js_compat<T: Serialize + ?Sized>(value: &T) -> Result<JsValue, WasmError> {
    let serializer = serde_wasm_bindgen::Serializer::json_compatible();
    value
        .serialize(&serializer)
        .map_err(|err| WasmError::Serialization {
            message: err.to_string(),
        })
}

fn set_prop(obj: &Object, key: &str, value: &JsValue) -> Result<(), WasmError> {
    Reflect::set(obj, &JsValue::from_str(key), value)
        .map(|_| ())
        .map_err(|err| WasmError::Serialization {
            message: format!("failed to set JS property '{key}': {err:?}"),
        })
}

/// Converts [`OpenRootResult`] into a JS object containing a true `Uint8Array` for `pdfBytes`.
pub(crate) fn open_root_to_js(res: OpenRootResult) -> Result<JsValue, WasmError> {
    let obj = Object::new();
    set_prop(
        &obj,
        "pageCount",
        &JsValue::from_f64(f64::from(res.page_count)),
    )?;
    set_prop(&obj, "revision", &JsValue::from_f64(res.revision as f64))?;
    let pdf_bytes = Uint8Array::from(res.pdf_bytes.as_slice());
    set_prop(&obj, "pdfBytes", &pdf_bytes.into())?;
    set_prop(&obj, "pageSizes", &to_js_compat(&res.page_sizes)?)?;
    set_prop(&obj, "diagnostics", &to_js_compat(&res.diagnostics)?)?;
    set_prop(&obj, "converged", &JsValue::from_bool(res.converged))?;
    Ok(obj.into())
}

/// Converts [`PatchResult`] into a JS object containing a true `Uint8Array` for `patchBytes` and
/// JS `number`s for `revision` / `baseOffset`.
pub(crate) fn patch_result_to_js(res: PatchResult) -> Result<JsValue, WasmError> {
    let obj = Object::new();
    set_prop(&obj, "changed", &JsValue::from_bool(res.changed))?;
    set_prop(&obj, "converged", &JsValue::from_bool(res.converged))?;
    set_prop(&obj, "revision", &JsValue::from_f64(res.revision as f64))?;
    set_prop(
        &obj,
        "baseOffset",
        &JsValue::from_f64(res.base_offset as f64),
    )?;
    let patch_bytes = Uint8Array::from(res.patch_bytes.as_slice());
    set_prop(&obj, "patchBytes", &patch_bytes.into())?;
    set_prop(&obj, "dirtyRects", &to_js_compat(&res.dirty_rects)?)?;
    set_prop(
        &obj,
        "invalidatedTiles",
        &to_js_compat(&res.invalidated_tiles)?,
    )?;
    set_prop(&obj, "diagnostics", &to_js_compat(&res.diagnostics)?)?;
    set_prop(
        &obj,
        "pageCount",
        &JsValue::from_f64(f64::from(res.page_count)),
    )?;
    set_prop(&obj, "pageSizes", &to_js_compat(&res.page_sizes)?)?;
    set_prop(
        &obj,
        "latencyMs",
        &JsValue::from_f64(f64::from(res.latency_ms)),
    )?;
    set_prop(&obj, "compacted", &JsValue::from_bool(res.compacted))?;
    Ok(obj.into())
}

/// Converts [`RenderedBitmap`] into a JS object containing a true `Uint8ClampedArray` for `rgba`.
pub(crate) fn bitmap_to_js(bmp: RenderedBitmap) -> Result<JsValue, WasmError> {
    let obj = Object::new();
    set_prop(&obj, "width", &JsValue::from_f64(f64::from(bmp.width)))?;
    set_prop(&obj, "height", &JsValue::from_f64(f64::from(bmp.height)))?;
    set_prop(&obj, "offsetX", &JsValue::from_f64(f64::from(bmp.offset_x)))?;
    set_prop(&obj, "offsetY", &JsValue::from_f64(f64::from(bmp.offset_y)))?;
    let rgba = Uint8ClampedArray::from(bmp.rgba.as_slice());
    set_prop(&obj, "rgba", &rgba.into())?;
    Ok(obj.into())
}

/// Converts [`ConvertedFigure`] into a JS object containing a `Uint8Array` or `null` for `pdf`.
pub(crate) fn figure_to_js(figure: ConvertedFigure) -> Result<JsValue, WasmError> {
    let obj = Object::new();
    let pdf = figure.pdf.as_deref().map(Uint8Array::from);
    set_prop(&obj, "pdf", &pdf.map_or(JsValue::NULL, JsValue::from))?;
    set_prop(&obj, "warnings", &to_js_compat(&figure.warnings)?)?;
    Ok(obj.into())
}

/// Converts an optional [`WasmSourceHit`] into a JS object or `null`.
pub(crate) fn source_hit_to_js(hit: Option<WasmSourceHit>) -> Result<JsValue, WasmError> {
    match hit {
        Some(h) => to_js_compat(&h),
        None => Ok(JsValue::NULL),
    }
}
