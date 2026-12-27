//! CLI request handling for native model import and numerical observation.
use super::{
    import,
    intent::{IntentKind, IntentLimits},
    intent_store::IntentInput,
    measure_requests,
    mesh::{ImportLimits, ImportOptions, ModelError, ModelResult},
    observation::ModelBinding,
    observe, requests, selection_requests, store, transaction,
};
use clap::{Args, Subcommand};
use serde_json::{Value, json};
use std::path::PathBuf;

#[derive(Debug, Args)]
pub struct ModelArgs {
    #[command(subcommand)]
    pub action: ModelAction,
}
#[derive(Debug, Subcommand)]
pub enum ModelAction {
    /// Preserve and import an STL or supported GLB into an immutable native document.
    Import {
        #[arg(long)]
        source: PathBuf,
        #[arg(
            long,
            required_unless_present = "workspace",
            conflicts_with = "workspace"
        )]
        document: Option<PathBuf>,
        #[arg(long, requires = "name")]
        workspace: Option<PathBuf>,
        #[arg(long, requires = "workspace")]
        name: Option<String>,
        /// Preserve an original design brief, linked explicitly to model features later.
        #[arg(long)]
        intent_brief: Vec<PathBuf>,
        /// Preserve an original artwork recipe, including its protected-feature intent.
        #[arg(long)]
        intent_recipe: Vec<PathBuf>,
        /// Optional JSON IntentLimits for original-source preservation; positive bounded defaults otherwise.
        #[arg(long)]
        intent_limits: Option<PathBuf>,
        /// Millimetres per source STL unit (required for STL; GLB specifies metres).
        #[arg(long, allow_hyphen_values = true)]
        stl_unit_mm: Option<f64>,
        /// Explicit height normalization, performed once after source-frame conversion.
        #[arg(long, allow_hyphen_values = true)]
        height_mm: Option<f64>,
        #[command(flatten)]
        budget: BudgetArgs,
    },
    /// Read a document's bound revision and compact inventory.
    Status {
        #[arg(long)]
        document: PathBuf,
    },
    /// Observe numerical geometry, or publish native images/sections from a JSON request.
    Observe {
        #[arg(long)]
        document: PathBuf,
        #[arg(long)]
        revision: Option<String>,
        #[command(flatten)]
        budget: BudgetArgs,
        #[command(flatten)]
        observation: ObservationArgs,
        /// Bounded model-observe-request/1 with explicit named cameras and/or sections.
        #[arg(long, requires = "output")]
        request: Option<PathBuf>,
        /// Render front, oblique and underside views by default. Each returns a bound pick_template.
        #[arg(long)]
        output: Option<PathBuf>,
    },
    /// Check declared geometry and return located defects/incomplete coverage; never printability.
    Check {
        #[arg(long)]
        document: PathBuf,
        #[arg(long)]
        revision: Option<String>,
        /// Optional model-check-request/1; omitted uses explicit documented defaults.
        #[arg(long)]
        request: Option<PathBuf>,
        #[command(flatten)]
        budget: BudgetArgs,
    },
    /// Measure exact bound geometry with stated sampling, uncertainty and parameter origins.
    Measure {
        #[arg(long)]
        document: PathBuf,
        #[arg(long)]
        revision: Option<String>,
        #[arg(long)]
        request: PathBuf,
        #[command(flatten)]
        budget: BudgetArgs,
    },
    /// Publish a checked monochrome export with exact feature and original-intent bindings.
    Export {
        #[arg(long)]
        document: PathBuf,
        #[arg(long)]
        revision: Option<String>,
        #[arg(long)]
        request: PathBuf,
        #[command(flatten)]
        budget: BudgetArgs,
    },
    /// Verify a saved original-image pixel against the exact revision and full-resolution CPU geometry.
    Pick {
        #[arg(long)]
        document: PathBuf,
        #[arg(long)]
        revision: Option<String>,
        #[arg(long)]
        request: PathBuf,
        #[command(flatten)]
        budget: BudgetArgs,
    },
    /// Persist an exact revision-bound selection, or read a bounded membership page.
    Select {
        #[arg(long)]
        document: PathBuf,
        #[arg(long, conflicts_with = "selection")]
        revision: Option<String>,
        #[arg(
            long,
            required_unless_present = "selection",
            conflicts_with = "selection"
        )]
        request: Option<PathBuf>,
        #[arg(long, required_unless_present = "request")]
        selection: Option<String>,
        #[arg(long, requires = "selection")]
        offset: Option<u64>,
        #[arg(long, requires = "selection")]
        limit: Option<usize>,
    },
    /// Name/protect a selection in a semantic revision, or read current named features.
    Feature {
        #[arg(long)]
        document: PathBuf,
        #[arg(long, conflicts_with_all = ["revision", "name", "offset", "limit"])]
        request: Option<PathBuf>,
        /// Confirm the exact protection_review digest only after explicit user agreement.
        #[arg(long, requires = "request", value_name = "SHA256")]
        confirm_protection_change: Option<String>,
        #[arg(long)]
        revision: Option<String>,
        #[arg(long)]
        name: Option<String>,
        #[arg(long)]
        offset: Option<usize>,
        #[arg(long)]
        limit: Option<usize>,
    },
    /// Map wall thickness over the whole head revision and publish ranked fragile-feature
    /// candidates as stored selections ready to name with `model feature`. Geometric proposals only.
    Fragile {
        #[arg(long)]
        document: PathBuf,
        /// Must be the accepted head revision; anything else is refused with exit 5.
        #[arg(long)]
        revision: String,
        /// Declared minimum wall (mm); defaults to the profile value.
        #[arg(long, allow_hyphen_values = true)]
        min_wall_mm: Option<f64>,
        /// New directory for report.json, the per-face thickness map and highlighted close-ups.
        #[arg(long)]
        output: Option<PathBuf>,
        /// TOML fragile profile (3dp/model-fragile-profile/1); the embedded default otherwise.
        #[arg(long)]
        profile: Option<PathBuf>,
        #[arg(long, default_value_t = 0)]
        offset: usize,
        #[arg(long, default_value_t = 8)]
        limit: usize,
        /// Publish selections without rendering close-up highlights.
        #[arg(long)]
        no_images: bool,
    },
    /// Apply one bounded edit batch to the exact parent; failure leaves the accepted head unchanged.
    Edit {
        #[arg(long)]
        document: PathBuf,
        #[arg(long)]
        request: PathBuf,
        /// Save a candidate for later acceptance, leaving the accepted head unchanged.
        #[arg(long)]
        propose: bool,
    },
    /// Repair located FM04 defects locally: windows around each finding, a remeshed patch through
    /// the declared Blender adapter (or native exact cleanup), the whole result rechecked.
    Repair {
        #[arg(long)]
        document: PathBuf,
        #[arg(long)]
        request: PathBuf,
        /// Save the repaired candidate as a proposal, leaving the accepted head unchanged.
        #[arg(long)]
        propose: bool,
    },
    /// Accept a previously published proposal from the exact current parent.
    Accept {
        #[arg(long)]
        document: PathBuf,
        #[arg(long)]
        request: PathBuf,
    },
    /// Restore the prior accepted geometry and features in a new immutable revision.
    Undo {
        #[arg(long)]
        document: PathBuf,
        #[arg(long)]
        request: PathBuf,
    },
    /// Run the bounded FM14 preparation recipe: a fixed declared list of ordinary edits, a checked
    /// export, an offline QIDI reference slice and located feedback on the named features.
    Prepare {
        #[arg(long)]
        document: PathBuf,
        /// Saved 3dp/model-prepare-request/1, including its exact parent revision.
        #[arg(long, required_unless_present = "height_mm", conflicts_with = "height_mm")]
        request: Option<PathBuf>,
        /// Draft a request on the current revision for this overall height, including any base.
        #[arg(long, required_unless_present = "request", conflicts_with = "resume")]
        height_mm: Option<f64>,
        /// Add a new elliptical base. Omit if the model already has a plinth. This never resizes one.
        #[arg(long, requires = "height_mm")]
        base_mm: Option<f64>,
        /// Minimum wall thickness. Defaults to the sum of inner and outer process line widths.
        #[arg(long, requires = "height_mm")]
        wall_mm: Option<f64>,
        /// Require a previously protected feature by name. Repeat for more than one.
        #[arg(long, requires = "height_mm")]
        protect: Vec<String>,
        /// Flag an existing named feature for support-contact review. Repeatable.
        #[arg(long, requires = "height_mm")]
        fragile: Vec<String>,
        /// New run directory. Optional for --plan-only, which returns an editable request_template.
        #[arg(long, required_unless_present = "plan_only")]
        output: Option<PathBuf>,
        /// TOML prepare profile (3dp/model-prepare-profile/1); the embedded default otherwise.
        #[arg(long)]
        profile: Option<PathBuf>,
        /// Return the fixed expansion without changing anything.
        #[arg(long)]
        plan_only: bool,
        /// Previous run directory to rerun from --from-step (earlier steps must be unchanged).
        #[arg(long, requires = "from_step")]
        resume: Option<PathBuf>,
        /// Step to rerun from (check, repair, thicken, base, export, slice, feedback).
        #[arg(long, requires = "resume")]
        from_step: Option<String>,
    },
    /// Write a NON-checked, viewing-only GLB of the head revision (one colour per named feature)
    /// and a sidecar binding it, for a person to look at in Blender. Never a manufacturing artefact.
    ViewExport {
        #[arg(long)]
        document: PathBuf,
        /// Must be the accepted head revision; anything else is refused with exit 5.
        #[arg(long)]
        revision: String,
        /// New FILE.glb outside the document; its sidecar is FILE.view.json beside it.
        #[arg(long)]
        output: PathBuf,
        /// Replace an existing FILE.glb and FILE.view.json.
        #[arg(long)]
        force: bool,
    },
    /// Map located findings of an offline QIDI slice of a checked export back to named features.
    Feedback {
        #[arg(long)]
        document: PathBuf,
        /// Checked export directory name, e.g. e0001.
        #[arg(long)]
        export: String,
        /// The `3dp slice --route qidi` attempt directory (or its recorded G-code) of that export's mesh.
        #[arg(long)]
        slice: PathBuf,
        /// Treat this named feature as fragile (repeatable); features declared with kind "fragile" already are.
        #[arg(long)]
        fragile: Vec<String>,
        /// New directory for feedback.json; never overwritten.
        #[arg(long)]
        output: PathBuf,
        /// Thresholds TOML with a [model_feedback] section; default profiles/thresholds-default.toml.
        #[arg(long)]
        policy: Option<PathBuf>,
    },
}
#[derive(Debug, Clone, Default, Args)]
pub struct ObservationArgs {
    #[arg(long, default_value_t = 0)]
    object_offset: usize,
    #[arg(long, default_value_t = 32)]
    object_limit: usize,
    #[arg(long, default_value_t = 0)]
    mesh_offset: usize,
    #[arg(long, default_value_t = 32)]
    mesh_limit: usize,
    /// Optional bounded edge counts; these do not establish manifoldness or printability.
    #[arg(long)]
    max_topology_triangles: Option<usize>,
}
impl ObservationArgs {
    fn options(&self) -> observe::ObserveOptions {
        let mut options = observe::ObserveOptions {
            object_offset: self.object_offset,
            object_limit: self.object_limit,
            mesh_offset: self.mesh_offset,
            mesh_limit: self.mesh_limit,
            ..observe::ObserveOptions::default()
        };
        if let Some(limit) = self.max_topology_triangles {
            options.max_topology_triangles_per_mesh = limit;
            options.max_topology_triangles_total = limit;
        }
        options
    }
}
fn located(code: &str, message: impl Into<String>, exit: i32, field: &str) -> ModelError {
    let mut error = ModelError::new(code, message, exit);
    error.field = Some(field.into());
    error
}
#[derive(Debug, Clone, Default, Args)]
pub struct BudgetArgs {
    #[arg(long)]
    max_source_bytes: Option<u64>,
    #[arg(long)]
    max_decoded_bytes: Option<u64>,
    #[arg(long)]
    max_triangles: Option<usize>,
    #[arg(long)]
    max_vertices: Option<usize>,
    #[arg(long)]
    max_objects: Option<usize>,
    #[arg(long)]
    max_texture_bytes: Option<u64>,
}
impl BudgetArgs {
    fn limits(&self) -> ModelResult<ImportLimits> {
        let mut l = ImportLimits::default();
        if let Some(v) = self.max_source_bytes {
            l.max_source_bytes = v;
        }
        if let Some(v) = self.max_decoded_bytes {
            l.max_decoded_bytes = v;
        }
        if let Some(v) = self.max_triangles {
            l.max_triangles = v;
        }
        if let Some(v) = self.max_vertices {
            l.max_vertices = v;
        }
        if let Some(v) = self.max_objects {
            l.max_objects = v;
        }
        if let Some(v) = self.max_texture_bytes {
            l.max_texture_bytes = v;
        }
        for (field, value) in [
            ("max_source_bytes", l.max_source_bytes),
            ("max_decoded_bytes", l.max_decoded_bytes),
            ("max_triangles", l.max_triangles as u64),
            ("max_vertices", l.max_vertices as u64),
            ("max_objects", l.max_objects as u64),
        ] {
            if value == 0 {
                return Err(located(
                    "invalid_budget",
                    format!("--{} must be positive.", field.replace('_', "-")),
                    2,
                    field,
                ));
            }
        }
        Ok(l)
    }
}
impl ModelArgs {
    pub fn command_name(&self) -> &'static str {
        match self.action {
            ModelAction::Import { .. } => "model import",
            ModelAction::Status { .. } => "model status",
            ModelAction::Observe { .. } => "model observe",
            ModelAction::Check { .. } => "model check",
            ModelAction::Measure { .. } => "model measure",
            ModelAction::Export { .. } => "model export",
            ModelAction::Pick { .. } => "model pick",
            ModelAction::Select { .. } => "model select",
            ModelAction::Feature { .. } => "model feature",
            ModelAction::Fragile { .. } => "model fragile",
            ModelAction::Edit { .. } => "model edit",
            ModelAction::Repair { .. } => "model repair",
            ModelAction::Accept { .. } => "model accept",
            ModelAction::Undo { .. } => "model undo",
            ModelAction::Feedback { .. } => "model feedback",
            ModelAction::Prepare { .. } => "model prepare",
            ModelAction::ViewExport { .. } => "model view-export",
        }
    }
}
fn destination(
    document: Option<PathBuf>,
    workspace: Option<PathBuf>,
    name: Option<String>,
) -> ModelResult<PathBuf> {
    if let Some(p) = document {
        return Ok(p);
    }
    let root = workspace.ok_or_else(|| {
        located(
            "missing_document",
            "Supply --document, or --workspace and --name.",
            2,
            "document",
        )
    })?;
    if !root.is_dir() {
        return Err(located(
            "missing_workspace",
            format!("Workspace {} does not exist.", root.display()),
            2,
            "workspace",
        ));
    }
    let name = name.ok_or_else(|| {
        located(
            "missing_name",
            "Workspace import requires --name.",
            2,
            "name",
        )
    })?;
    if name.is_empty()
        || name.len() > 80
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(located(
            "invalid_name",
            "Name must contain 1–80 ASCII letters, digits, hyphens or underscores.",
            2,
            "name",
        ));
    }
    Ok(root
        .join(if root.join("job.json").is_file() {
            "derived"
        } else {
            "cad"
        })
        .join(format!("model-{name}")))
}
pub fn run(args: ModelArgs) -> ModelResult<Value> {
    match args.action {
        ModelAction::Import {
            source,
            document,
            workspace,
            name,
            stl_unit_mm,
            height_mm,
            intent_brief,
            intent_recipe,
            intent_limits,
            budget,
        } => {
            let in_workspace = workspace.is_some();
            let document = destination(document, workspace, name)?;
            let options = ImportOptions {
                stl_unit_mm,
                height_mm,
                limits: budget.limits()?,
            };
            match std::fs::symlink_metadata(&document) {
                Ok(_) => {
                    return Err(located(
                        "model_document_exists",
                        format!(
                            "{} already exists; choose a new document or inspect it with model status.",
                            document.display()
                        ),
                        5,
                        "document",
                    ));
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => {
                    return Err(located(
                        "document_io",
                        format!("Cannot inspect {}: {e}", document.display()),
                        3,
                        "document",
                    ));
                }
            }
            if !in_workspace {
                // A missing container is an input/environment error, never an engine failure:
                // refuse before reading the source so nothing is half-created.
                let parent = document
                    .parent()
                    .filter(|p| !p.as_os_str().is_empty())
                    .unwrap_or(std::path::Path::new("."));
                if !parent.is_dir() {
                    let mut e = located(
                        "model_document_parent_missing",
                        format!(
                            "The parent directory {} of --document does not exist; import creates only the document directory itself.",
                            parent.display()
                        ),
                        2,
                        "document",
                    );
                    e.hint = "Create the parent directory (or choose a document path inside an existing directory) and repeat the import.".into();
                    e.recovery = vec![super::mesh::ModelRecovery {
                        argv: vec!["mkdir".into(), "-p".into(), parent.display().to_string()],
                        effect: "Create the missing parent directory; then repeat the same model import.".into(),
                    }];
                    return Err(e);
                }
            }
            let (asset, bytes, format) = import::load_source(&source, &options)?;
            if in_workspace {
                let parent = document
                    .parent()
                    .expect("workspace destination has a parent");
                std::fs::create_dir_all(parent).map_err(|error| {
                    let mut failure = ModelError::new(
                        "workspace_io",
                        format!(
                            "Cannot create model container {}: {error}",
                            parent.display()
                        ),
                        3,
                    );
                    failure.field = Some("workspace".into());
                    failure
                })?;
            }
            let intent_limits: IntentLimits = intent_limits
                .as_deref()
                .map(requests::read_request)
                .transpose()?
                .unwrap_or_default();
            let intents: Vec<_> = intent_brief
                .iter()
                .map(|path| IntentInput {
                    kind: IntentKind::Brief,
                    path: path.as_path(),
                })
                .chain(intent_recipe.iter().map(|path| IntentInput {
                    kind: IntentKind::Recipe,
                    path: path.as_path(),
                }))
                .collect();
            let record = store::create_document_with_intent(
                &document,
                &source,
                &bytes,
                &format,
                &asset,
                &intents,
                &intent_limits,
            )?;
            let (summary, observation_error) = match observe::summary(&asset) {
                Ok(summary) => (summary, Value::Null),
                Err(error) => (Value::Null, json!(error)),
            };
            Ok(
                json!({"document":record,"document_path":document,"summary":summary,
                "observation_error":observation_error,
                "qualification":{"geometry":"unchecked","manufacturing":"unchecked"},
                "next":[{"argv":["3dp","model","status","--document",document],"effect":"Read the preserved model revision."}]}),
            )
        }
        ModelAction::Export {
            document,
            revision,
            request,
            budget,
        } => super::adapters::export::export_from_request(
            &document,
            revision.as_deref(),
            &request,
            &budget.limits()?,
        ),
        ModelAction::Status { document } => {
            Ok(json!({"document":store::status(&document)?,"document_path":document,
                "scope":"Document identity and integrity only. Geometry and slicing evidence live in separate check or prepare results. Compare the candidate revision and hash with this head."}))
        }
        ModelAction::Observe {
            document,
            revision,
            budget,
            observation,
            request,
            output,
        } => {
            let limits = budget.limits()?;
            let (asset, record) =
                store::load_document_with_status(&document, revision.as_deref(), &limits)?;
            if let Some(path) = request {
                let output = output.ok_or_else(|| {
                    located(
                        "missing_output",
                        "Supply --output with --request.",
                        2,
                        "output",
                    )
                })?;
                return requests::observe_from_request(
                    &asset,
                    &ModelBinding::from_status(&record)?,
                    &path,
                    &output,
                );
            }
            if let Some(output) = output {
                let profile = super::prepare::PrepareProfile::default_profile();
                let request = serde_json::from_value(json!({
                    "schema":"3dp/model-observe-request/1",
                    "views":super::prepare::overview_views(&profile.views, None)
                })).map_err(|e| located("invalid_observation_request", e.to_string(), 2, "views"))?;
                return requests::observe_typed_request(
                    &asset, &ModelBinding::from_status(&record)?, request, &document, &output
                );
            }
            let resolved_revision = record["revision"].as_str().expect("verified revision name");
            Ok(
                json!({"document_path":document,"document_id":record["document_id"],
                "revision":resolved_revision,"revision_sha256":record["revision_sha256"],
                "summary":observe::summary_with(&asset, &observation.options())?,
                "observation_scope":"numerical_geometry","images":[],
                "qualification":{"geometry":"unchecked","manufacturing":"unchecked"}}),
            )
        }
        ModelAction::Check {
            document,
            revision,
            request,
            budget,
        } => {
            let (asset, record) = store::load_document_with_status(
                &document,
                revision.as_deref(),
                &budget.limits()?,
            )?;
            requests::check_from_request(
                &asset,
                &ModelBinding::from_status(&record)?,
                request.as_deref(),
            )
        }
        ModelAction::Measure {
            document,
            revision,
            request,
            budget,
        } => measure_requests::measure_from_request(
            &document,
            revision.as_deref(),
            &request,
            &budget.limits()?,
        ),
        ModelAction::Pick {
            document,
            revision,
            request,
            budget,
        } => {
            let (asset, record) = store::load_document_with_status(
                &document,
                revision.as_deref(),
                &budget.limits()?,
            )?;
            requests::pick_from_request(&asset, &ModelBinding::from_status(&record)?, &request)
        }
        ModelAction::Select {
            document,
            revision,
            request,
            selection,
            offset,
            limit,
        } => {
            if let Some(path) = request {
                match selection_requests::select_from_request(
                    &document,
                    revision.as_deref(),
                    &path,
                    &ImportLimits::default(),
                ) {
                    // A located refusal (an ambiguous or absent part) returns its candidates.
                    Err(e) if e.details.is_some() => Ok(refusal_payload(e, &document, &path)),
                    other => other,
                }
            } else {
                let handle = selection.ok_or_else(|| {
                    located(
                        "missing_selection",
                        "Supply --request to create a selection or --selection to read a page.",
                        2,
                        "selection",
                    )
                })?;
                selection_requests::selection_page(
                    &document,
                    &handle,
                    offset.unwrap_or(0),
                    limit.unwrap_or(32),
                )
            }
        }
        ModelAction::Feature {
            document,
            request,
            confirm_protection_change,
            revision,
            name,
            offset,
            limit,
        } => {
            if let Some(path) = request {
                match selection_requests::feature_with_confirmation(&document, &path, confirm_protection_change.as_deref()) {
                    Err(e) if e.details.is_some() => Ok(refusal_payload(e, &document, &path)),
                    other => other,
                }
            } else {
                selection_requests::features(
                    &document,
                    revision.as_deref(),
                    name.as_deref(),
                    offset.unwrap_or(0),
                    limit.unwrap_or(32),
                )
            }
        }
        ModelAction::Fragile {
            document,
            revision,
            min_wall_mm,
            output,
            profile,
            offset,
            limit,
            no_images,
        } => super::fragile_run::run(super::fragile_run::FragileArgs {
            document,
            revision,
            min_wall_mm,
            output,
            profile,
            offset,
            limit,
            images: !no_images,
        }),
        ModelAction::Edit {
            document,
            request,
            propose,
        } => transaction::edit_from_request_with_mode(&document, &request, propose),
        ModelAction::Repair {
            document,
            request,
            propose,
        } => super::repair_run::run(&document, &request, propose),
        ModelAction::Accept { document, request } => {
            transaction::accept_from_request(&document, &request)
        }
        ModelAction::Undo { document, request } => {
            transaction::undo_from_request(&document, &request)
        }
        ModelAction::Prepare {
            document, request, height_mm, base_mm, wall_mm, protect, fragile,
            output, profile, plan_only, resume, from_step,
        } => super::prepare::run(super::prepare::PrepareArgs {
            document, request, height_mm, base_mm, wall_mm, protect, fragile,
            output: output.unwrap_or_default(),
            profile, plan_only, resume, from_step,
        }),
        ModelAction::ViewExport {
            document,
            revision,
            output,
            force,
        } => super::view_export::run(super::view_export::ViewExportArgs {
            document,
            revision,
            output,
            force,
        }),
        ModelAction::Feedback {
            document,
            export,
            slice,
            fragile,
            output,
            policy,
        } => super::feedback::run(super::feedback::FeedbackOptions {
            document,
            export,
            slice,
            fragile,
            output,
            policy,
        }),
    }
}
/// A refusal whose located details (ranked candidates) are the payload; nothing was published.
fn refusal_payload(e: ModelError, document: &std::path::Path, request: &std::path::Path) -> Value {
    let mut payload = json!({"status":"refused",
        "refusal":{"code":e.code,"message":e.message,"exit":e.exit_code,"field":e.field,"hint":e.hint},
        "document":document,"request_path":request,"published":false,
        "qualification":{"geometry":"unchecked","manufacturing":"unchecked"}});
    if let (Some(Value::Object(details)), Some(out)) = (e.details, payload.as_object_mut()) {
        for (k, v) in details {
            out.insert(k, v);
        }
    }
    payload
}

/// Envelope warnings carried by a payload: `boundary_warnings` of `model feature`, `model
/// prepare` and `model select` (a protected or fragile feature bounded by a box, plane or
/// distance cut rather than a natural boundary).
pub fn result_warnings(payload: &Value) -> Vec<(String, String)> {
    let mut warnings: Vec<(String, String)> = payload["boundary_warnings"]
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|w| {
                    Some((w["code"].as_str()?.to_string(), w["message"].as_str()?.to_string()))
                })
                .collect()
        })
        .unwrap_or_default();
    if let Some(count) = payload.pointer("/feedback/counts/overhang/found").and_then(Value::as_u64)
        && count > 0
    {
        warnings.push(("model_overhang_review".into(), format!(
            "Review {count} overhang findings and their locations in feedback.report. These are advisory even when the candidate is ready."
        )));
    }
    if payload["residuals"].as_array().is_some_and(|items|
        items.iter().any(|r| r["kind"] == "uncertain_thin_candidate"))
    {
        warnings.push(("model_thickness_review".into(),
            "Uncertain thin regions were excluded from automatic thickening. Review residuals for the affected selections.".into()));
    }
    warnings
}

/// Located recovery for payload refusals that have a better next step than discovery.
fn result_recovery(command: &str, payload: &Value) -> Vec<super::mesh::ModelRecovery> {
    if command == "model select" && payload["status"] == "refused" {
        let document = payload["document"].as_str().unwrap_or("DOC").to_string();
        let request = payload["request_path"].as_str().unwrap_or("selection.json").to_string();
        let effect = if payload["refusal"]["code"] == "selection_part_ambiguous" {
            "Edit the request: add \"choose\": RANK (a rank from part.candidates) to the part query after checking the images, or move the seed further inside the part; then run this again."
        } else {
            "Edit the request: seed on the protrusion itself (its tip works best), or choose a part from part.candidates with \"choose\": RANK; then run this again."
        };
        return vec![super::mesh::ModelRecovery {
            argv: vec!["3dp".into(), "model".into(), "select".into(), "--document".into(), document, "--request".into(), request],
            effect: effect.into(),
        }];
    }
    Vec::new()
}

/// Preserve check details in the CLI envelope even when a geometry gate fails.
pub fn result_status(command: &str, payload: &Value) -> (i32, Option<ModelError>) {
    if matches!(command, "model select" | "model feature") && payload["status"] == "refused" {
        let refusal = &payload["refusal"];
        let mut e = located(
            refusal["code"].as_str().unwrap_or("selection_refused"),
            refusal["message"].as_str().unwrap_or("Selection refused."),
            refusal["exit"].as_i64().filter(|x| matches!(x, 1..=5 | 130)).unwrap_or(2) as i32,
            refusal["field"].as_str().unwrap_or("query"),
        );
        e.hint = refusal["hint"].as_str().unwrap_or("Nothing was published; read part.candidates.").into();
        e.recovery = result_recovery(command, payload);
        (e.exit_code, Some(e))
    } else if command == "model check" && payload["checks"]["all_clear"] != true {
        let mut e = located(
            "model_checks_not_clear",
            "Declared geometry checks contain defects or incomplete coverage; inspect checks for located findings.",
            1,
            "checks",
        );
        e.hint="Inspect checks.checks[].examples and coverage, correct the located geometry or retry a bounded incomplete check with an explicit sufficient budget. This report does not establish printability.".into();
        e.recovery.push(super::mesh::ModelRecovery {
            argv: vec!["3dp".into(), "help".into(), "model".into(), "repair".into()],
            effect: "Inspect the local repair strategy and its limits before proposing changes.".into(),
        });
        (1, Some(e))
    } else if command == "model repair" && payload["status"] == "refused" {
        let refusal = &payload["refusal"];
        let mut e = located(
            refusal["code"].as_str().unwrap_or("repair_refused"),
            refusal["message"].as_str().unwrap_or("Repair refused."),
            refusal["exit"].as_i64().unwrap_or(1) as i32,
            "repair",
        );
        e.hint = refusal["hint"].as_str().unwrap_or("Nothing was published; read located and windows.").into();
        (e.exit_code, Some(e))
    } else if command == "model feedback" && payload["status"] == "refused" {
        let refusal = &payload["refusal"];
        let mut e = located(
            refusal["code"].as_str().unwrap_or("feedback_refused"),
            refusal["message"].as_str().unwrap_or("Feedback refused."),
            refusal["exit"].as_i64().unwrap_or(1) as i32,
            "slice",
        );
        e.hint = "Inspect placement.proof for the measured disagreement. Slice the exact export again with `3dp slice --route qidi` and map that attempt; a slice of a moved or different mesh cannot be mapped.".into();
        (e.exit_code, Some(e))
    } else if command == "model prepare" && payload["status"] == "failed" {
        let f = &payload["failure"];
        let mut e = located(
            f["code"].as_str().unwrap_or("prepare_step_failed"),
            &format!(
                "Step {} failed: {}",
                f["step"].as_str().unwrap_or("?"),
                f["message"].as_str().unwrap_or("")
            ),
            f["exit"].as_i64().filter(|x| matches!(x, 1..=5 | 130)).unwrap_or(1) as i32,
            f["field"].as_str().unwrap_or("steps"),
        );
        e.hint = format!(
            "Nothing is labelled ready. The head is {} and holds {}. recovery[0] resumes this run from the failed step with a request copy under RUN/next/; inspect failure.details when present and failure.next for templates.",
            payload["head"]["revision"]["revision"].as_str().unwrap_or("?"),
            payload["head"]["holds"].as_str().unwrap_or("the last good revision")
        );
        e.recovery = f["recovery"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|r| {
                Some(super::mesh::ModelRecovery {
                    argv: r["argv"].as_array()?.iter().map(|a| a.as_str().map(str::to_string)).collect::<Option<Vec<_>>>()?,
                    effect: r["effect"].as_str()?.to_string(),
                })
            })
            .collect();
        (e.exit_code, Some(e))
    } else if command == "model prepare" && payload["status"] == "completed" && payload["ready"] != true {
        let mut e = located(
            "prepare_not_ready",
            "Every step completed but blocking residuals remain; the candidate is not ready.",
            1,
            "residuals",
        );
        e.hint = "Show not_ready_reasons and residuals. Follow any located recovery before a new run. Only protected thin walls and fragile support contacts allow explicit user acceptance.".into();
        if payload["residuals"].as_array().is_some_and(|items| items.iter().any(|r| r["kind"] == "edit_thickness_unmeasured")) {
            e.code = "edit_thickness_unmeasured".into();
            e.hint = "Automatic thickening could not verify the core. Inspect residuals for the target, falloff and selection guidance. The offline slice is diagnostic only.".into();
        }
        (1, Some(e))
    } else if command == "model feedback" && payload["complete"] != true {
        let mut e = located(
            "feedback_incomplete",
            "Some layers or the thin-wall screen were not examined within the declared budget; findings cover only the examined range.",
            1,
            "coverage",
        );
        e.hint = "Read coverage.incomplete_reasons; raise the [model_feedback] budget explicitly and rerun into a new --output. Unexamined layers are not clean.".into();
        (1, Some(e))
    } else {
        (0, None)
    }
}
/// Every closed vocabulary an agent writes into model requests: selection query kinds,
/// selection binding kinds, the feature kinds that carry behaviour, and the manufacturing
/// constraint vocabulary (RequirementClass, Criterion, AcceptanceStage, origin kinds).
/// tests/modeller_prepare_guidance.rs fails when an enum variant is missing here.
pub const REQUIREMENT_CLASSES: &[(&str, &str)] = &[
    ("hard_geometry", "Must hold as stated: use for what the user asked to keep (\"keep the face unchanged\", a dimension). Preservation policy, not a measured outcome."),
    ("qualified_process", "A process constraint backed by qualification evidence; `qualification` must name that evidence artifact, otherwise it is refused."),
    ("advisory_prediction", "Advisory: a prediction or concern to watch (\"the tail looks delicate\"); reported, never a hard requirement."),
];
pub const CRITERION_KINDS: &[(&str, &str)] = &[
    ("nominal_dimension", "{nominal_mm}: a source dimension with explicitly unspecified tolerance"),
    ("dimension", "{nominal_mm, minimum_mm, maximum_mm}"),
    ("preserve_opening", "{minimum_clearance_mm}: an opening that must stay open"),
    ("qualitative", "{criterion}: the user's words, unmeasured (\"Keep the face unchanged\")"),
];
pub const ACCEPTANCE_STAGES: &[(&str, &str)] = &[
    ("design", "the nominal model (what the modeller checks)"),
    ("deposited_path", "the sliced toolpaths"),
    ("as_printed", "the physical print before support removal"),
    ("after_removal", "after supports are removed"),
    ("after_finishing", "after sanding, painting or other finishing"),
    ("assembled", "after assembly with other parts"),
];
pub const ORIGIN_KINDS: &[(&str, &str)] = &[
    ("declaration", "{conversation}: declared in this conversation (quote or name it)"),
    ("external", "{source}: a pointer into an imported brief or recipe (model import --intent-brief/--intent-recipe)"),
];

pub fn vocabulary() -> Value {
    let pairs = |list: &[(&str, &str)]| -> Value {
        Value::Array(list.iter().map(|(k, m)| json!({"kind":k,"meaning":m})).collect())
    };
    let gap_kinds = super::prepare::PrepareProfile::default_profile().residual.gap_kinds;
    json!({
        "selection_query_kinds":pairs(super::select::QUERY_KINDS),
        "selection_binding_kinds":[
            {"kind":"selection","meaning":"{selection: SelectionRef}: a stored selection on the request's revision"},
            {"kind":"view_polygon","meaning":"{request: view polygon request}: faces visible inside a polygon of a saved view"},
            {"kind":"feature","meaning":"{feature: NAME}: the named feature's membership resolved on the request's revision"}],
        "compound_query_example":{"bindings":{"keep":{"kind":"feature","feature":"face"}},
            "query":{"kind":"difference","base":{"kind":"bound","name":"keep"},
                "minus":{"kind":"union","of":[{"kind":"bounds","frame":"world","lo_mm":[-1,-1,9],"hi_mm":[1,1,11],"rule":"any_corner"}]}}},
        "feature_kinds":{
            "free_text":"kind is any printable label up to 80 bytes; only the kinds below change behaviour (case-insensitive)",
            "with_behaviour":[
                {"kind":"fragile","effect":"model feedback and model prepare report its slicer support contacts; prepare blocks readiness on them unless accepted"},
                {"kind":"opening","effect":"model repair never patches it; cuts carry it only with a proof; FM07 attached bases refuse it; prepare treats it as a declared gap"},
                {"kind":"boundary","effect":"cut semantics treat it like an opening"},
                {"kind":"gap","effect":"prepare: must survive unchanged or the candidate is not ready"},
                {"kind":"clearance","effect":"prepare: as gap"}],
            "prepare_gap_kinds":gap_kinds,
            "common_labels":["appearance","base","fragile"]},
        "requirement_classes":pairs(REQUIREMENT_CLASSES),
        "criterion_kinds":pairs(CRITERION_KINDS),
        "acceptance_stages":pairs(ACCEPTANCE_STAGES),
        "constraint_origin_kinds":pairs(ORIGIN_KINDS),
        "constraint_example":{"id":"face-preserve","purpose":"Keep the face unchanged","class":"hard_geometry","stage":"design",
            "criterion":{"kind":"qualitative","criterion":"Keep the face unchanged"},"evidence_method":"Exact selected face geometry comparison",
            "qualification":null,"origin":{"kind":"declaration","conversation":"THIS CONVERSATION"}},
        "advisory_example":{"id":"tail-delicate","purpose":"The tail looks delicate","class":"advisory_prediction","stage":"as_printed",
            "criterion":{"kind":"qualitative","criterion":"Watch support contacts on the tail"},"evidence_method":"Slicer support contacts mapped to the feature",
            "qualification":null,"origin":{"kind":"declaration","conversation":"THIS CONVERSATION"}},
        "guides":["docs/fmodeller/SELECTION.md","docs/fmodeller/PREPARE.md","docs/fmodeller/AGENT-INTERFACE.md"]})
}

pub fn contract() -> Value {
    json!({"scope":"Native import/storage, numerical observations, bounded images/sections, revision-bound CPU picks, declared geometry checks, exact selections, named/protected features and bounded native edit batches with proposals and undo, and located geometric measurements with explicit design/profile assumptions. Manufacturing remains separately qualified.",
        "commands":["model import","model status","model observe","model check","model measure","model fragile","model export","model pick","model select","model feature","model edit","model repair","model accept","model undo","model feedback","model prepare","model view-export"],
        "units":"mm","up":"Z","stl_units":"explicit --stl-unit-mm","glb_units":"metres/Y-up converted once",
        "document_schema":"3dp/model/1","revision_schema":"3dp/model-revision/1",
        "default_import_limits":ImportLimits::default(),"requests":requests::contract(),"selection_requests":selection_requests::contract(),"edit_requests":transaction::contract(),"repair":super::repair_run::contract(),"blender_adapter":super::adapters::blender::contract(),"measurement_requests":measure_requests::contract(),"fragile":super::fragile_run::contract(),
        "export_requests":{"schema":"3dp/model-export-request/1","required":["schema","model","format","attribute_loss"],
            "formats":["stl","3mf"],"attribute_loss":["allow_reported","require_none"],
            "stl":"Requires explicit finite nonnegative max_stl_position_error_mm. Actual reopened float32 coordinates must stay within it.",
            "plain_3mf":"World millimetres, indexed shared vertices within each source object, no material or texture delivery.",
            "publication":"New exports/eNNNN directory; exact source revision and accepted head remain unchanged.",
            "intent":"Immutable original sources plus native feature constraints. Missing required source carriers or unresolved protected/required features refuse export.",
            "qualification":"All eight native world checks and all-object intersections on source and actual reopened bytes. Appearance and manufacturing remain separately unchecked.",
            "default_limits":super::adapters::export::ExportLimits::default(),
            "example":{"schema":"3dp/model-export-request/1","model":{"document_id":"FROM_STATUS","revision":"r0001","revision_sha256":"FROM_STATUS_64_HEX"},"format":"3mf","attribute_loss":"allow_reported"}},
        "feedback":super::feedback::contract(),
        "prepare":super::prepare::contract(),
        "vocabulary":vocabulary(),
        "view_export":super::view_export::contract(),
        "feature_revise":{"protection":"Releasing a protected feature or changing its selection returns protection_review. Show the user the change before passing --confirm-protection-change SHA256 for that exact revision.","schema":super::selection_requests::FEATURE_REVISE_SCHEMA,"command":"model feature --document DOC --request revise.json",
            "fields":{"feature":"current name","reason":"why (recorded)","rename":"optional","protect":"optional bool","kind":"optional","description":"optional","selections":"optional stored selections on the current geometry; replace the membership"},
            "lineage":"The feature ID stays; revisions[] records what was replaced, the parent revision and the reason. A metadata revision; geometry is unchanged."},
        "intent_import":{"flags":["--intent-brief","--intent-recipe"],"repeatable":true,
            "storage":"Exact original bytes at intent/SHA.ext, inventory retained in every revision. Import does not infer source-item-to-face correspondence.",
            "feature_fields":["constraints","source_bindings"],"default_limits":IntentLimits::default()},"overwrite":false,"printing":false,
        "max_vertices_scope":"Stored vertices, instance-expanded vertices, and (with height normalization) instance-expanded surface corners.",
        "observation_paging":"--object-offset/--object-limit and --mesh-offset/--mesh-limit; list pages are capped at 1000.",
        "topology_opt_in":"--max-topology-triangles sets both per-mesh and total edge-summary caps; this is not geometry qualification.",
        "examples":[["3dp","model","import","--source","part.stl","--stl-unit-mm","1","--document","part-model"],
            ["3dp","model","import","--source","statue.glb","--height-mm","120","--document","statue-model"],
            ["3dp","model","observe","--document","statue-model"],
            ["3dp","model","observe","--document","statue-model","--request","views.json","--output","observation-001"],
            ["3dp","model","check","--document","statue-model"],
            ["3dp","model","measure","--document","statue-model","--request","measurements.json"],
            ["3dp","model","fragile","--document","statue-model","--revision","r0001","--output","fragile-001"],
            ["3dp","model","pick","--document","statue-model","--request","pick.json"],
            ["3dp","model","export","--document","statue-model","--request","export.json"]]})
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn name_cannot_escape_workspace() {
        assert!(destination(None, Some(std::env::temp_dir()), Some("../escape".into())).is_err());
        assert!(destination(None, Some(std::env::temp_dir()), Some("".into())).is_err());
    }
    #[test]
    fn zero_budget_is_an_error() {
        assert!(
            BudgetArgs {
                max_decoded_bytes: Some(0),
                ..Default::default()
            }
            .limits()
            .is_err()
        );
    }
}
