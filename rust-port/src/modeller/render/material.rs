use super::*;
use crate::modeller::mesh::{Material, Texture};
use image::ImageDecoder;
use std::io::Cursor;

#[derive(Debug, Clone)]
pub(super) struct Spec {
    pub factor: [f32; 4],
    pub mask: bool,
    pub cutoff: f32,
    pub texture: Option<usize>,
    pub wrap_s: wgpu::AddressMode,
    pub wrap_t: wgpu::AddressMode,
    pub min: wgpu::FilterMode,
    pub mag: wgpu::FilterMode,
}
impl Default for Spec {
    fn default() -> Self {
        Self {
            factor: [1.0; 4],
            mask: false,
            cutoff: 0.5,
            texture: None,
            wrap_s: wgpu::AddressMode::Repeat,
            wrap_t: wgpu::AddressMode::Repeat,
            min: wgpu::FilterMode::Linear,
            mag: wgpu::FilterMode::Linear,
        }
    }
}
fn unsupported(field: &str, reason: impl Into<String>) -> ModelError {
    error("unsupported_appearance", field, reason, 2)
}
fn index(value: &Value, field: &str) -> ModelResult<usize> {
    value
        .as_u64()
        .and_then(|v| usize::try_from(v).ok())
        .ok_or_else(|| unsupported(field, "Expected an unsigned image/texture/sampler index"))
}
fn no_extensions(value: &Value, field: &str) -> ModelResult<()> {
    if value
        .get("extensions")
        .is_some_and(|v| !v.as_object().is_some_and(|m| m.is_empty()))
    {
        Err(unsupported(
            field,
            "Material/texture extensions are not evaluated by the base-colour preview",
        ))
    } else {
        Ok(())
    }
}
pub(super) fn parse(material: &Material, texture_count: usize) -> ModelResult<Spec> {
    let v = &material.definition;
    if !v.is_object() {
        return Err(unsupported(
            "materials.definition",
            "Expected a glTF material object",
        ));
    }
    no_extensions(v, "materials.extensions")?;
    let mut spec = Spec::default();
    let alpha_mode = match v.get("alphaMode") {
        Some(v) => v
            .as_str()
            .ok_or_else(|| unsupported("materials.alphaMode", "Expected OPAQUE, MASK or BLEND"))?,
        None => "OPAQUE",
    };
    match alpha_mode {
        "OPAQUE" => {}
        "MASK" => spec.mask = true,
        _ => {
            return Err(unsupported(
                "materials.alphaMode",
                "Alpha blending has no single visible source face; use neutral geometry or an opaque/masked material",
            ));
        }
    }
    if let Some(cutoff) = v.get("alphaCutoff") {
        let x = cutoff
            .as_f64()
            .filter(|v| v.is_finite() && *v >= 0.0 && *v <= f32::MAX as f64)
            .ok_or_else(|| unsupported("materials.alphaCutoff", "Invalid alpha cutoff"))?;
        spec.cutoff = x as f32;
    }
    let Some(pbr) = v.get("pbrMetallicRoughness") else {
        return Ok(spec);
    };
    if !pbr.is_object() {
        return Err(unsupported(
            "pbrMetallicRoughness",
            "Expected a glTF PBR object",
        ));
    }
    no_extensions(pbr, "pbrMetallicRoughness.extensions")?;
    if let Some(factor) = pbr.get("baseColorFactor") {
        let values = factor.as_array().filter(|a| a.len() == 4).ok_or_else(|| {
            unsupported("baseColorFactor", "Expected four linear colour components")
        })?;
        for (i, value) in values.iter().enumerate() {
            spec.factor[i] = value
                .as_f64()
                .filter(|x| x.is_finite() && (0.0..=1.0).contains(x))
                .ok_or_else(|| unsupported("baseColorFactor", "Components must be in [0,1]"))?
                as f32;
        }
    }
    let Some(info) = pbr.get("baseColorTexture") else {
        return Ok(spec);
    };
    no_extensions(info, "baseColorTexture.extensions")?;
    if let Some(coord) = info.get("texCoord") {
        if index(coord, "baseColorTexture.texCoord")? != 0 {
            return Err(unsupported(
                "baseColorTexture.texCoord",
                "Only UV0 is stored; requested texture coordinates are unavailable",
            ));
        }
    }
    let ti = index(&info["index"], "baseColorTexture.index")?;
    let tables = &v["_fmodeller_gltf"];
    let texture = tables["textures"]
        .as_array()
        .and_then(|a| a.get(ti))
        .ok_or_else(|| {
            unsupported(
                "baseColorTexture.index",
                "Missing retained glTF texture lookup",
            )
        })?;
    no_extensions(texture, "textures.extensions")?;
    let image = index(&texture["source"], "textures.source")?;
    if image >= texture_count {
        return Err(unsupported(
            "textures.source",
            "Missing referenced image bytes",
        ));
    }
    spec.texture = Some(image);
    if let Some(si) = texture.get("sampler") {
        let si = index(si, "textures.sampler")?;
        let sampler = tables["samplers"]
            .as_array()
            .and_then(|a| a.get(si))
            .ok_or_else(|| unsupported("textures.sampler", "Missing retained glTF sampler"))?;
        no_extensions(sampler, "samplers.extensions")?;
        let wrap = |key: &str| -> ModelResult<wgpu::AddressMode> {
            let value = match sampler.get(key) {
                Some(v) => index(v, key)?,
                None => 10497,
            };
            match value {
                10497 => Ok(wgpu::AddressMode::Repeat),
                33071 => Ok(wgpu::AddressMode::ClampToEdge),
                33648 => Ok(wgpu::AddressMode::MirrorRepeat),
                _ => Err(unsupported(key, "Unsupported sampler wrapping")),
            }
        };
        spec.wrap_s = wrap("wrapS")?;
        spec.wrap_t = wrap("wrapT")?;
        spec.mag = match sampler
            .get("magFilter")
            .map(|v| index(v, "magFilter"))
            .transpose()?
            .unwrap_or(9729)
        {
            9728 => wgpu::FilterMode::Nearest,
            9729 => wgpu::FilterMode::Linear,
            _ => return Err(unsupported("magFilter", "Unsupported magnification filter")),
        };
        spec.min = match sampler
            .get("minFilter")
            .map(|v| index(v, "minFilter"))
            .transpose()?
            .unwrap_or(9729)
        {
            9728 | 9984 | 9986 => wgpu::FilterMode::Nearest,
            9729 | 9985 | 9987 => wgpu::FilterMode::Linear,
            _ => return Err(unsupported("minFilter", "Unsupported minification filter")),
        };
    }
    Ok(spec)
}

pub(super) struct Decoded {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}
pub(super) fn decode(
    texture: &Texture,
    limits: &RenderLimits,
    remaining: u64,
) -> ModelResult<Decoded> {
    enforce(
        "max_texture_bytes",
        texture.bytes.len() as u64,
        limits.max_texture_bytes,
    )?;
    let format = match texture.mime_type.as_str() {
        "image/png" => image::ImageFormat::Png,
        "image/jpeg" => image::ImageFormat::Jpeg,
        _ => {
            return Err(unsupported(
                "textures.mime_type",
                "Base-colour preview supports PNG/JPEG only; neutral geometry remains available",
            ));
        }
    };
    if image::guess_format(&texture.bytes).ok() != Some(format) {
        return Err(unsupported(
            "textures.mime_type",
            "Declared PNG/JPEG type disagrees with image signature",
        ));
    }
    let mut reader = image::ImageReader::with_format(Cursor::new(&texture.bytes), format);
    let mut decoder_limits = image::Limits::default();
    decoder_limits.max_image_width = Some(limits.max_texture_dimension);
    decoder_limits.max_image_height = Some(limits.max_texture_dimension);
    // Header/decoder overhead is a CPU allocation, not RGBA output. Enforce the
    // exact remaining decoded-output budget once dimensions are known, before decode.
    decoder_limits.max_alloc = Some(limits.max_cpu_bytes);
    reader.limits(decoder_limits);
    let decoder = reader.into_decoder().map_err(|e| {
        error(
            "texture_decode",
            "textures",
            format!("{}: {e}", texture.name),
            2,
        )
    })?;
    let (width, height) = decoder.dimensions();
    if width == 0 || height == 0 {
        return Err(unsupported("textures.dimensions", "Empty texture"));
    }
    enforce(
        "max_texture_dimension",
        width.max(height) as u64,
        limits.max_texture_dimension as u64,
    )?;
    let bytes = checked_mul(
        checked_mul(width as u64, height as u64, "max_decoded_texture_bytes")?,
        4,
        "max_decoded_texture_bytes",
    )?;
    enforce("max_decoded_texture_bytes", bytes, remaining)?;
    let cpu = decoder
        .total_bytes()
        .checked_add(bytes)
        .ok_or_else(|| budget("max_cpu_bytes", u64::MAX, limits.max_cpu_bytes))?;
    enforce("max_cpu_bytes", cpu, limits.max_cpu_bytes)?;
    let image = image::DynamicImage::from_decoder(decoder)
        .map_err(|e| {
            error(
                "texture_decode",
                "textures",
                format!("{}: {e}", texture.name),
                2,
            )
        })?
        .into_rgba8();
    if image.as_raw().len() as u64 != bytes {
        return Err(error(
            "texture_decode",
            "textures",
            "Decoded RGBA dimensions disagree",
            4,
        ));
    }
    Ok(Decoded {
        width,
        height,
        rgba: image.into_raw(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn gltf_texture_indirection_sampler_and_mask_are_preserved() {
        let m = Material {
            name: "test".into(),
            definition: json!({"alphaMode":"MASK","alphaCutoff":0.3,
            "pbrMetallicRoughness":{"baseColorFactor":[0.2,0.4,0.6,0.8],"baseColorTexture":{"index":1}},
            "_fmodeller_gltf":{"textures":[{"source":1},{"source":0,"sampler":0}],"samplers":[{"wrapS":33071,"wrapT":33648,"magFilter":9728}]}}),
        };
        let spec = parse(&m, 2).unwrap();
        assert_eq!(spec.texture, Some(0));
        assert!(spec.mask);
        assert_eq!(spec.cutoff, 0.3);
        assert_eq!(spec.factor, [0.2, 0.4, 0.6, 0.8]);
        assert_eq!(spec.wrap_s, wgpu::AddressMode::ClampToEdge);
        assert_eq!(spec.wrap_t, wgpu::AddressMode::MirrorRepeat);
        assert_eq!(spec.mag, wgpu::FilterMode::Nearest);
        let mut bad = m.clone();
        bad.definition["alphaMode"] = json!("BLEND");
        assert_eq!(
            parse(&bad, 2).unwrap_err().field.as_deref(),
            Some("materials.alphaMode")
        );
        bad = m.clone();
        bad.definition["pbrMetallicRoughness"]["baseColorTexture"]["texCoord"] = json!(1);
        assert!(parse(&bad, 2).is_err());
        assert!(parse(&m, 0).is_err());
    }
    #[test]
    fn png_decode_is_real_and_rejects_budget_corruption_and_type_mismatch() {
        use image::ImageEncoder;
        let pixels = [255u8, 0, 0, 255, 0, 255, 0, 128];
        let mut bytes = Vec::new();
        image::codecs::png::PngEncoder::new(&mut bytes)
            .write_image(&pixels, 2, 1, image::ExtendedColorType::Rgba8)
            .unwrap();
        let texture = Texture {
            name: "authored-two-pixels".into(),
            mime_type: "image/png".into(),
            bytes,
        };
        let got = decode(&texture, &RenderLimits::default(), 8).unwrap();
        assert_eq!((got.width, got.height), (2, 1));
        assert_eq!(got.rgba, pixels);
        let e = decode(&texture, &RenderLimits::default(), 7).err().unwrap();
        assert_eq!(e.code, "render_budget_exceeded");
        assert_eq!(e.field.as_deref(), Some("max_decoded_texture_bytes"));
        let mut corrupt = texture.clone();
        corrupt.bytes.truncate(12);
        assert!(decode(&corrupt, &RenderLimits::default(), 8).is_err());
        corrupt = texture;
        corrupt.mime_type = "image/jpeg".into();
        assert!(decode(&corrupt, &RenderLimits::default(), 8).is_err());
    }

    #[test]
    fn jpeg_decode_preserves_dimensions_and_opaque_colour_with_lossy_tolerance() {
        let mut bytes = Vec::new();
        let expected = [24u8, 120, 200];
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, 100)
            .encode(&expected, 1, 1, image::ExtendedColorType::Rgb8)
            .unwrap();
        let texture = Texture {
            name: "authored-jpeg".into(),
            mime_type: "image/jpeg".into(),
            bytes,
        };
        let actual = decode(&texture, &RenderLimits::default(), 4).unwrap();
        assert_eq!((actual.width, actual.height), (1, 1));
        assert_eq!(actual.rgba[3], 255);
        for (a, b) in actual.rgba[..3].iter().zip(expected) {
            assert!((*a as i16 - b as i16).abs() <= 5);
        }
        assert!(decode(&texture, &RenderLimits::default(), 3).is_err());
    }
}
