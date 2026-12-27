//! Immutable image observations and exact original-image pixel binding.
//! The caller loads the model and its identity together; this module never edits it.
use super::camera::Camera;
use super::document::{valid_digest, valid_revision};
use super::mesh::{ModelError, ModelResult};
use super::pick::SavedSample;
use super::spatial::FaceRef;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter, Read, Write};
use std::path::{Path, PathBuf};

mod comparison;
pub use comparison::{BoundObservationView, ComparisonRecord, ComparisonRequest};
mod selection_read;
pub use selection_read::{VerifiedView, read_bound_view, read_original_png};

pub const SCHEMA: &str = "3dp/model-observation/1";
const IDENTITY_IMAGE: [[f64; 3]; 3] = [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelBinding {
    pub document_id: String,
    pub revision: String,
    pub revision_sha256: String,
}
impl ModelBinding {
    pub fn from_status(status: &Value) -> ModelResult<Self> {
        if status["integrity"] != "verified" {
            return Err(invalid(
                "model",
                "A verified document identity is required.",
            ));
        }
        let out = Self {
            document_id: status["document_id"].as_str().unwrap_or_default().into(),
            revision: status["revision"].as_str().unwrap_or_default().into(),
            revision_sha256: status["revision_sha256"]
                .as_str()
                .unwrap_or_default()
                .into(),
        };
        out.validate()?;
        Ok(out)
    }
    fn validate(&self) -> ModelResult<()> {
        if self.document_id.is_empty()
            || self.document_id.len() > 256
            || !valid_revision(&self.revision)
            || !valid_digest(&self.revision_sha256)
        {
            return Err(invalid("model", "Invalid document/revision identity."));
        }
        Ok(())
    }
}

/// Limits bound encoded artifacts and metadata, independently of renderer memory.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ObservationLimits {
    pub max_output_bytes: u64,
    pub max_manifest_bytes: u64,
    pub max_views: usize,
    pub max_pixels: u64,
    pub max_faces: u64,
}
impl Default for ObservationLimits {
    fn default() -> Self {
        Self {
            max_output_bytes: 1024 * 1024 * 1024,
            max_manifest_bytes: 4 * 1024 * 1024,
            max_views: 32,
            max_pixels: 4_194_304,
            max_faces: 5_000_000,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArtifactRef {
    pub path: String,
    pub sha256: String,
    pub byte_length: u64,
}
impl ArtifactRef {
    fn validate(&self, extension: &str, expected_bytes: Option<u64>) -> ModelResult<()> {
        if !valid_digest(&self.sha256)
            || self.path != format!("blobs/{}.{}", self.sha256, extension)
            || expected_bytes.is_some_and(|n| n != self.byte_length)
        {
            return Err(invalid(
                "artifact",
                "Artifact path, encoding or length is inconsistent.",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ViewRecord {
    pub id: String,
    pub camera: Camera,
    pub pixel_origin: String,
    /// This version accepts original images only. Non-identity transforms are refused.
    pub image_to_render: [[f64; 3]; 3],
    pub colour: ArtifactRef,
    /// Little-endian u32, zero background, otherwise one-based face-table index.
    pub face_ids: ArtifactRef,
    /// Little-endian f32 positive camera-forward millimetres, zero background.
    pub depth_mm: ArtifactRef,
    /// Little-endian f32 world-space xyz per pixel.
    pub normals_world: ArtifactRef,
    /// Little-endian u64 object, mesh, face triples, no header or padding.
    pub face_table: ArtifactRef,
    pub face_count: u64,
    pub render: Value,
}
impl ViewRecord {
    fn validate(&self, limits: &ObservationLimits) -> ModelResult<()> {
        valid_id(&self.id)?;
        self.camera.frame()?;
        let pixels = u64::from(self.camera.width) * u64::from(self.camera.height);
        if pixels > limits.max_pixels || self.face_count > limits.max_faces {
            return Err(budget("View exceeds pixel or face-table budget."));
        }
        if self.pixel_origin != "top_left" || self.image_to_render != IDENTITY_IMAGE {
            return Err(invalid(
                "image_to_render",
                "Only the original top-left image coordinate frame is supported.",
            ));
        }
        self.colour.validate("png", None)?;
        self.face_ids
            .validate("u32le", Some(checked_bytes(pixels, 4)?))?;
        self.depth_mm
            .validate("f32le", Some(checked_bytes(pixels, 4)?))?;
        self.normals_world
            .validate("f32le", Some(checked_bytes(pixels, 12)?))?;
        self.face_table
            .validate("faces", Some(checked_bytes(self.face_count, 24)?))?;
        let total = self.artifacts().iter().try_fold(0u64, |sum, item| {
            sum.checked_add(item.byte_length)
                .ok_or_else(|| budget("Artifact byte count overflow."))
        })?;
        if total > limits.max_output_bytes {
            return Err(budget("View artifacts exceed byte budget."));
        }
        Ok(())
    }
    fn artifacts(&self) -> [&ArtifactRef; 5] {
        [
            &self.colour,
            &self.face_ids,
            &self.depth_mm,
            &self.normals_world,
            &self.face_table,
        ]
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ObservationManifest {
    pub schema: String,
    pub model: ModelBinding,
    pub implementation_sha256: String,
    pub views: Vec<ViewRecord>,
    #[serde(default)]
    pub sections: Vec<SectionRecord>,
    #[serde(default)]
    pub comparisons: Vec<ComparisonRecord>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SectionRecord {
    pub id: String,
    pub camera: Camera,
    pub image: ArtifactRef,
    pub report: ArtifactRef,
    pub metadata: Value,
}

/// Root can render and persist one view at a time, releasing readback buffers.
#[derive(Debug)]
pub struct ObservationWriter {
    stage: PathBuf,
    destination: PathBuf,
    manifest: ObservationManifest,
    limits: ObservationLimits,
    written: u64,
    failed: bool,
}
impl ObservationWriter {
    pub fn new(
        destination: &Path,
        model: ModelBinding,
        implementation_sha256: String,
        limits: ObservationLimits,
    ) -> ModelResult<Self> {
        model.validate()?;
        if !valid_digest(&implementation_sha256) {
            return Err(invalid(
                "implementation_sha256",
                "Require an exact implementation digest.",
            ));
        }
        if limits.max_manifest_bytes == 0 || limits.max_output_bytes == 0 || limits.max_views == 0 {
            return Err(invalid("limits", "Observation budgets must be positive."));
        }
        let name = destination
            .file_name()
            .ok_or_else(|| invalid("output", "Name a new observation directory."))?;
        let parent = destination
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let parent = fs::canonicalize(parent).map_err(|e| io_error(parent, e))?;
        let destination = parent.join(name);
        if fs::symlink_metadata(&destination).is_ok() {
            return Err(conflict("output", "Observation directory already exists."));
        }
        let stage = parent.join(format!(
            ".model-observation-{}.pending",
            uuid::Uuid::new_v4()
        ));
        fs::create_dir(&stage).map_err(|e| io_error(&stage, e))?;
        let out = Self {
            stage,
            destination,
            manifest: ObservationManifest {
                schema: SCHEMA.into(),
                model,
                implementation_sha256,
                views: Vec::new(),
                sections: Vec::new(),
                comparisons: Vec::new(),
            },
            limits,
            written: 0,
            failed: false,
        };
        fs::create_dir(out.stage.join("blobs")).map_err(|e| io_error(&out.stage, e))?;
        Ok(out)
    }

    /// Consume the writer only after every requested view succeeds. No partial output is accepted.
    pub fn finish(self) -> ModelResult<Value> {
        if self.failed {
            return Err(invalid(
                "views",
                "A view, section or comparison failed; the entire observation is abandoned.",
            ));
        }
        if self.manifest.views.is_empty() && self.manifest.sections.is_empty() {
            return Err(invalid(
                "views",
                "An observation needs at least one view or section.",
            ));
        }
        let bytes = serde_json::to_vec_pretty(&self.manifest)
            .map_err(|e| invalid("manifest", e.to_string()))?;
        if bytes.len() as u64 > self.limits.max_manifest_bytes
            || self
                .written
                .checked_add(bytes.len() as u64)
                .is_none_or(|n| n > self.limits.max_output_bytes)
        {
            return Err(budget("Observation metadata exceeds publication budget."));
        }
        let path = self.stage.join("observation.json");
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&path)
            .map_err(|e| io_error(&path, e))?;
        file.write_all(&bytes)
            .and_then(|()| file.sync_all())
            .map_err(|e| io_error(&path, e))?;
        sync_directory(&self.stage.join("blobs"))?;
        sync_directory(&self.stage)?;
        self.revalidate_comparison_inputs()?;
        crate::evidence::publish_no_replace(&self.stage, &self.destination).map_err(|e| {
            if e.kind() == io::ErrorKind::AlreadyExists {
                conflict(
                    "output",
                    "Observation already exists; nothing was replaced.",
                )
            } else {
                io_error(&self.destination, e)
            }
        })?;
        sync_directory(self.destination.parent().expect("canonical parent")).map_err(|e| {
            let mut out = ModelError::new(
                "observation_publication_durability",
                format!("Observation published, but directory sync failed: {e}"),
                4,
            );
            out.hint =
                "Inspect the published observation before retrying; it will not be overwritten."
                    .into();
            out
        })?;
        Ok(
            json!({"observation": self.destination, "manifest": self.destination.join("observation.json"),
            "manifest_sha256": crate::evidence::digest_bytes(&bytes), "model": self.manifest.model,
            "implementation_sha256": self.manifest.implementation_sha256,
            "views": self.manifest.views.iter().map(|v| json!({"id":v.id,"image":self.destination.join(&v.colour.path),
                "image_sha256":v.colour.sha256,"width":v.camera.width,"height":v.camera.height,
                "pixel_origin":v.pixel_origin,"image_to_render":v.image_to_render,"render":v.render})).collect::<Vec<_>>(),
            "sections": self.manifest.sections.iter().map(|s|json!({"id":s.id,"image":self.destination.join(&s.image.path),
                "image_sha256":s.image.sha256,"report":self.destination.join(&s.report.path),"report_sha256":s.report.sha256,
                "width":s.camera.width,"height":s.camera.height,"camera":s.camera,"metadata":s.metadata})).collect::<Vec<_>>(),
            "comparisons": self.manifest.comparisons.iter().map(|c| c.summary(&self.destination)).collect::<Vec<_>>(),
            "geometry_checks":"unchecked","manufacturing_checks":"unchecked"}),
        )
    }

    fn artifact(
        &mut self,
        extension: &str,
        write: impl FnOnce(&mut LimitedWriter<BufWriter<File>>) -> ModelResult<()>,
    ) -> ModelResult<ArtifactRef> {
        let path = self
            .stage
            .join("blobs")
            .join(format!("{}.pending", uuid::Uuid::new_v4()));
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(|e| io_error(&path, e))?;
        let mut stream = LimitedWriter {
            inner: BufWriter::with_capacity(64 * 1024, file),
            hasher: Sha256::new(),
            written: 0,
            limit: self.limits.max_output_bytes.saturating_sub(self.written),
        };
        write(&mut stream)?;
        stream
            .inner
            .flush()
            .and_then(|()| stream.inner.get_ref().sync_all())
            .map_err(|e| io_error(&path, e))?;
        let length = stream.written;
        let sha256 = crate::evidence::hex_lower(&stream.hasher.finalize());
        drop(stream.inner);
        let relative = format!("blobs/{sha256}.{extension}");
        let target = self.stage.join(&relative);
        if target.exists() {
            fs::remove_file(&path).map_err(|e| io_error(&path, e))?;
        } else {
            fs::rename(&path, &target).map_err(|e| io_error(&target, e))?;
            self.written = self
                .written
                .checked_add(length)
                .ok_or_else(|| budget("Byte count overflow."))?;
        }
        Ok(ArtifactRef {
            path: relative,
            sha256,
            byte_length: length,
        })
    }
}

impl ObservationWriter {
    pub fn add_section(
        &mut self,
        id: &str,
        camera: &Camera,
        report: &super::section::SectionReport,
        image: &super::section_view::SectionImage,
    ) -> ModelResult<()> {
        if self.failed {
            return Err(invalid(
                "section",
                "Observation already contains a failed operation.",
            ));
        }
        self.failed = true;
        let result = self.add_section_inner(id, camera, report, image);
        if result.is_ok() {
            self.failed = false;
        }
        result
    }
    fn add_section_inner(
        &mut self,
        id: &str,
        camera: &Camera,
        report: &super::section::SectionReport,
        image: &super::section_view::SectionImage,
    ) -> ModelResult<()> {
        use image::ImageEncoder;
        valid_id(id)?;
        if self.manifest.views.iter().any(|v| v.id == id)
            || self.manifest.sections.iter().any(|v| v.id == id)
            || self.manifest.comparisons.iter().any(|v| v.id == id)
        {
            return Err(invalid("section", "Section/view IDs must be unique."));
        }
        if self.manifest.views.len()
            + self.manifest.sections.len()
            + self.manifest.comparisons.len()
            >= self.limits.max_views
        {
            return Err(budget("Too many views and sections."));
        }
        camera.frame()?;
        let pixels = u64::from(image.width) * u64::from(image.height);
        if pixels > self.limits.max_pixels {
            return Err(budget("Section image exceeds pixel budget."));
        }
        if image.width != camera.width
            || image.height != camera.height
            || image.rgba.len() as u64 != checked_bytes(pixels, 4)?
        {
            return Err(invalid(
                "section",
                "Section image dimensions disagree with its camera.",
            ));
        }
        let png = self.artifact("png", |out| {
            image::codecs::png::PngEncoder::new(out)
                .write_image(
                    &image.rgba,
                    image.width,
                    image.height,
                    image::ExtendedColorType::Rgba8,
                )
                .map_err(|e| {
                    if e.to_string().contains("observation_output_budget_exceeded") {
                        budget("Section PNG exceeds output budget.")
                    } else {
                        invalid("section", format!("PNG encoding failed: {e}"))
                    }
                })
        })?;
        let data = self.artifact("section.json", |out| {
            serde_json::to_writer(out, report).map_err(|e| {
                if e.to_string().contains("observation_output_budget_exceeded") {
                    budget("Section report exceeds output budget.")
                } else {
                    invalid("section", format!("Section encoding failed: {e}"))
                }
            })
        })?;
        self.manifest.sections.push(SectionRecord {
            id: id.into(),
            camera: camera.clone(),
            image: png,
            report: data,
            metadata: image.metadata.clone(),
        });
        Ok(())
    }
}

#[cfg(feature = "model-render")]
impl ObservationWriter {
    pub fn add_view(&mut self, id: &str, view: &super::render::RenderedView) -> ModelResult<()> {
        if self.failed {
            return Err(invalid(
                "view",
                "Observation already contains a failed operation.",
            ));
        }
        self.failed = true;
        let result = self.add_view_inner(id, view);
        if result.is_ok() {
            self.failed = false;
        }
        result
    }
    fn add_view_inner(&mut self, id: &str, view: &super::render::RenderedView) -> ModelResult<()> {
        use image::ImageEncoder;
        valid_id(id)?;
        if self.manifest.views.iter().any(|v| v.id == id)
            || self.manifest.sections.iter().any(|v| v.id == id)
            || self.manifest.comparisons.iter().any(|v| v.id == id)
        {
            return Err(invalid("view", "View ID is duplicated."));
        }
        if self.manifest.views.len()
            + self.manifest.sections.len()
            + self.manifest.comparisons.len()
            >= self.limits.max_views
        {
            return Err(budget("Too many views."));
        }
        view.camera.frame()?;
        if view.camera.width != view.width || view.camera.height != view.height {
            return Err(invalid("camera", "Image and camera dimensions disagree."));
        }
        let pixels = u64::from(view.width) * u64::from(view.height);
        if pixels > self.limits.max_pixels || view.face_table.len() as u64 > self.limits.max_faces {
            return Err(budget("View exceeds pixel or face-table budget."));
        }
        if view.rgba.len() as u64 != checked_bytes(pixels, 4)?
            || view.face_ids.len() as u64 != pixels
            || view.depth_mm.len() as u64 != pixels
            || view.normals_world.len() as u64 != pixels
        {
            return Err(invalid(
                "buffers",
                "Rendered buffer sizes disagree with image dimensions.",
            ));
        }
        for ((id, depth), normal) in view
            .face_ids
            .iter()
            .zip(&view.depth_mm)
            .zip(&view.normals_world)
        {
            if *id as usize > view.face_table.len()
                || !depth.is_finite()
                || (*id == 0 && *depth != 0.)
                || (*id != 0 && *depth <= 0.)
                || normal.iter().any(|v| !v.is_finite())
            {
                return Err(invalid(
                    "buffers",
                    "Rendered ID/depth/normal values are inconsistent.",
                ));
            }
        }
        let colour = self.artifact("png", |out| {
            image::codecs::png::PngEncoder::new(out)
                .write_image(
                    &view.rgba,
                    view.width,
                    view.height,
                    image::ExtendedColorType::Rgba8,
                )
                .map_err(|e| {
                    if e.to_string().contains("observation_output_budget_exceeded") {
                        budget("PNG exceeds output budget.")
                    } else {
                        invalid("colour", format!("PNG encoding failed: {e}"))
                    }
                })
        })?;
        let face_ids = self.artifact("u32le", |out| {
            for value in &view.face_ids {
                out.write_all(&value.to_le_bytes())
                    .map_err(|e| io_error(Path::new("face_ids"), e))?;
            }
            Ok(())
        })?;
        let depth_mm = self.artifact("f32le", |out| {
            for value in &view.depth_mm {
                out.write_all(&value.to_le_bytes())
                    .map_err(|e| io_error(Path::new("depth_mm"), e))?;
            }
            Ok(())
        })?;
        let normals_world = self.artifact("f32le", |out| {
            for value in view.normals_world.iter().flatten() {
                out.write_all(&value.to_le_bytes())
                    .map_err(|e| io_error(Path::new("normals_world"), e))?;
            }
            Ok(())
        })?;
        let face_table = self.artifact("faces", |out| {
            for face in view.face_table.iter() {
                for value in [face.object, face.mesh, face.face] {
                    out.write_all(&(value as u64).to_le_bytes())
                        .map_err(|e| io_error(Path::new("face_table"), e))?;
                }
            }
            Ok(())
        })?;
        let record = ViewRecord {
            id: id.into(),
            camera: view.camera.clone(),
            pixel_origin: "top_left".into(),
            image_to_render: IDENTITY_IMAGE,
            colour,
            face_ids,
            depth_mm,
            normals_world,
            face_table,
            face_count: view.face_table.len() as u64,
            render: view.metadata(),
        };
        record.validate(&self.limits)?;
        self.manifest.views.push(record);
        Ok(())
    }
}

/// The image actually used to choose the pixel. A path alone does not attest its displayed size.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PresentedImage {
    pub path: PathBuf,
    pub width: u32,
    pub height: u32,
    pub pixel_origin: String,
    pub image_to_render: [[f64; 3]; 3],
}

#[derive(Debug, Clone)]
pub struct BoundSample {
    pub camera: Camera,
    pub saved: SavedSample,
    pub implementation_sha256: String,
}

/// Verify the saved manifest and all selected-view artifacts before exposing one sample.
/// Hashing and sample extraction consume the same file stream, avoiding hash/seek races.
pub fn read_sample(
    directory: &Path,
    expected_manifest_sha256: &str,
    model: &ModelBinding,
    view_id: &str,
    image: &PresentedImage,
    pixel: [u32; 2],
    limits: &ObservationLimits,
) -> ModelResult<BoundSample> {
    let manifest = read_manifest(directory, expected_manifest_sha256, model, limits)?;
    let view = manifest
        .views
        .iter()
        .find(|v| v.id == view_id)
        .ok_or_else(|| invalid("view", "Unknown observation view."))?;
    if image.width != view.camera.width
        || image.height != view.camera.height
        || image.pixel_origin != "top_left"
        || image.image_to_render != IDENTITY_IMAGE
    {
        return Err(conflict(
            "image",
            "Unbound crop, resize or pixel origin. Use the original image at its recorded dimensions.",
        ));
    }
    if pixel[0] >= image.width || pixel[1] >= image.height {
        return Err(invalid(
            "pixel",
            "Pixel is outside the bound original image.",
        ));
    }
    let index = u64::from(pixel[1]) * u64::from(image.width) + u64::from(pixel[0]);
    // Even a byte-identical copy is allowed, but a re-encoded/resized preview is not.
    let png_header = verified_range(&image.path, &view.colour, 0, 24, limits.max_output_bytes)?;
    validate_png_header(&png_header, image.width, image.height)?;
    verified_range(
        &directory.join(&view.colour.path),
        &view.colour,
        0,
        0,
        limits.max_output_bytes,
    )?;
    verified_range(
        &directory.join(&view.normals_world.path),
        &view.normals_world,
        0,
        0,
        limits.max_output_bytes,
    )?;
    let id_bytes = verified_range(
        &directory.join(&view.face_ids.path),
        &view.face_ids,
        index * 4,
        4,
        limits.max_output_bytes,
    )?;
    let depth_bytes = verified_range(
        &directory.join(&view.depth_mm.path),
        &view.depth_mm,
        index * 4,
        4,
        limits.max_output_bytes,
    )?;
    let id = u32::from_le_bytes(id_bytes.try_into().unwrap());
    let depth = f32::from_le_bytes(depth_bytes.try_into().unwrap());
    if u64::from(id) > view.face_count
        || !depth.is_finite()
        || (id == 0 && depth != 0.)
        || (id != 0 && depth <= 0.)
    {
        return Err(invalid("buffers", "Saved ID and depth are inconsistent."));
    }
    let offset = if id == 0 { 0 } else { u64::from(id - 1) * 24 };
    let face_bytes = verified_range(
        &directory.join(&view.face_table.path),
        &view.face_table,
        offset,
        if id == 0 { 0 } else { 24 },
        limits.max_output_bytes,
    )?;
    let face = if id == 0 {
        None
    } else {
        let values = face_bytes
            .chunks_exact(8)
            .map(|b| {
                usize::try_from(u64::from_le_bytes(b.try_into().unwrap())).map_err(|_| {
                    invalid("face_table", "Face index does not fit this address space.")
                })
            })
            .collect::<ModelResult<Vec<_>>>()?;
        Some(FaceRef {
            object: values[0],
            mesh: values[1],
            face: values[2],
        })
    };
    Ok(BoundSample {
        camera: view.camera.clone(),
        saved: SavedSample {
            face,
            depth_mm: (id != 0).then_some(f64::from(depth)),
        },
        implementation_sha256: manifest.implementation_sha256,
    })
}

fn read_manifest(
    directory: &Path,
    expected_manifest_sha256: &str,
    model: &ModelBinding,
    limits: &ObservationLimits,
) -> ModelResult<ObservationManifest> {
    read_manifest_checked(
        directory,
        expected_manifest_sha256,
        model,
        limits,
        &mut |_| Ok(()),
    )
}

fn read_manifest_checked(
    directory: &Path,
    expected_manifest_sha256: &str,
    model: &ModelBinding,
    limits: &ObservationLimits,
    checkpoint: &mut dyn FnMut(u64) -> ModelResult<()>,
) -> ModelResult<ObservationManifest> {
    checkpoint(0)?;
    if !valid_digest(expected_manifest_sha256) {
        return Err(invalid(
            "manifest_sha256",
            "Pass the digest returned by model observe.",
        ));
    }
    model.validate()?;
    regular_directory(directory)?;
    regular_directory(&directory.join("blobs"))?;
    let path = directory.join("observation.json");
    let mut stream = open_regular(&path)?;
    let length = stream.metadata().map_err(|e| io_error(&path, e))?.len();
    if length > limits.max_manifest_bytes || length > limits.max_output_bytes {
        return Err(budget("Manifest exceeds read budget."));
    }
    let capacity =
        usize::try_from(length).map_err(|_| budget("Manifest does not fit address space."))?;
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(capacity)
        .map_err(|_| budget("Manifest allocation refused."))?;
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let count = stream.read(&mut buffer).map_err(|e| io_error(&path, e))?;
        checkpoint(count as u64)?;
        if count == 0 {
            break;
        }
        if bytes.len().saturating_add(count) > capacity {
            return Err(conflict(
                "manifest_sha256",
                "Observation manifest grew while reading.",
            ));
        }
        bytes.extend_from_slice(&buffer[..count]);
    }
    if bytes.len() as u64 != length
        || crate::evidence::digest_bytes(&bytes) != expected_manifest_sha256
    {
        return Err(conflict("manifest_sha256", "Observation manifest changed."));
    }
    let manifest: ObservationManifest =
        serde_json::from_slice(&bytes).map_err(|e| invalid("manifest", e.to_string()))?;
    checkpoint(0)?;
    if manifest.schema != SCHEMA || !valid_digest(&manifest.implementation_sha256) {
        return Err(invalid(
            "manifest",
            "Unsupported observation schema or implementation identity.",
        ));
    }
    if &manifest.model != model {
        return Err(conflict(
            "revision",
            "Observation belongs to a different model revision.",
        ));
    }
    if manifest
        .views
        .len()
        .checked_add(manifest.sections.len())
        .and_then(|n| n.checked_add(manifest.comparisons.len()))
        .is_none_or(|n| n > limits.max_views)
    {
        return Err(budget("View count exceeds read budget."));
    }
    let mut names = std::collections::BTreeSet::new();
    for view in &manifest.views {
        view.validate(limits)?;
        if !names.insert(&view.id) {
            return Err(invalid("views", "Duplicate view IDs."));
        }
    }
    for section in &manifest.sections {
        valid_id(&section.id)?;
        if !names.insert(&section.id) {
            return Err(invalid("views", "Duplicate section/view IDs."));
        }
        section.camera.frame()?;
        section.image.validate("png", None)?;
        section.report.validate("section.json", None)?;
        if u64::from(section.camera.width) * u64::from(section.camera.height) > limits.max_pixels
            || section
                .image
                .byte_length
                .checked_add(section.report.byte_length)
                .is_none_or(|n| n > limits.max_output_bytes)
        {
            return Err(budget("Section exceeds read budget."));
        }
    }
    for comparison in &manifest.comparisons {
        comparison.validate(&manifest, limits)?;
        if !names.insert(&comparison.id) {
            return Err(invalid(
                "comparisons",
                "Duplicate view/section/comparison IDs.",
            ));
        }
    }
    Ok(manifest)
}

fn validate_png_header(png_header: &[u8], width: u32, height: u32) -> ModelResult<()> {
    if png_header.len() != 24
        || &png_header[..8] != b"\x89PNG\r\n\x1a\n"
        || &png_header[12..16] != b"IHDR"
        || u32::from_be_bytes(png_header[16..20].try_into().unwrap()) != width
        || u32::from_be_bytes(png_header[20..24].try_into().unwrap()) != height
    {
        return Err(invalid(
            "image",
            "PNG header dimensions disagree with observation.",
        ));
    }
    Ok(())
}

fn open_regular(path: &Path) -> ModelResult<File> {
    let metadata = fs::symlink_metadata(path).map_err(|e| io_error(path, e))?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err(invalid(
            "artifact",
            "Artifact must be a regular file, not a symlink.",
        ));
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path).map_err(|e| io_error(path, e))?;
    if !file.metadata().map_err(|e| io_error(path, e))?.is_file() {
        return Err(invalid("artifact", "Artifact changed type while opening."));
    }
    Ok(file)
}
fn regular_directory(path: &Path) -> ModelResult<()> {
    let metadata = fs::symlink_metadata(path).map_err(|e| io_error(path, e))?;
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        return Err(invalid(
            "observation",
            "Observation and blob roots must be real directories.",
        ));
    }
    Ok(())
}
fn verified_range(
    path: &Path,
    reference: &ArtifactRef,
    offset: u64,
    length: usize,
    max_bytes: u64,
) -> ModelResult<Vec<u8>> {
    verified_range_checked(path, reference, offset, length, max_bytes, &mut |_| Ok(()))
}

fn verified_range_checked(
    path: &Path,
    reference: &ArtifactRef,
    offset: u64,
    length: usize,
    max_bytes: u64,
    checkpoint: &mut dyn FnMut(u64) -> ModelResult<()>,
) -> ModelResult<Vec<u8>> {
    checkpoint(0)?;
    if reference.byte_length > max_bytes
        || offset
            .checked_add(length as u64)
            .is_none_or(|n| n > reference.byte_length)
    {
        return Err(budget("Artifact or selected range exceeds byte budget."));
    }
    let mut file = open_regular(path)?;
    if file.metadata().map_err(|e| io_error(path, e))?.len() != reference.byte_length {
        return Err(conflict("artifact", "Observation artifact length changed."));
    }
    let mut hasher = Sha256::new();
    let mut seen = 0u64;
    let mut out = Vec::new();
    out.try_reserve_exact(length)
        .map_err(|_| budget("Artifact range allocation refused."))?;
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buffer).map_err(|e| io_error(path, e))?;
        checkpoint(n as u64)?;
        if n == 0 {
            break;
        }
        let end = seen
            .checked_add(n as u64)
            .ok_or_else(|| budget("File size overflow."))?;
        if end > reference.byte_length {
            return Err(conflict(
                "artifact",
                "Observation artifact grew while reading.",
            ));
        }
        hasher.update(&buffer[..n]);
        let start = seen.max(offset);
        let stop = end.min(offset + length as u64);
        if stop > start {
            out.extend_from_slice(&buffer[(start - seen) as usize..(stop - seen) as usize]);
        }
        seen = end;
    }
    if seen != reference.byte_length
        || crate::evidence::hex_lower(&hasher.finalize()) != reference.sha256
        || out.len() != length
    {
        return Err(conflict(
            "artifact",
            format!("Observation artifact changed: {}", path.display()),
        ));
    }
    Ok(out)
}
impl Drop for ObservationWriter {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.stage);
    }
}

struct LimitedWriter<W> {
    inner: W,
    hasher: Sha256,
    written: u64,
    limit: u64,
}
impl<W: Write> Write for LimitedWriter<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() as u64 > self.limit.saturating_sub(self.written) {
            return Err(io::Error::other("observation_output_budget_exceeded"));
        }
        let n = self.inner.write(bytes)?;
        self.hasher.update(&bytes[..n]);
        self.written += n as u64;
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

fn checked_bytes(count: u64, width: u64) -> ModelResult<u64> {
    count
        .checked_mul(width)
        .ok_or_else(|| budget("Artifact byte count overflow."))
}
fn valid_id(id: &str) -> ModelResult<()> {
    if id.is_empty()
        || id.len() > 64
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(invalid(
            "view",
            "View IDs require 1–64 ASCII letters, digits, underscores or hyphens.",
        ));
    }
    Ok(())
}
fn invalid(field: &str, message: impl Into<String>) -> ModelError {
    let mut e = ModelError::new("invalid_observation", message, 2);
    e.field = Some(field.into());
    e.hint="Request a new observation and use its original image, manifest digest and exact model revision.".into();
    e
}
fn conflict(field: &str, message: impl Into<String>) -> ModelError {
    let mut e = invalid(field, message);
    e.code = "observation_conflict".into();
    e.exit_code = 5;
    e
}
fn budget(message: impl Into<String>) -> ModelError {
    let mut e = invalid("limits", message);
    e.code = "observation_budget_exceeded".into();
    e.exit_code = 1;
    e
}
fn io_error(path: &Path, error: io::Error) -> ModelError {
    if error
        .to_string()
        .contains("observation_output_budget_exceeded")
    {
        return budget("Encoded artifacts exceed max_output_bytes.");
    }
    let mut e = ModelError::new("observation_io", format!("{}: {error}", path.display()), 4);
    e.field = Some("observation".into());
    e.hint="Check the observation path and available storage; an existing observation is never overwritten.".into();
    e
}
fn sync_directory(path: &Path) -> ModelResult<()> {
    #[cfg(unix)]
    {
        File::open(path)
            .and_then(|f| f.sync_all())
            .map_err(|e| io_error(path, e))?;
    }
    Ok(())
}

mod highlight;
pub use highlight::{HighlightLimits, SelectionHighlight, render_selection_highlight};
