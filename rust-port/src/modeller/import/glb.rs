//! Bounded native glTF 2.0 binary import. No image decoding, welding or height normalization.
//!
//! Core triangle primitives, dense accessors and embedded PNG/JPEG resources are supported.
//! Each glTF primitive retains its own mesh; nodes instance those meshes. Material definitions
//! retain their glTF fields plus `_fmodeller_gltf` texture/sampler lookup tables. Texture storage
//! follows glTF *image* indices (a glTF texture selects an image and an optional sampler).
use crate::modeller::mesh::{
    Diagnostic, IDENTITY, ImportOptions, Material, Matrix4, Mesh, ModelAsset, ModelError,
    ModelObject, ModelResult, Texture,
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use std::{borrow::Cow, collections::BTreeSet, mem::size_of};

const CONVERSION: Matrix4 = [
    [1000.0, 0.0, 0.0, 0.0],
    [0.0, 0.0, -1000.0, 0.0],
    [0.0, 1000.0, 0.0, 0.0],
    [0.0, 0.0, 0.0, 1.0],
];
const INVERSE_CONVERSION: Matrix4 = [
    [0.001, 0.0, 0.0, 0.0],
    [0.0, 0.0, 0.001, 0.0],
    [0.0, -0.001, 0.0, 0.0],
    [0.0, 0.0, 0.0, 1.0],
];

fn invalid(field: &str, message: impl Into<String>) -> ModelError {
    let mut e = ModelError::new("invalid_glb", message, 2);
    e.field = Some(field.into());
    e
}
fn unsupported(field: &str, message: impl Into<String>) -> ModelError {
    let mut e = ModelError::new("unsupported_glb", message, 2);
    e.field = Some(field.into());
    e.hint = "Use an explicit evaluated Blender export retaining geometry and embedded resources."
        .into();
    e
}
fn limit(field: &str) -> ModelError {
    let mut e = ModelError::new("import_budget_exceeded", format!("GLB exceeds {field}"), 2);
    e.field = Some(field.into());
    e.hint =
        format!("Reduce input complexity or adjust the {field} budget, then retry the source.");
    e
}
fn add(a: usize, b: usize, field: &str) -> ModelResult<usize> {
    a.checked_add(b)
        .ok_or_else(|| invalid(field, "Offset/count overflow"))
}
fn mul(a: usize, b: usize, field: &str) -> ModelResult<usize> {
    a.checked_mul(b)
        .ok_or_else(|| invalid(field, "Byte/count overflow"))
}
struct Budget {
    used: u64,
    max: u64,
}
impl Budget {
    fn charge(&mut self, count: usize, width: usize) -> ModelResult<()> {
        let n = count
            .checked_mul(width)
            .ok_or_else(|| limit("max_decoded_bytes"))?;
        let n = u64::try_from(n).map_err(|_| limit("max_decoded_bytes"))?;
        self.used = self
            .used
            .checked_add(n)
            .ok_or_else(|| limit("max_decoded_bytes"))?;
        if self.used > self.max {
            return Err(limit("max_decoded_bytes"));
        }
        Ok(())
    }
}
fn object<'a>(v: &'a Value, field: &str) -> ModelResult<&'a serde_json::Map<String, Value>> {
    v.as_object()
        .ok_or_else(|| invalid(field, "Expected an object"))
}
fn array<'a>(v: &'a Value, key: &str) -> ModelResult<&'a [Value]> {
    match v.get(key) {
        None => Ok(&[]),
        Some(v) => v
            .as_array()
            .map(Vec::as_slice)
            .ok_or_else(|| invalid(key, "Expected an array")),
    }
}
fn uint(v: &Value, field: &str) -> ModelResult<usize> {
    v.as_u64()
        .and_then(|n| usize::try_from(n).ok())
        .ok_or_else(|| invalid(field, "Expected a nonnegative machine-sized integer"))
}
fn required(v: &Value, key: &str) -> ModelResult<usize> {
    uint(
        v.get(key)
            .ok_or_else(|| invalid(key, "Missing required integer"))?,
        key,
    )
}
fn optional(v: &Value, key: &str, default: usize) -> ModelResult<usize> {
    v.get(key).map_or(Ok(default), |v| uint(v, key))
}
fn name(v: &Value, fallback: &str, budget: &mut Budget) -> ModelResult<String> {
    let name = match v.get("name") {
        None => fallback,
        Some(v) => v
            .as_str()
            .ok_or_else(|| invalid("name", "Expected a string"))?,
    };
    budget.charge(name.len(), 1)?;
    Ok(name.into())
}
fn word(bytes: &[u8], offset: usize) -> ModelResult<u32> {
    let end = add(offset, 4, "header")?;
    let b = bytes
        .get(offset..end)
        .ok_or_else(|| invalid("header", "Truncated GLB word"))?;
    Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}
fn chunks(bytes: &[u8]) -> ModelResult<(&[u8], Option<&[u8]>)> {
    if word(bytes, 0)? != 0x46546c67 || word(bytes, 4)? != 2 {
        return Err(invalid("header", "Expected GLB magic and version 2"));
    }
    if word(bytes, 8)? as u64 != bytes.len() as u64 {
        return Err(invalid(
            "header.length",
            "Declared length differs from exact input bytes",
        ));
    }
    let mut offset = 12;
    let mut json = None;
    let mut bin = None;
    while offset < bytes.len() {
        let length = word(bytes, offset)? as usize;
        let kind = word(bytes, add(offset, 4, "chunk")?)?;
        let start = add(offset, 8, "chunk")?;
        let end = add(start, length, "chunk")?;
        let data = bytes
            .get(start..end)
            .ok_or_else(|| invalid("chunk", "Chunk extends past GLB"))?;
        if length % 4 != 0 {
            return Err(invalid(
                "chunk.length",
                "Chunks must have four-byte alignment",
            ));
        }
        match kind {
            0x4e4f534a if offset == 12 && json.is_none() => json = Some(data),
            0x004e4942 if json.is_some() && bin.is_none() => bin = Some(data),
            0x4e4f534a | 0x004e4942 => {
                return Err(invalid(
                    "chunk.type",
                    "Duplicate or out-of-order known GLB chunk",
                ));
            }
            // Forward-compatible chunks remain in the caller's exact source bytes. Their
            // framing is checked above, but this importer does not interpret their payload.
            _ if json.is_some() => {}
            _ => {
                return Err(invalid("chunk.type", "The first GLB chunk must be JSON"));
            }
        }
        offset = end;
    }
    Ok((
        json.ok_or_else(|| invalid("chunk", "Missing JSON chunk"))?,
        bin,
    ))
}

fn data_uri<'a>(uri: &'a str, allowed_mimes: &[&str]) -> ModelResult<(&'a str, &'a str, usize)> {
    let (header, encoded) = uri
        .split_once(',')
        .ok_or_else(|| unsupported("uri", "External or malformed resource URI"))?;
    let mime = header
        .strip_prefix("data:")
        .and_then(|s| s.strip_suffix(";base64"))
        .ok_or_else(|| unsupported("uri", "Only embedded base64 resource URIs are supported"))?;
    if !allowed_mimes.contains(&mime) {
        return Err(unsupported(
            "uri",
            format!("Unsupported embedded resource MIME type {mime}"),
        ));
    }
    if encoded.len() % 4 != 0 {
        return Err(invalid("uri", "Base64 must have canonical padding"));
    }
    let padding = encoded
        .as_bytes()
        .iter()
        .rev()
        .take_while(|&&b| b == b'=')
        .count();
    if padding > 2 {
        return Err(invalid("uri", "Invalid base64 padding"));
    }
    let length = mul(encoded.len() / 4, 3, "uri")?
        .checked_sub(padding)
        .ok_or_else(|| invalid("uri", "Invalid base64 length"))?;
    Ok((mime, encoded, length))
}
fn decode(encoded: &str, length: usize) -> ModelResult<Vec<u8>> {
    // The caller charges the exact decoded length before this allocation.
    let mut result = vec![0; length];
    let written = STANDARD
        .decode_slice(encoded, &mut result)
        .map_err(|e| invalid("uri", format!("Invalid base64 resource: {e}")))?;
    if written != length {
        return Err(invalid("uri", "Base64 decoded length mismatch"));
    }
    Ok(result)
}

struct View {
    buffer: usize,
    start: usize,
    length: usize,
    stride: Option<usize>,
    target: Option<usize>,
}
struct Accessor {
    source_index: usize,
    view: usize,
    offset: usize,
    count: usize,
    components: usize,
    component: usize,
    width: usize,
    stride: usize,
    normalized: bool,
}
impl Accessor {
    fn values(
        &self,
        index: usize,
        views: &[View],
        buffers: &[Cow<'_, [u8]>],
    ) -> ModelResult<[f64; 4]> {
        if index >= self.count {
            return Err(invalid("accessor", "Element out of bounds"));
        }
        let v = &views[self.view];
        // All products and extents are prevalidated when constructing this accessor.
        let start = v.start + self.offset + index * self.stride;
        let mut result = [0.0; 4];
        for (c, value) in result.iter_mut().enumerate().take(self.components) {
            let b = &buffers[v.buffer][start + c * self.width..start + (c + 1) * self.width];
            *value = match self.component {
                5120 => {
                    let x = b[0] as i8 as f64;
                    if self.normalized {
                        (x / 127.0).max(-1.0)
                    } else {
                        x
                    }
                }
                5121 => {
                    let x = b[0] as f64;
                    if self.normalized { x / 255.0 } else { x }
                }
                5122 => {
                    let x = i16::from_le_bytes([b[0], b[1]]) as f64;
                    if self.normalized {
                        (x / 32767.0).max(-1.0)
                    } else {
                        x
                    }
                }
                5123 => {
                    let x = u16::from_le_bytes([b[0], b[1]]) as f64;
                    if self.normalized { x / 65535.0 } else { x }
                }
                5125 => u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f64,
                5126 => f32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f64,
                _ => unreachable!("validated component type"),
            };
            if !value.is_finite() {
                return Err(invalid(
                    &format!("accessors[{}]", self.source_index),
                    format!("Nonfinite value at element {index}, component {c}"),
                ));
            }
        }
        Ok(result)
    }
}
fn read_views(
    root: &Value,
    buffers: &[Cow<'_, [u8]>],
    budget: &mut Budget,
) -> ModelResult<Vec<View>> {
    let source = array(root, "bufferViews")?;
    budget.charge(source.len(), size_of::<View>())?;
    let mut result = Vec::with_capacity(source.len());
    for v in source {
        object(v, "bufferViews")?;
        reject_extensions(v, "bufferViews.extensions")?;
        let buffer = required(v, "buffer")?;
        let bytes = buffers
            .get(buffer)
            .ok_or_else(|| invalid("bufferViews.buffer", "Missing buffer"))?;
        let start = optional(v, "byteOffset", 0)?;
        let length = required(v, "byteLength")?;
        if length == 0 || add(start, length, "bufferViews")? > bytes.len() {
            return Err(invalid("bufferViews", "Empty or out-of-bounds buffer view"));
        }
        let stride = v
            .get("byteStride")
            .map(|x| uint(x, "byteStride"))
            .transpose()?;
        if stride.is_some_and(|s| !(4..=252).contains(&s) || s % 4 != 0) {
            return Err(invalid(
                "bufferViews.byteStride",
                "Stride must be a multiple of four in 4..=252",
            ));
        }
        let target = v.get("target").map(|x| uint(x, "target")).transpose()?;
        if target.is_some_and(|t| t != 34962 && t != 34963) {
            return Err(invalid("bufferViews.target", "Unknown buffer target"));
        }
        result.push(View {
            buffer,
            start,
            length,
            stride,
            target,
        });
    }
    Ok(result)
}
fn read_accessors(root: &Value, views: &[View], budget: &mut Budget) -> ModelResult<Vec<Accessor>> {
    let source = array(root, "accessors")?;
    budget.charge(source.len(), size_of::<Accessor>())?;
    let mut result = Vec::with_capacity(source.len());
    for (source_index, a) in source.iter().enumerate() {
        object(a, "accessors")?;
        reject_extensions(a, "accessors.extensions")?;
        if a.get("sparse").is_some() {
            return Err(unsupported(
                "accessors.sparse",
                "Sparse accessors are not supported",
            ));
        }
        let view = required(a, "bufferView")?;
        let v = views
            .get(view)
            .ok_or_else(|| invalid("accessors.bufferView", "Missing buffer view"))?;
        let component = required(a, "componentType")?;
        let width = match component {
            5120 | 5121 => 1,
            5122 | 5123 => 2,
            5125 | 5126 => 4,
            _ => {
                return Err(unsupported(
                    "accessors.componentType",
                    "Unsupported component type",
                ));
            }
        };
        let components = match a.get("type").and_then(Value::as_str) {
            Some("SCALAR") => 1,
            Some("VEC2") => 2,
            Some("VEC3") => 3,
            Some("VEC4") => 4,
            _ => {
                return Err(unsupported(
                    "accessors.type",
                    "Only scalar and vector accessors are supported",
                ));
            }
        };
        let normalized = match a.get("normalized") {
            None => false,
            Some(v) => v
                .as_bool()
                .ok_or_else(|| invalid("normalized", "Expected a boolean"))?,
        };
        if normalized && matches!(component, 5125 | 5126) {
            return Err(invalid(
                "normalized",
                "FLOAT and UNSIGNED_INT cannot be normalized",
            ));
        }
        let count = required(a, "count")?;
        let offset = optional(a, "byteOffset", 0)?;
        let element = mul(width, components, "accessors")?;
        let stride = v.stride.unwrap_or(element);
        if count == 0
            || stride < element
            || offset % width != 0
            || add(v.start, offset, "accessors")? % width != 0
        {
            return Err(invalid(
                "accessors",
                "Invalid count, stride or component alignment",
            ));
        }
        let extent = add(
            add(offset, mul(count - 1, stride, "accessors")?, "accessors")?,
            element,
            "accessors",
        )?;
        if extent > v.length {
            return Err(invalid("accessors", "Accessor extends past bufferView"));
        }
        for key in ["min", "max"] {
            if let Some(bounds) = a.get(key) {
                let bounds = bounds
                    .as_array()
                    .ok_or_else(|| invalid(key, "Expected component bounds array"))?;
                if bounds.len() != components
                    || bounds
                        .iter()
                        .any(|v| v.as_f64().is_none_or(|x| !x.is_finite()))
                {
                    return Err(invalid(key, "Invalid accessor bounds"));
                }
            }
        }
        result.push(Accessor {
            source_index,
            view,
            offset,
            count,
            components,
            component,
            width,
            stride,
            normalized,
        });
    }
    Ok(result)
}
fn reject_extensions(v: &Value, field: &str) -> ModelResult<()> {
    if let Some(ext) = v.get("extensions") {
        if !object(ext, field)?.is_empty() {
            return Err(unsupported(
                field,
                "Extensions at this location are not supported",
            ));
        }
    }
    Ok(())
}

fn read_buffers<'a>(
    root: &Value,
    bin: Option<&'a [u8]>,
    budget: &mut Budget,
) -> ModelResult<Vec<Cow<'a, [u8]>>> {
    let source = array(root, "buffers")?;
    budget.charge(source.len(), size_of::<Cow<'_, [u8]>>())?;
    let mut result = Vec::with_capacity(source.len());
    let mut bin_used = false;
    for (i, v) in source.iter().enumerate() {
        object(v, "buffers")?;
        reject_extensions(v, "buffers.extensions")?;
        let length = required(v, "byteLength")?;
        if length == 0 {
            return Err(invalid("buffers.byteLength", "Empty buffer"));
        }
        if let Some(uri) = v.get("uri") {
            let uri = uri
                .as_str()
                .ok_or_else(|| invalid("buffers.uri", "Expected URI string"))?;
            let (_, encoded, decoded_len) = data_uri(
                uri,
                &["application/octet-stream", "application/gltf-buffer"],
            )?;
            if decoded_len != length {
                return Err(invalid(
                    "buffers.byteLength",
                    "Data URI length differs from declared buffer length",
                ));
            }
            budget.charge(length, 1)?;
            result.push(Cow::Owned(decode(encoded, length)?));
        } else {
            let data = bin.ok_or_else(|| invalid("buffers", "Missing embedded BIN chunk"))?;
            if i != 0 || bin_used {
                return Err(invalid("buffers", "Only buffer 0 may use the BIN chunk"));
            }
            if data.len() < length
                || data.len() - length > 3
                || data[length..].iter().any(|&b| b != 0)
            {
                return Err(invalid(
                    "buffers.byteLength",
                    "BIN length/padding differs from declared buffer length",
                ));
            }
            bin_used = true;
            result.push(Cow::Borrowed(&data[..length]));
        }
    }
    if bin.is_some() && !bin_used {
        return Err(invalid("buffers", "BIN chunk has no buffer 0 reference"));
    }
    Ok(result)
}
fn read_images(
    root: &Value,
    views: &[View],
    buffers: &[Cow<'_, [u8]>],
    options: &ImportOptions,
    budget: &mut Budget,
) -> ModelResult<Vec<Texture>> {
    let images = array(root, "images")?;
    budget.charge(images.len(), size_of::<Texture>())?;
    let mut result = Vec::with_capacity(images.len());
    let mut total = 0u64;
    for (i, image) in images.iter().enumerate() {
        object(image, "images")?;
        reject_extensions(image, "images.extensions")?;
        let declared_mime = image
            .get("mimeType")
            .map(|v| {
                v.as_str()
                    .ok_or_else(|| invalid("images.mimeType", "Expected MIME string"))
            })
            .transpose()?;
        let (mime, encoded, borrowed, length) = match (image.get("uri"), image.get("bufferView")) {
            (Some(uri), None) => {
                let (mime, data, n) = data_uri(
                    uri.as_str()
                        .ok_or_else(|| invalid("images.uri", "Expected URI string"))?,
                    &["image/png", "image/jpeg"],
                )?;
                if declared_mime.is_some_and(|m| m != mime) {
                    return Err(invalid("images.mimeType", "MIME differs from data URI"));
                }
                (mime, Some(data), None, n)
            }
            (None, Some(view)) => {
                let view = uint(view, "images.bufferView")?;
                let view = views
                    .get(view)
                    .ok_or_else(|| invalid("images.bufferView", "Missing image bufferView"))?;
                if view.stride.is_some() || view.target.is_some() {
                    return Err(invalid(
                        "images.bufferView",
                        "Image view cannot have stride or GPU buffer target",
                    ));
                }
                let mime = declared_mime.ok_or_else(|| {
                    invalid("images.mimeType", "Embedded image requires MIME type")
                })?;
                let data = &buffers[view.buffer][view.start..view.start + view.length];
                (mime, None, Some(data), data.len())
            }
            _ => {
                return Err(invalid(
                    "images",
                    "Image must have exactly one embedded uri or bufferView",
                ));
            }
        };
        if !["image/png", "image/jpeg"].contains(&mime) {
            return Err(unsupported(
                "images.mimeType",
                "Only PNG and JPEG images are supported",
            ));
        }
        total = total
            .checked_add(length as u64)
            .ok_or_else(|| limit("max_texture_bytes"))?;
        if total > options.limits.max_texture_bytes {
            return Err(limit("max_texture_bytes"));
        }
        budget.charge(length, 1)?;
        let bytes = if let Some(encoded) = encoded {
            decode(encoded, length)?
        } else {
            borrowed.unwrap().to_vec()
        };
        let valid_signature = match mime {
            "image/png" => bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
            "image/jpeg" => bytes.starts_with(&[0xff, 0xd8, 0xff]),
            _ => false,
        };
        if !valid_signature {
            return Err(invalid(
                "images",
                format!("Image {i} has no {mime} signature"),
            ));
        }
        result.push(Texture {
            name: name(image, &format!("image-{i}"), budget)?,
            mime_type: mime.into(),
            bytes,
        });
    }
    Ok(result)
}
fn finite_vector<const N: usize>(v: &Value, field: &str) -> ModelResult<[f64; N]> {
    let values = v
        .as_array()
        .ok_or_else(|| invalid(field, "Expected numeric array"))?;
    if values.len() != N {
        return Err(invalid(field, format!("Expected {N} components")));
    }
    let mut result = [0.0; N];
    for (out, value) in result.iter_mut().zip(values) {
        *out = value
            .as_f64()
            .filter(|x| x.is_finite())
            .ok_or_else(|| invalid(field, "Nonfinite/non-numeric component"))?;
    }
    Ok(result)
}
fn bounded_factor(v: &Value, key: &str, min: f64, max: f64) -> ModelResult<()> {
    if let Some(value) = v.get(key) {
        let value = value
            .as_f64()
            .filter(|n| n.is_finite())
            .ok_or_else(|| invalid(key, "Expected finite number"))?;
        if value < min || value > max {
            return Err(invalid(key, "Material factor outside supported range"));
        }
    }
    Ok(())
}
fn texture_info(v: &Value, texture_count: usize, field: &str) -> ModelResult<()> {
    object(v, field)?;
    reject_extensions(v, field)?;
    if required(v, "index")? >= texture_count {
        return Err(invalid(field, "Material refers to a missing texture"));
    }
    if optional(v, "texCoord", 0)? != 0 {
        return Err(unsupported(field, "Only TEXCOORD_0 is supported"));
    }
    Ok(())
}
fn read_materials(
    root: &Value,
    image_count: usize,
    budget: &mut Budget,
) -> ModelResult<Vec<Material>> {
    let textures = array(root, "textures")?;
    let samplers = array(root, "samplers")?;
    for s in samplers {
        object(s, "samplers")?;
        reject_extensions(s, "samplers.extensions")?;
        for (key, allowed) in [
            ("magFilter", &[9728usize, 9729][..]),
            ("minFilter", &[9728usize, 9729, 9984, 9985, 9986, 9987][..]),
            ("wrapS", &[33071usize, 33648, 10497][..]),
            ("wrapT", &[33071usize, 33648, 10497][..]),
        ] {
            if let Some(v) = s.get(key) {
                if !allowed.contains(&uint(v, key)?) {
                    return Err(invalid(key, "Invalid sampler enumeration"));
                }
            }
        }
    }
    for t in textures {
        object(t, "textures")?;
        reject_extensions(t, "textures.extensions")?;
        if required(t, "source")? >= image_count {
            return Err(invalid(
                "textures.source",
                "Texture refers to a missing image",
            ));
        }
        if let Some(s) = t.get("sampler") {
            if uint(s, "textures.sampler")? >= samplers.len() {
                return Err(invalid("textures.sampler", "Missing sampler"));
            }
        }
    }
    let materials = array(root, "materials")?;
    if materials.len() > u32::MAX as usize {
        return Err(limit("material indices"));
    }
    budget.charge(materials.len(), size_of::<Material>())?;
    let mut result = Vec::with_capacity(materials.len());
    for value in textures.iter().chain(samplers) {
        budget.charge(json_weight(value)?, 1)?;
    }
    let tables = json!({"textures": textures, "samplers": samplers});
    for (i, m) in materials.iter().enumerate() {
        object(m, "materials")?;
        reject_extensions(m, "materials.extensions")?;
        if m.get("_fmodeller_gltf").is_some() {
            return Err(invalid("materials", "Reserved material metadata key"));
        }
        if let Some(pbr) = m.get("pbrMetallicRoughness") {
            object(pbr, "pbrMetallicRoughness")?;
            reject_extensions(pbr, "pbrMetallicRoughness.extensions")?;
            if let Some(factor) = pbr.get("baseColorFactor") {
                if finite_vector::<4>(factor, "baseColorFactor")?
                    .iter()
                    .any(|v| !(0.0..=1.0).contains(v))
                {
                    return Err(invalid("baseColorFactor", "Colour factor outside [0,1]"));
                }
            }
            for key in ["metallicFactor", "roughnessFactor"] {
                bounded_factor(pbr, key, 0.0, 1.0)?;
            }
            for key in ["baseColorTexture", "metallicRoughnessTexture"] {
                if let Some(info) = pbr.get(key) {
                    texture_info(info, textures.len(), key)?;
                }
            }
        }
        for key in ["normalTexture", "occlusionTexture", "emissiveTexture"] {
            if let Some(info) = m.get(key) {
                texture_info(info, textures.len(), key)?;
            }
        }
        if let Some(info) = m.get("normalTexture") {
            bounded_factor(info, "scale", -f64::MAX, f64::MAX)?;
        }
        if let Some(info) = m.get("occlusionTexture") {
            bounded_factor(info, "strength", 0.0, 1.0)?;
        }
        if let Some(factor) = m.get("emissiveFactor") {
            if finite_vector::<3>(factor, "emissiveFactor")?
                .iter()
                .any(|v| !(0.0..=1.0).contains(v))
            {
                return Err(invalid("emissiveFactor", "Emissive factor outside [0,1]"));
            }
        }
        if let Some(mode) = m.get("alphaMode") {
            if !matches!(mode.as_str(), Some("OPAQUE" | "MASK" | "BLEND")) {
                return Err(invalid("alphaMode", "Invalid alpha mode"));
            }
        }
        bounded_factor(m, "alphaCutoff", 0.0, f64::MAX)?;
        if m.get("doubleSided").is_some_and(|v| !v.is_boolean()) {
            return Err(invalid("doubleSided", "Expected boolean"));
        }
        // Retain native material fields. Charge cloned Value trees before constructing them.
        budget.charge(json_weight(m)?, 1)?;
        budget.charge(json_weight(&tables)?, 1)?;
        let mut definition = m.clone();
        definition
            .as_object_mut()
            .unwrap()
            .insert("_fmodeller_gltf".into(), tables.clone());
        result.push(Material {
            name: name(m, &format!("material-{i}"), budget)?,
            definition,
        });
    }
    Ok(result)
}
fn json_weight(v: &Value) -> ModelResult<usize> {
    // Conservative owned-tree accounting (not a claim about allocator RSS).
    match v {
        Value::String(s) => add(128, s.len(), "metadata"),
        Value::Array(a) => a
            .iter()
            .try_fold(128, |n, v| add(n, json_weight(v)?, "metadata")),
        Value::Object(o) => o.iter().try_fold(128, |n, (k, v)| {
            add(
                add(n, add(128, k.len(), "metadata")?, "metadata")?,
                json_weight(v)?,
                "metadata",
            )
        }),
        _ => Ok(128),
    }
}
fn material_uses_texture(m: &Material) -> bool {
    let v = &m.definition;
    ["normalTexture", "occlusionTexture", "emissiveTexture"]
        .iter()
        .any(|key| v.get(*key).is_some())
        || v.get("pbrMetallicRoughness").is_some_and(|p| {
            p.get("baseColorTexture").is_some() || p.get("metallicRoughnessTexture").is_some()
        })
}

fn attribute<'a>(
    id: &Value,
    key: &str,
    accessors: &'a [Accessor],
    views: &[View],
) -> ModelResult<&'a Accessor> {
    let a = accessors
        .get(uint(id, key)?)
        .ok_or_else(|| invalid(key, "Missing accessor"))?;
    let v = &views[a.view];
    let valid = match key {
        "POSITION" | "NORMAL" => a.components == 3 && a.component == 5126 && !a.normalized,
        "TEXCOORD_0" => {
            a.components == 2
                && ((a.component == 5126 && !a.normalized)
                    || (matches!(a.component, 5121 | 5123) && a.normalized))
        }
        "COLOR_0" => {
            matches!(a.components, 3 | 4)
                && ((a.component == 5126 && !a.normalized)
                    || (matches!(a.component, 5121 | 5123) && a.normalized))
        }
        _ => false,
    };
    if !valid {
        return Err(unsupported(
            key,
            "Unsupported attribute component/normalization/type semantics",
        ));
    }
    if v.target == Some(34963) || a.offset % 4 != 0 || a.stride % 4 != 0 {
        return Err(invalid(
            key,
            "Vertex attribute has index target or lacks four-byte offset/stride alignment",
        ));
    }
    Ok(a)
}
fn read_meshes(
    root: &Value,
    accessors: &[Accessor],
    views: &[View],
    buffers: &[Cow<'_, [u8]>],
    materials: &[Material],
    options: &ImportOptions,
    budget: &mut Budget,
) -> ModelResult<(Vec<Mesh>, Vec<Vec<usize>>)> {
    let source = array(root, "meshes")?;
    budget.charge(source.len(), size_of::<Vec<usize>>())?;
    let mut meshes = Vec::new();
    let mut mapping = Vec::with_capacity(source.len());
    let mut vertices = 0usize;
    let mut faces = 0usize;
    for (mi, m) in source.iter().enumerate() {
        object(m, "meshes")?;
        reject_extensions(m, "meshes.extensions")?;
        if m.get("weights").is_some() {
            return Err(unsupported(
                "meshes.weights",
                "Morph weights are not supported",
            ));
        }
        let primitives = array(m, "primitives")?;
        if primitives.is_empty() {
            return Err(invalid("meshes.primitives", "Mesh must contain primitives"));
        }
        budget.charge(primitives.len(), size_of::<usize>() + size_of::<Mesh>())?;
        let mut indices = Vec::with_capacity(primitives.len());
        for (pi, p) in primitives.iter().enumerate() {
            object(p, "primitives")?;
            reject_extensions(p, "primitives.extensions")?;
            if p.get("targets").is_some() {
                return Err(unsupported(
                    "primitives.targets",
                    "Morph targets are not supported",
                ));
            }
            let mode = optional(p, "mode", 4)?;
            if !matches!(mode, 4..=6) {
                return Err(unsupported(
                    "primitives.mode",
                    "Only triangle lists, strips and fans are supported",
                ));
            }
            let attrs = object(
                p.get("attributes")
                    .ok_or_else(|| invalid("attributes", "Missing attributes"))?,
                "attributes",
            )?;
            for key in attrs.keys() {
                if !matches!(
                    key.as_str(),
                    "POSITION" | "NORMAL" | "TEXCOORD_0" | "COLOR_0"
                ) {
                    return Err(unsupported(
                        "attributes",
                        format!("Unsupported vertex attribute {key}"),
                    ));
                }
            }
            let position = attribute(
                attrs
                    .get("POSITION")
                    .ok_or_else(|| invalid("POSITION", "Missing positions"))?,
                "POSITION",
                accessors,
                views,
            )?;
            if position.count > u32::MAX as usize {
                return Err(limit("vertex indices"));
            }
            let normals = attrs
                .get("NORMAL")
                .map(|id| attribute(id, "NORMAL", accessors, views))
                .transpose()?;
            let uv = attrs
                .get("TEXCOORD_0")
                .map(|id| attribute(id, "TEXCOORD_0", accessors, views))
                .transpose()?;
            let colours = attrs
                .get("COLOR_0")
                .map(|id| attribute(id, "COLOR_0", accessors, views))
                .transpose()?;
            for a in [normals, uv, colours].into_iter().flatten() {
                if a.count != position.count {
                    return Err(invalid(
                        "attributes",
                        "Attribute counts differ from POSITION",
                    ));
                }
            }
            let material = p.get("material").map(|v| uint(v, "material")).transpose()?;
            if let Some(i) = material {
                let m = materials
                    .get(i)
                    .ok_or_else(|| invalid("material", "Missing material"))?;
                if material_uses_texture(m) && uv.is_none() {
                    return Err(invalid(
                        "TEXCOORD_0",
                        "Textured material has no UV coordinates",
                    ));
                }
            }
            let index_accessor = p
                .get("indices")
                .map(|v| {
                    let a = accessors
                        .get(uint(v, "indices")?)
                        .ok_or_else(|| invalid("indices", "Missing index accessor"))?;
                    let view = &views[a.view];
                    if a.components != 1
                        || !matches!(a.component, 5121 | 5123 | 5125)
                        || a.normalized
                        || view.stride.is_some()
                        || view.target == Some(34962)
                    {
                        return Err(invalid(
                            "indices",
                            "Indices must be tightly packed unsigned scalar values",
                        ));
                    }
                    Ok(a)
                })
                .transpose()?;
            let count = index_accessor.map_or(position.count, |a| a.count);
            if count < 3 || (mode == 4 && count % 3 != 0) {
                return Err(invalid("indices", "Triangle count is incomplete"));
            }
            let triangles = if mode == 4 { count / 3 } else { count - 2 };
            vertices = add(vertices, position.count, "vertices")?;
            faces = add(faces, triangles, "triangles")?;
            if vertices > options.limits.max_vertices {
                return Err(limit("max_vertices"));
            }
            if faces > options.limits.max_triangles {
                return Err(limit("max_triangles"));
            }
            let corners = mul(triangles, 3, "corners")?;
            budget.charge(position.count, size_of::<[f64; 3]>())?;
            budget.charge(triangles, size_of::<[u32; 3]>() + size_of::<Option<u32>>())?;
            if normals.is_some() {
                budget.charge(corners, size_of::<[f64; 3]>())?;
            }
            if uv.is_some() {
                budget.charge(corners, size_of::<[f64; 2]>())?;
            }
            if colours.is_some() {
                budget.charge(corners, size_of::<[f64; 4]>())?;
            }
            let mut mesh = Mesh {
                id: format!("gltf-mesh-{mi}-primitive-{pi}"),
                positions: Vec::with_capacity(position.count),
                triangles: Vec::with_capacity(triangles),
                corner_normals: normals.map(|_| Vec::with_capacity(corners)),
                corner_uv0: uv.map(|_| Vec::with_capacity(corners)),
                corner_colours: colours.map(|_| Vec::with_capacity(corners)),
                face_materials: vec![material.map(|i| i as u32); triangles],
            };
            for i in 0..position.count {
                let p = position.values(i, views, buffers)?;
                mesh.positions
                    .push([1000.0 * p[0], -1000.0 * p[2], 1000.0 * p[1]]);
            }
            let get_index = |i: usize| -> ModelResult<u32> {
                let value = if let Some(a) = index_accessor {
                    let n = a.values(i, views, buffers)?[0] as u32;
                    let restart = match a.component {
                        5121 => u8::MAX as u32,
                        5123 => u16::MAX as u32,
                        _ => u32::MAX,
                    };
                    if n == restart {
                        return Err(invalid(
                            "indices",
                            "Primitive restart sentinel is forbidden in glTF",
                        ));
                    }
                    n
                } else {
                    i as u32
                };
                if value as usize >= position.count {
                    return Err(invalid(
                        "indices",
                        format!("Vertex index {value} is outside POSITION"),
                    ));
                }
                Ok(value)
            };
            for face in 0..triangles {
                let offsets = match mode {
                    4 => [face * 3, face * 3 + 1, face * 3 + 2],
                    5 if face % 2 == 1 => [face + 1, face, face + 2],
                    5 => [face, face + 1, face + 2],
                    _ => [0, face + 1, face + 2],
                };
                let tri = [
                    get_index(offsets[0])?,
                    get_index(offsets[1])?,
                    get_index(offsets[2])?,
                ];
                mesh.triangles.push(tri);
                for vertex in tri {
                    let i = vertex as usize;
                    if let Some(a) = normals {
                        let n = a.values(i, views, buffers)?;
                        mesh.corner_normals
                            .as_mut()
                            .unwrap()
                            .push([n[0], -n[2], n[1]]);
                    }
                    if let Some(a) = uv {
                        let t = a.values(i, views, buffers)?;
                        mesh.corner_uv0.as_mut().unwrap().push([t[0], t[1]]);
                    }
                    if let Some(a) = colours {
                        let c = a.values(i, views, buffers)?;
                        if c[..a.components].iter().any(|x| !(0.0..=1.0).contains(x)) {
                            return Err(invalid("COLOR_0", "Colour component outside [0,1]"));
                        }
                        mesh.corner_colours.as_mut().unwrap().push([
                            c[0],
                            c[1],
                            c[2],
                            if a.components == 4 { c[3] } else { 1.0 },
                        ]);
                    }
                }
            }
            indices.push(meshes.len());
            meshes.push(mesh);
        }
        mapping.push(indices);
    }
    Ok((meshes, mapping))
}

fn multiply(a: &Matrix4, b: &Matrix4) -> ModelResult<Matrix4> {
    let mut result = [[0.0; 4]; 4];
    for row in 0..4 {
        for col in 0..4 {
            result[row][col] = (0..4).map(|k| a[row][k] * b[k][col]).sum();
            if !result[row][col].is_finite() {
                return Err(invalid(
                    "nodes.transform",
                    "Composed transform is nonfinite",
                ));
            }
        }
    }
    Ok(result)
}
fn transform(node: &Value) -> ModelResult<Matrix4> {
    if let Some(matrix) = node.get("matrix") {
        if ["translation", "rotation", "scale"]
            .iter()
            .any(|key| node.get(*key).is_some())
        {
            return Err(invalid("nodes.matrix", "Matrix and TRS cannot coexist"));
        }
        let flat = finite_vector::<16>(matrix, "nodes.matrix")?;
        let mut m = IDENTITY;
        for row in 0..4 {
            for col in 0..4 {
                m[row][col] = flat[col * 4 + row];
            }
        }
        if m[3] != [0.0, 0.0, 0.0, 1.0] {
            return Err(invalid("nodes.matrix", "Node matrix must be affine"));
        }
        return Ok(m);
    }
    let t = node
        .get("translation")
        .map(|v| finite_vector::<3>(v, "nodes.translation"))
        .transpose()?
        .unwrap_or([0.0; 3]);
    let s = node
        .get("scale")
        .map(|v| finite_vector::<3>(v, "nodes.scale"))
        .transpose()?
        .unwrap_or([1.0; 3]);
    let q = node
        .get("rotation")
        .map(|v| finite_vector::<4>(v, "nodes.rotation"))
        .transpose()?
        .unwrap_or([0.0, 0.0, 0.0, 1.0]);
    let norm: f64 = q.iter().map(|v| v * v).sum();
    if !norm.is_finite() || (norm - 1.0).abs() > 1e-5 {
        return Err(invalid(
            "nodes.rotation",
            "Rotation quaternion must be unit length",
        ));
    }
    let [x, y, z, w] = q;
    let r = [
        [
            1.0 - 2.0 * (y * y + z * z),
            2.0 * (x * y - z * w),
            2.0 * (x * z + y * w),
        ],
        [
            2.0 * (x * y + z * w),
            1.0 - 2.0 * (x * x + z * z),
            2.0 * (y * z - x * w),
        ],
        [
            2.0 * (x * z - y * w),
            2.0 * (y * z + x * w),
            1.0 - 2.0 * (x * x + y * y),
        ],
    ];
    let mut m = IDENTITY;
    for row in 0..3 {
        for col in 0..3 {
            m[row][col] = r[row][col] * s[col];
            if !m[row][col].is_finite() {
                return Err(invalid("nodes.transform", "TRS transform overflow"));
            }
        }
        m[row][3] = t[row];
    }
    Ok(m)
}
fn read_objects(
    root: &Value,
    mapping: &[Vec<usize>],
    options: &ImportOptions,
    budget: &mut Budget,
    diagnostics: &mut Vec<Diagnostic>,
) -> ModelResult<Vec<ModelObject>> {
    let nodes = array(root, "nodes")?;
    // Group nodes also consume this bound: otherwise a tiny rendered scene can hide a huge graph.
    if nodes.len() > options.limits.max_objects {
        return Err(limit("max_objects"));
    }
    budget.charge(
        nodes.len(),
        2 * size_of::<Matrix4>() + 4 * size_of::<usize>() + size_of::<Vec<usize>>() + 1,
    )?;
    let mut children = Vec::with_capacity(nodes.len());
    let mut parents = vec![None; nodes.len()];
    let mut local = Vec::with_capacity(nodes.len());
    let mut object_count = 0usize;
    for (i, node) in nodes.iter().enumerate() {
        object(node, "nodes")?;
        reject_extensions(node, "nodes.extensions")?;
        if node.get("skin").is_some() || node.get("weights").is_some() {
            return Err(unsupported(
                "nodes",
                "Skins and morph weights are not supported",
            ));
        }
        if node.get("camera").is_some() {
            return Err(unsupported(
                "nodes.camera",
                "Camera nodes are not preserved by this mesh importer",
            ));
        }
        if let Some(mesh) = node.get("mesh") {
            let indices = mapping
                .get(uint(mesh, "nodes.mesh")?)
                .ok_or_else(|| invalid("nodes.mesh", "Missing mesh"))?;
            object_count = add(object_count, indices.len(), "objects")?;
            if object_count > options.limits.max_objects {
                return Err(limit("max_objects"));
            }
        }
        local.push(transform(node)?);
        let source = array(node, "children")?;
        budget.charge(source.len(), size_of::<usize>())?;
        let mut list = Vec::with_capacity(source.len());
        for child in source {
            let child = uint(child, "nodes.children")?;
            let parent = parents
                .get_mut(child)
                .ok_or_else(|| invalid("nodes.children", "Missing child node"))?;
            if parent.replace(i).is_some() {
                return Err(invalid(
                    "nodes.children",
                    "Node has duplicate/multiple parents",
                ));
            }
            list.push(child);
        }
        children.push(list);
    }
    let mut order: Vec<usize> = parents
        .iter()
        .enumerate()
        .filter_map(|(i, p)| p.is_none().then_some(i))
        .collect();
    let mut world = vec![IDENTITY; nodes.len()];
    let mut cursor = 0;
    while cursor < order.len() {
        let i = order[cursor];
        world[i] = if let Some(parent) = parents[i] {
            multiply(&world[parent], &local[i])?
        } else {
            local[i]
        };
        order.extend_from_slice(&children[i]);
        cursor += 1;
    }
    if order.len() != nodes.len() {
        return Err(invalid(
            "nodes.children",
            "Cycle in node graph (including unreachable nodes)",
        ));
    }
    let scenes = array(root, "scenes")?;
    let scene = if let Some(s) = root.get("scene") {
        let i = uint(s, "scene")?;
        if i >= scenes.len() {
            return Err(invalid("scene", "Missing default scene"));
        }
        Some(i)
    } else if scenes.len() == 1 {
        Some(0)
    } else if scenes.is_empty() {
        None
    } else {
        return Err(unsupported(
            "scene",
            "Multiple scenes require an explicit default scene",
        ));
    };
    let mut active = vec![false; nodes.len()];
    for (si, scene_value) in scenes.iter().enumerate() {
        object(scene_value, "scenes")?;
        reject_extensions(scene_value, "scenes.extensions")?;
        let mut seen = BTreeSet::new();
        for root_node in array(scene_value, "nodes")? {
            let i = uint(root_node, "scenes.nodes")?;
            if i >= nodes.len() || parents[i].is_some() || !seen.insert(i) {
                return Err(invalid(
                    "scenes.nodes",
                    "Scene roots must be distinct existing parentless nodes",
                ));
            }
            if Some(si) == scene {
                active[i] = true;
            }
        }
    }
    if scene.is_none() {
        active.fill(true);
        diagnostics.push(Diagnostic {
            code: "glb_no_scene".into(),
            message: "No scene declared; importing the complete node forest.".into(),
        });
    }
    for &i in &order {
        if active[i] {
            for &child in &children[i] {
                active[child] = true;
            }
        }
    }
    if active.iter().any(|a| !a) {
        diagnostics.push(Diagnostic { code: "glb_inactive_nodes".into(), message: "Objects use the default scene; meshes from inactive nodes remain retained without scene instances.".into() });
    }
    budget.charge(object_count, size_of::<ModelObject>())?;
    let mut objects = Vec::with_capacity(object_count);
    for i in order {
        if !active[i] {
            continue;
        }
        if let Some(mesh) = nodes[i].get("mesh") {
            let mesh = uint(mesh, "nodes.mesh")?;
            let transform = multiply(&multiply(&CONVERSION, &world[i])?, &INVERSE_CONVERSION)?;
            for (primitive, &native_mesh) in mapping[mesh].iter().enumerate() {
                objects.push(ModelObject {
                    id: format!("gltf-node-{i}-primitive-{primitive}"),
                    name: name(&nodes[i], &format!("node-{i}"), budget)?,
                    mesh: native_mesh,
                    transform,
                });
            }
        }
    }
    Ok(objects)
}

/// Import dense, embedded GLB2 geometry. Height normalization is exclusively the caller's job.
/// Failure never mutates the source; durable failed-source capture is the caller's responsibility.
pub fn parse_glb(bytes: &[u8], options: &ImportOptions) -> ModelResult<ModelAsset> {
    if bytes.len() as u64 > options.limits.max_source_bytes {
        return Err(limit("max_source_bytes"));
    }
    let (json_bytes, bin) = chunks(bytes)?;
    let mut budget = Budget {
        used: 0,
        max: options.limits.max_decoded_bytes,
    };
    // Preflight serde's owned tree before parsing. Count structure outside strings so embedded
    // base64 data is charged as bytes, not as thousands of hypothetical tiny Value allocations.
    budget.charge(json_bytes.len(), 2)?;
    let mut quoted = false;
    let mut escaped = false;
    let mut structure = 1usize;
    for &b in json_bytes {
        if quoted {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                quoted = false;
            }
        } else if b == b'"' {
            quoted = true;
        } else if matches!(b, b'{' | b'[' | b':' | b',') {
            structure = add(structure, 1, "json")?;
        }
    }
    budget.charge(structure, 256)?;
    let root: Value = serde_json::from_slice(json_bytes)
        .map_err(|e| invalid("json", format!("Invalid GLB JSON: {e}")))?;
    object(&root, "json")?;
    let asset = root
        .get("asset")
        .ok_or_else(|| invalid("asset", "Missing glTF asset"))?;
    object(asset, "asset")?;
    if asset.get("version").and_then(Value::as_str) != Some("2.0")
        || asset
            .get("minVersion")
            .is_some_and(|v| v.as_str() != Some("2.0"))
    {
        return Err(unsupported("asset.version", "Only glTF 2.0 is supported"));
    }
    reject_extensions(asset, "asset.extensions")?;
    let required_extensions = array(&root, "extensionsRequired")?;
    for ext in array(&root, "extensionsUsed")? {
        if !ext.is_string() {
            return Err(invalid("extensionsUsed", "Expected extension names"));
        }
    }
    if !required_extensions.is_empty() {
        return Err(unsupported(
            "extensionsRequired",
            format!(
                "Required extensions are unsupported: {}",
                Value::Array(required_extensions.to_vec())
            ),
        ));
    }
    reject_extensions(&root, "extensions")?;
    for key in ["skins", "animations", "cameras"] {
        if !array(&root, key)?.is_empty() {
            return Err(unsupported(
                key,
                format!("{key} are not preserved by this mesh importer"),
            ));
        }
    }
    let mut diagnostics = vec![Diagnostic { code: "glb_native_subset".into(), message: "Native GLB2 core triangles; dense float geometry, UV0/colour corners, embedded PNG/JPEG bytes, static node instances. The parser does not repair topology; any height normalization is applied by the loader and recorded separately.".into() }];
    if !array(&root, "extensionsUsed")?.is_empty() {
        diagnostics.push(Diagnostic { code: "glb_optional_extension_declarations".into(), message: "Optional extension names were declared; extension payloads at supported resource/geometry/material locations are refused.".into() });
    }
    let buffers = read_buffers(&root, bin, &mut budget)?;
    let views = read_views(&root, &buffers, &mut budget)?;
    let accessors = read_accessors(&root, &views, &mut budget)?;
    let textures = read_images(&root, &views, &buffers, options, &mut budget)?;
    let materials = read_materials(&root, textures.len(), &mut budget)?;
    let (meshes, mapping) = read_meshes(
        &root,
        &accessors,
        &views,
        &buffers,
        &materials,
        options,
        &mut budget,
    )?;
    let objects = read_objects(&root, &mapping, options, &mut budget, &mut diagnostics)?;
    if meshes.is_empty() || objects.is_empty() {
        return Err(invalid(
            "scene",
            "GLB contains no instantiated triangle geometry",
        ));
    }
    // Bound expanded work before the nested loop, not just stored shared geometry. Otherwise
    // thousands of instances can multiply a legal mesh into billions of vertex evaluations.
    let mut expanded_vertices = 0usize;
    for object in &objects {
        expanded_vertices = expanded_vertices
            .checked_add(meshes[object.mesh].positions.len())
            .ok_or_else(|| limit("max_vertices"))?;
        if expanded_vertices > options.limits.max_vertices {
            return Err(limit("max_vertices"));
        }
    }
    // Validate transformed positions too: finite local matrices can still overflow at application.
    for object in &objects {
        let mesh = &meshes[object.mesh];
        for p in &mesh.positions {
            for row in 0..3 {
                let m = &object.transform[row];
                let world = m[0] * p[0] + m[1] * p[1] + m[2] * p[2] + m[3];
                if !world.is_finite() {
                    return Err(invalid(
                        "nodes.transform",
                        "Transformed position is nonfinite",
                    ));
                }
            }
        }
    }
    Ok(ModelAsset {
        meshes,
        objects,
        materials,
        textures,
        source_to_mm_z_up: CONVERSION,
        normalization: IDENTITY,
        diagnostics,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // Deliberately authored fixture, never labelled as a textured production Meshy asset.
    // Two triangles have coincident seam positions with different UVs/normals/materials.
    fn fixture() -> (Value, Vec<u8>, Vec<u8>) {
        let png = STANDARD.decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+a7XcAAAAASUVORK5CYII=").unwrap();
        let positions = [
            [0., 0., 0.],
            [1., 0., 0.],
            [1., 1., 0.],
            [0., 0., 0.],
            [1., 1., 0.],
            [0., 1., 0.],
        ];
        let uv = [
            [0., 0.],
            [1., 0.],
            [1., 1.],
            [0.25, 0.5],
            [0.75, 1.],
            [0., 1.],
        ];
        let mut bytes = Vec::new();
        for i in 0..6 {
            let n = if i < 3 { [0., 0., 1.] } else { [0., 1., 0.] };
            for f in positions[i].into_iter().chain(n).chain(uv[i]) {
                bytes.extend_from_slice(&(f as f32).to_le_bytes());
            }
            bytes.extend_from_slice(if i < 3 {
                &[255, 128, 0, 255]
            } else {
                &[0, 64, 255, 128]
            });
        }
        let index_start = bytes.len();
        for index in 0u16..6 {
            bytes.extend_from_slice(&index.to_le_bytes());
        }
        let image_start = bytes.len();
        bytes.extend_from_slice(&png);
        let root = json!({
            "asset":{"version":"2.0","generator":"authored fmodeller unit fixture"},
            "buffers":[{"byteLength":bytes.len()}],
            "bufferViews":[
                {"buffer":0,"byteOffset":0,"byteLength":216,"byteStride":36,"target":34962},
                {"buffer":0,"byteOffset":index_start,"byteLength":12,"target":34963},
                {"buffer":0,"byteOffset":image_start,"byteLength":png.len()}
            ],
            "accessors":[
                {"bufferView":0,"byteOffset":0,"componentType":5126,"count":6,"type":"VEC3"},
                {"bufferView":0,"byteOffset":12,"componentType":5126,"count":6,"type":"VEC3"},
                {"bufferView":0,"byteOffset":24,"componentType":5126,"count":6,"type":"VEC2"},
                {"bufferView":0,"byteOffset":32,"componentType":5121,"normalized":true,"count":6,"type":"VEC4"},
                {"bufferView":1,"byteOffset":0,"componentType":5123,"count":3,"type":"SCALAR"},
                {"bufferView":1,"byteOffset":6,"componentType":5123,"count":3,"type":"SCALAR"}
            ],
            "images":[{"name":"authored pixel", "bufferView":2,"mimeType":"image/png"}],
            "samplers":[{"wrapS":33071,"wrapT":33648,"magFilter":9729}],
            "textures":[{"source":0,"sampler":0}],
            "materials":[
                {"name":"textured side","pbrMetallicRoughness":{"baseColorTexture":{"index":0},"metallicFactor":0.0}},
                {"name":"other side","doubleSided":true,"pbrMetallicRoughness":{"baseColorFactor":[0.2,0.4,0.8,1.0]}}
            ],
            "meshes":[{"primitives":[
                {"attributes":{"POSITION":0,"NORMAL":1,"TEXCOORD_0":2,"COLOR_0":3},"indices":4,"material":0},
                {"attributes":{"POSITION":0,"NORMAL":1,"TEXCOORD_0":2,"COLOR_0":3},"indices":5,"material":1}
            ]}],
            "nodes":[
                {"name":"parent","translation":[1.0,2.0,3.0],"scale":[2.0,3.0,4.0],"rotation":[0.0,0.0,std::f64::consts::FRAC_1_SQRT_2,std::f64::consts::FRAC_1_SQRT_2],"children":[1]},
                {"name":"nested instance","mesh":0,"translation":[1.0,0.0,0.0]},
                {"name":"matrix instance","mesh":0,"matrix":[1.,0.,0.,0.,0.,1.,0.,0.,0.,0.,1.,0.,-1.,0.,0.,1.]}
            ],
            "scenes":[{"nodes":[0,2]}],"scene":0
        });
        (root, bytes, png)
    }
    fn pack(root: &Value, bin: Option<&[u8]>) -> Vec<u8> {
        pack_raw_json(serde_json::to_vec(root).unwrap(), bin)
    }
    fn pack_raw_json(mut text: Vec<u8>, bin: Option<&[u8]>) -> Vec<u8> {
        while text.len() % 4 != 0 {
            text.push(b' ');
        }
        let mut result = Vec::new();
        result.extend_from_slice(&0x46546c67u32.to_le_bytes());
        result.extend_from_slice(&2u32.to_le_bytes());
        result.extend_from_slice(&0u32.to_le_bytes());
        result.extend_from_slice(&(text.len() as u32).to_le_bytes());
        result.extend_from_slice(&0x4e4f534au32.to_le_bytes());
        result.extend_from_slice(&text);
        if let Some(bin) = bin {
            let padded = (bin.len() + 3) & !3;
            result.extend_from_slice(&(padded as u32).to_le_bytes());
            result.extend_from_slice(&0x004e4942u32.to_le_bytes());
            result.extend_from_slice(bin);
            result.resize(result.len() + padded - bin.len(), 0);
        }
        let length = result.len() as u32;
        result[8..12].copy_from_slice(&length.to_le_bytes());
        result
    }
    fn parse(root: &Value, bin: &[u8]) -> ModelResult<ModelAsset> {
        parse_glb(&pack(root, Some(bin)), &ImportOptions::default())
    }
    fn assert_error(root: &Value, bin: &[u8], code: &str, field: &str) {
        let e = parse(root, bin).unwrap_err();
        assert_eq!(e.code, code, "{e}");
        assert_eq!(e.field.as_deref(), Some(field), "{e}");
    }
    fn apply(m: &Matrix4, p: [f64; 3]) -> [f64; 3] {
        std::array::from_fn(|r| m[r][0] * p[0] + m[r][1] * p[1] + m[r][2] * p[2] + m[r][3])
    }
    fn close(actual: [f64; 3], expected: [f64; 3]) {
        for (a, b) in actual.into_iter().zip(expected) {
            assert!((a - b).abs() < 1e-8, "{actual:?} != {expected:?}");
        }
    }
    #[test]
    fn authored_material_uv_seam_and_composed_instances_are_preserved() {
        let (root, bin, png) = fixture();
        let asset = parse(&root, &bin).unwrap();
        assert_eq!(asset.meshes.len(), 2);
        assert_eq!(asset.objects.len(), 4);
        assert_eq!(asset.textures.len(), 1);
        assert_eq!(asset.textures[0].bytes, png);
        assert_eq!(asset.textures[0].mime_type, "image/png");
        assert_eq!(asset.materials[0].name, "textured side");
        assert_eq!(
            asset.materials[0].definition["pbrMetallicRoughness"]["baseColorTexture"]["index"],
            0
        );
        assert_eq!(
            asset.materials[0].definition["_fmodeller_gltf"]["textures"][0]["source"],
            0
        );
        assert_eq!(
            asset.materials[0].definition["_fmodeller_gltf"]["samplers"][0]["wrapT"],
            33648
        );
        let first = &asset.meshes[0];
        let second = &asset.meshes[1];
        assert_eq!(first.triangles, vec![[0, 1, 2]]);
        assert_eq!(second.triangles, vec![[3, 4, 5]]);
        assert_eq!(first.positions[0], second.positions[3]);
        assert_eq!(first.corner_uv0.as_ref().unwrap()[0], [0., 0.]);
        assert_eq!(second.corner_uv0.as_ref().unwrap()[0], [0.25, 0.5]);
        assert_eq!(first.corner_normals.as_ref().unwrap()[0], [0., -1., 0.]);
        assert_eq!(second.corner_normals.as_ref().unwrap()[0], [0., 0., 1.]);
        assert_eq!(
            first.corner_colours.as_ref().unwrap()[0],
            [1., 128. / 255., 0., 1.]
        );
        assert_eq!(
            second.corner_colours.as_ref().unwrap()[0],
            [0., 64. / 255., 1., 128. / 255.]
        );
        assert_eq!(first.face_materials, vec![Some(0)]);
        assert_eq!(second.face_materials, vec![Some(1)]);
        let nested = asset
            .objects
            .iter()
            .find(|o| o.name == "nested instance" && o.mesh == 0)
            .unwrap();
        let matrix = asset
            .objects
            .iter()
            .find(|o| o.name == "matrix instance" && o.mesh == 0)
            .unwrap();
        assert_eq!(nested.mesh, matrix.mesh);
        close(
            apply(&nested.transform, first.positions[0]),
            [1000., -3000., 4000.],
        );
        close(
            apply(&nested.transform, first.positions[1]),
            [1000., -3000., 6000.],
        );
        close(apply(&matrix.transform, first.positions[1]), [0., 0., 0.]);
        assert_eq!(asset.normalization, IDENTITY);
        assert_eq!(asset.source_to_mm_z_up, CONVERSION);
        // A parser must ignore height here: the loader applies it exactly once later.
        let mut options = ImportOptions::default();
        options.height_mm = Some(120.);
        assert_eq!(
            parse_glb(&pack(&root, Some(&bin)), &options).unwrap(),
            asset
        );
    }
    #[test]
    fn embedded_data_uris_preserve_exact_image_and_geometry_bytes() {
        let (mut root, bin, png) = fixture();
        root["buffers"][0]["uri"] = json!(format!(
            "data:application/octet-stream;base64,{}",
            STANDARD.encode(&bin)
        ));
        root["images"][0]
            .as_object_mut()
            .unwrap()
            .remove("bufferView");
        root["images"][0]["uri"] =
            json!(format!("data:image/png;base64,{}", STANDARD.encode(&png)));
        let asset = parse_glb(&pack(&root, None), &ImportOptions::default()).unwrap();
        assert_eq!(asset.textures[0].bytes, png);
        assert_eq!(asset.meshes[0].positions[2], [1000., 0., 1000.]);
    }
    #[test]
    fn unsigned_index_widths_and_normalized_u16_uvs_decode_exactly() {
        let (root, bin, png) = fixture();
        for (component, width) in [(5121, 1), (5123, 2), (5125, 4)] {
            let mut v = root.clone();
            let mut data = bin[..216].to_vec();
            for i in 0u32..6 {
                data.extend_from_slice(&i.to_le_bytes()[..width]);
            }
            v["bufferViews"][1]["byteLength"] = json!(6 * width);
            v["bufferViews"][2]["byteOffset"] = json!(data.len());
            data.extend_from_slice(&png);
            v["buffers"][0]["byteLength"] = json!(data.len());
            v["accessors"][4]["componentType"] = json!(component);
            v["accessors"][5]["componentType"] = json!(component);
            v["accessors"][5]["byteOffset"] = json!(3 * width);
            // Keep the original interleaved stride; the unused two UV components' bytes are
            // padding for this unsigned-short encoding, not additional sampled values.
            v["accessors"][2]["componentType"] = json!(5123);
            v["accessors"][2]["normalized"] = json!(true);
            for i in 0..6 {
                data[i * 36 + 24..i * 36 + 26].copy_from_slice(&65535u16.to_le_bytes());
                data[i * 36 + 26..i * 36 + 28].copy_from_slice(&32768u16.to_le_bytes());
            }
            let asset = parse(&v, &data).unwrap();
            assert_eq!(asset.meshes[0].triangles, vec![[0, 1, 2]]);
            assert_eq!(asset.meshes[1].triangles, vec![[3, 4, 5]]);
            assert_eq!(
                asset.meshes[0].corner_uv0.as_ref().unwrap(),
                &vec![[1.0, 32768.0 / 65535.0]; 3]
            );
            assert_eq!(asset.textures[0].bytes, png);
        }
    }
    #[test]
    fn triangle_strip_fan_and_nonindexed_order_are_real_geometry() {
        let (root, bin, _) = fixture();
        for mode in [4, 5, 6] {
            let mut v = root.clone();
            v["meshes"][0]["primitives"]
                .as_array_mut()
                .unwrap()
                .truncate(1);
            v["meshes"][0]["primitives"][0]
                .as_object_mut()
                .unwrap()
                .remove("indices");
            v["meshes"][0]["primitives"][0]["mode"] = json!(mode);
            let mesh = parse(&v, &bin).unwrap().meshes.remove(0);
            let expected = match mode {
                4 => vec![[0, 1, 2], [3, 4, 5]],
                5 => vec![[0, 1, 2], [2, 1, 3], [2, 3, 4], [4, 3, 5]],
                _ => vec![[0, 1, 2], [0, 2, 3], [0, 3, 4], [0, 4, 5]],
            };
            assert_eq!(mesh.triangles, expected);
            assert_eq!(mesh.corner_uv0.unwrap().len(), expected.len() * 3);
        }
    }
    #[test]
    fn open_and_degenerate_triangle_soups_remain_inspectable() {
        let (root, mut bin, _) = fixture();
        bin[216..222].copy_from_slice(&[0, 0, 0, 0, 0, 0]);
        let a = parse(&root, &bin).unwrap();
        assert_eq!(a.meshes[0].triangles, vec![[0, 0, 0]]);
        assert_eq!(a.meshes[1].triangles, vec![[3, 4, 5]]);
        assert_eq!(a.meshes[0].positions.len(), 6);
    }
    #[test]
    fn malformed_header_chunks_views_and_accessor_bounds_are_rejected() {
        let (root, bin, _) = fixture();
        let bytes = pack(&root, Some(&bin));
        for cut in [0, 1, 4, 8, 12, 19, bytes.len() - 1] {
            assert!(
                parse_glb(&bytes[..cut], &ImportOptions::default()).is_err(),
                "accepted truncation at {cut}"
            );
        }
        let mut bad = bytes.clone();
        bad[12..16].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(parse_glb(&bad, &ImportOptions::default()).is_err());
        for (section, field, value) in [
            ("bufferViews", "byteLength", json!(bin.len() + 1)),
            ("bufferViews", "byteOffset", json!(u64::MAX)),
            ("accessors", "count", json!(u64::MAX)),
            ("accessors", "byteOffset", json!(u64::MAX)),
            ("bufferViews", "byteStride", json!(8)),
            ("bufferViews", "byteStride", json!(255)),
            ("accessors", "byteOffset", json!(1)),
        ] {
            let mut v = root.clone();
            v[section][0][field] = value;
            assert!(parse(&v, &bin).is_err(), "accepted {section}.{field}");
        }
    }
    #[test]
    fn unknown_chunks_after_json_preserve_geometry_and_exact_source_bytes() {
        let (root, bin, _) = fixture();
        let bytes = pack(&root, Some(&bin));
        let expected = parse_glb(&bytes, &ImportOptions::default()).unwrap();
        let after_json = 20 + word(&bytes, 12).unwrap() as usize;
        let mut unknown = Vec::new();
        unknown.extend_from_slice(&4u32.to_le_bytes());
        unknown.extend_from_slice(&0x12345678u32.to_le_bytes());
        unknown.extend_from_slice(&[0xff, 0x00, 0x7f, 0x80]);
        for offset in [after_json, bytes.len()] {
            let mut source = bytes.clone();
            source.splice(offset..offset, unknown.iter().copied());
            let length = source.len() as u32;
            source[8..12].copy_from_slice(&length.to_le_bytes());
            let original = source.clone();
            assert_eq!(
                parse_glb(&source, &ImportOptions::default()).unwrap(),
                expected
            );
            assert_eq!(source, original);
            assert_eq!(&source[offset..offset + unknown.len()], unknown.as_slice());
        }
    }
    #[test]
    fn duplicate_and_misordered_known_chunks_still_fail() {
        let (root, bin, _) = fixture();
        let bytes = pack(&root, Some(&bin));
        let after_json = 20 + word(&bytes, 12).unwrap() as usize;
        let json_chunk = &bytes[12..after_json];
        let bin_chunk = &bytes[after_json..];
        for sequence in [
            vec![json_chunk, json_chunk, bin_chunk],
            vec![json_chunk, bin_chunk, bin_chunk],
            vec![bin_chunk, json_chunk],
            vec![json_chunk, bin_chunk, json_chunk],
        ] {
            let mut source = bytes[..12].to_vec();
            for chunk in sequence {
                source.extend_from_slice(chunk);
            }
            let length = source.len() as u32;
            source[8..12].copy_from_slice(&length.to_le_bytes());
            let e = parse_glb(&source, &ImportOptions::default()).unwrap_err();
            assert_eq!(e.code, "invalid_glb");
            assert_eq!(e.field.as_deref(), Some("chunk.type"));
        }
    }
    #[test]
    fn nonfinite_positions_normals_and_transforms_are_rejected() {
        let (root, bin, _) = fixture();
        for (offset, accessor_field) in [(0, "accessors[0]"), (12, "accessors[1]")] {
            for value in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
                let mut data = bin.clone();
                data[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
                assert_error(&root, &data, "invalid_glb", accessor_field);
            }
        }
        let mut v = root.clone();
        v["nodes"][0]["scale"] = json!([1e308, 1e308, 1e308]);
        v["nodes"][1]["scale"] = json!([1e308, 1e308, 1e308]);
        assert_error(&v, &bin, "invalid_glb", "nodes.transform");
        let mut v = root.clone();
        v["nodes"][0]["rotation"] = json!([0., 0., 0., 0.]);
        assert_error(&v, &bin, "invalid_glb", "nodes.rotation");
        let mut v = root.clone();
        v["nodes"][2]["matrix"][15] = json!(0.);
        assert_error(&v, &bin, "invalid_glb", "nodes.matrix");
        let mut v = root.clone();
        v["nodes"][2]["translation"] = json!([0., 0., 0.]);
        assert_error(&v, &bin, "invalid_glb", "nodes.matrix");
        let mut text = serde_json::to_string(&root).unwrap();
        text = text.replacen(
            "\"translation\":[1.0,2.0,3.0]",
            "\"translation\":[1e400,2.0,3.0]",
            1,
        );
        assert!(
            text.contains("1e400"),
            "fixture mutation must insert nonfinite JSON"
        );
        let e = parse_glb(
            &pack_raw_json(text.into_bytes(), Some(&bin)),
            &ImportOptions::default(),
        )
        .unwrap_err();
        assert_eq!(e.code, "invalid_glb");
        assert_eq!(e.field.as_deref(), Some("json"));
    }
    #[test]
    fn cycles_unreachable_cycles_and_multiple_parents_are_rejected() {
        let (root, bin, _) = fixture();
        let mut v = root.clone();
        v["nodes"][1]["children"] = json!([0]);
        assert_error(&v, &bin, "invalid_glb", "nodes.children");
        let mut v = root.clone();
        v["nodes"]
            .as_array_mut()
            .unwrap()
            .extend([json!({"children":[4]}), json!({"children":[3]})]);
        assert_error(&v, &bin, "invalid_glb", "nodes.children");
        let mut v = root.clone();
        v["nodes"][2]["children"] = json!([1]);
        assert_error(&v, &bin, "invalid_glb", "nodes.children");
    }
    #[test]
    fn required_extensions_skins_morphs_and_unsupported_attributes_refuse() {
        let (root, bin, _) = fixture();
        let mut v = root.clone();
        v["extensionsRequired"] = json!(["KHR_draco_mesh_compression"]);
        assert_error(&v, &bin, "unsupported_glb", "extensionsRequired");
        let mut v = root.clone();
        v["nodes"][1]["skin"] = json!(0);
        assert_error(&v, &bin, "unsupported_glb", "nodes");
        let mut v = root.clone();
        v["meshes"][0]["primitives"][0]["targets"] = json!([]);
        assert_error(&v, &bin, "unsupported_glb", "primitives.targets");
        let mut v = root.clone();
        v["meshes"][0]["primitives"][0]["attributes"]["TEXCOORD_1"] = json!(2);
        assert_error(&v, &bin, "unsupported_glb", "attributes");
        let mut v = root.clone();
        v["accessors"][0]["sparse"] = json!({});
        assert_error(&v, &bin, "unsupported_glb", "accessors.sparse");
    }
    #[test]
    fn missing_image_material_or_uv_and_external_resources_are_rejected() {
        let (root, bin, _) = fixture();
        let mut v = root.clone();
        v["textures"][0]["source"] = json!(1);
        assert_error(&v, &bin, "invalid_glb", "textures.source");
        let mut v = root.clone();
        v["images"][0].as_object_mut().unwrap().remove("bufferView");
        assert_error(&v, &bin, "invalid_glb", "images");
        v["images"][0]["uri"] = json!("missing.png");
        assert_error(&v, &bin, "unsupported_glb", "uri");
        let mut v = root.clone();
        v["buffers"][0]["uri"] = json!("https://example.invalid/mesh.bin");
        assert_error(&v, &bin, "unsupported_glb", "uri");
        let mut v = root.clone();
        v["meshes"][0]["primitives"][0]["material"] = json!(2);
        assert_error(&v, &bin, "invalid_glb", "material");
        let mut v = root.clone();
        v["meshes"][0]["primitives"][0]["attributes"]
            .as_object_mut()
            .unwrap()
            .remove("TEXCOORD_0");
        assert_error(&v, &bin, "invalid_glb", "TEXCOORD_0");
        let mut v = root.clone();
        v["materials"][0]["pbrMetallicRoughness"]["baseColorTexture"]["index"] = json!(4);
        assert_error(&v, &bin, "invalid_glb", "baseColorTexture");
        let mut bytes = bin.clone();
        bytes[228] = 0;
        assert_error(&root, &bytes, "invalid_glb", "images");
    }
    #[test]
    fn every_declared_budget_is_enforced_before_geometry_publication() {
        let (root, bin, png) = fixture();
        let bytes = pack(&root, Some(&bin));
        for field in [
            "max_source_bytes",
            "max_decoded_bytes",
            "max_vertices",
            "max_triangles",
            "max_objects",
            "max_texture_bytes",
        ] {
            let mut o = ImportOptions::default();
            match field {
                "max_source_bytes" => o.limits.max_source_bytes = bytes.len() as u64 - 1,
                "max_decoded_bytes" => o.limits.max_decoded_bytes = 16,
                "max_vertices" => o.limits.max_vertices = 11,
                "max_triangles" => o.limits.max_triangles = 1,
                "max_objects" => o.limits.max_objects = 3,
                "max_texture_bytes" => o.limits.max_texture_bytes = png.len() as u64 - 1,
                _ => unreachable!(),
            }
            let e = parse_glb(&bytes, &o).unwrap_err();
            assert_eq!(e.code, "import_budget_exceeded", "{field}: {e}");
            assert_eq!(e.field.as_deref(), Some(field));
            assert!(e.hint.contains(field), "{field}: {}", e.hint);
        }
    }
    #[test]
    fn expanded_instance_work_is_bounded_even_when_shared_geometry_fits() {
        let (root, bin, _) = fixture();
        // Two stored primitive meshes contain 12 positions, but two instances require 24
        // world evaluations. This limit passes the stored budget and fails expansion.
        let mut options = ImportOptions::default();
        options.limits.max_vertices = 20;
        let e = parse_glb(&pack(&root, Some(&bin)), &options).unwrap_err();
        assert_eq!(e.code, "import_budget_exceeded");
        assert_eq!(e.field.as_deref(), Some("max_vertices"));
    }
    #[test]
    fn invalid_indices_components_modes_and_counts_do_not_sneak_through() {
        let (root, bin, _) = fixture();
        for bad_index in [6u16, u16::MAX] {
            let mut b = bin.clone();
            b[216..218].copy_from_slice(&bad_index.to_le_bytes());
            assert_error(&root, &b, "invalid_glb", "indices");
        }
        let mut v = root.clone();
        v["accessors"][0]["componentType"] = json!(5125);
        assert_error(&v, &bin, "unsupported_glb", "POSITION");
        let mut v = root.clone();
        v["accessors"][1]["count"] = json!(5);
        assert_error(&v, &bin, "invalid_glb", "attributes");
        let mut v = root.clone();
        v["meshes"][0]["primitives"][0]["mode"] = json!(1);
        assert_error(&v, &bin, "unsupported_glb", "primitives.mode");
        let mut v = root.clone();
        v["accessors"][4]["count"] = json!(2);
        assert_error(&v, &bin, "invalid_glb", "indices");
        let mut v = root.clone();
        v["accessors"][4]["normalized"] = json!(true);
        assert_error(&v, &bin, "invalid_glb", "indices");
    }
}
