use clap::{ColorChoice, Parser, Subcommand, error::ErrorKind};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::path::PathBuf;
use threedp_rs::assurance;
use threedp_rs::board::{self, FrameOptions, HandoffOptions};
use threedp_rs::brief;
use threedp_rs::cad_record::{self, RecordOptions};
use threedp_rs::capability::{self, CapabilityFailure};
use threedp_rs::capture::{self, CaptureOptions};
use threedp_rs::colour;
use threedp_rs::construction_material;
use threedp_rs::cost::{self, CostRequest, Rates};
use threedp_rs::decision;
use threedp_rs::doc_selftest;
use threedp_rs::docs_authorisation;
use threedp_rs::docs_brief;
use threedp_rs::docs_cad;
use threedp_rs::docs_examples;
use threedp_rs::docs_gcode;
use threedp_rs::docs_input;
use threedp_rs::docs_machine;
use threedp_rs::docs_other;
use threedp_rs::docs_slice;
use threedp_rs::doctor::{self, Depth};
use threedp_rs::doctor_fix::{self, FixOptions};
use threedp_rs::engineered_slice::{self, EngineeredSliceOptions};
use threedp_rs::envelope::{EnvelopeInput, ErrorObject, RecoveryAction, Warning, envelope};
use threedp_rs::evidence::{Attempt, AttemptFailure, JobLock, artifact, write_json};
use threedp_rs::foundation;
use threedp_rs::gate_authorise::{self, AuthoriseOptions};
use threedp_rs::gate_render::{self, RenderOptions};
use threedp_rs::fal;
use threedp_rs::geometry;
use threedp_rs::r#import::{self, ImportOptions};
use threedp_rs::jobs::{self, JobFailure};
use threedp_rs::manufacturing;
use threedp_rs::operating;
use threedp_rs::package;
use threedp_rs::package_build;
use threedp_rs::path_view;
use threedp_rs::print_intel;
use threedp_rs::project_view;
use threedp_rs::qa_coupon::{self, CouponOptions};
use threedp_rs::qa_fit;
use threedp_rs::readiness;
use threedp_rs::reference::{self, ReferenceOptions};
use threedp_rs::recipe;
use threedp_rs::repository;
use threedp_rs::review_build;
use threedp_rs::robotdocs;
use threedp_rs::scene;
use threedp_rs::skill_check;
use threedp_rs::slice::{self, SliceOptions};
use threedp_rs::slice_compare;
use threedp_rs::status;
use threedp_rs::support_pins::{self, BuildOptions, SuggestOptions};
use threedp_rs::triage;
use threedp_rs::viewer;

mod discovery;
mod simulate_cli;

#[derive(Parser)]
#[command(name = "threedp-rs", color = ColorChoice::Never, disable_help_subcommand = true)]
struct Cli {
    /// Accepted in any position; JSON is the only machine output.
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// List the commands and arguments this Rust build actually accepts.
    Capabilities {
        /// List commands and descriptions without heavy contracts or flag inventories.
        #[arg(long)]
        compact: bool,
        /// Show commands, examples and arguments for one task.
        #[arg(long, value_parser = clap::builder::PossibleValuesParser::new(discovery::workflow_names()))]
        workflow: Option<String>,
        /// Check configured executable locations offline, without starting tools.
        #[arg(long)]
        available: bool,
    },
    /// Check a print recipe and resolve its exact referenced artifacts without running an engine.
    RecipeValidate { recipe: PathBuf },
    /// Describe this Rust build or one command as JSON.
    Help {
        /// Command path, for example "cad record" or "gate render".
        #[arg(value_name = "VERB_OR_ACTION")]
        path: Vec<String>,
    },
    /// Read document evidence and G-code header setpoints.
    Doc(DocArgs),
    /// Compare offline QIDI switching, material overhead and explicit costs.
    Cost(CostArgs),
    /// Create, inspect or apply measured process capabilities.
    Capability(CapabilityArgs),
    /// Plan a manual filament change; checking awaits the Rust toolpath parser.
    Colour(ColourArgs),
    /// Build a portable offline comparison page from exact mesh artifacts.
    Viewer(ViewerArgs),
    /// Build a project page comparing concept art, design and simulated print.
    ProjectView(ProjectViewArgs),
    /// Validate a relocated offline package from its index and local artifacts.
    PackageValidate { directory: PathBuf },
    /// Assemble an accepted artwork job into a portable offline package.
    Package(PackageArgs),
    /// Render current and earlier geometry under matched cameras for review.
    Review(ReviewArgs),
    /// Select an earlier checked geometry candidate without deleting later attempts.
    Select(SelectArgs),
    /// Read artwork job attempts and the current candidate.
    Status(StatusArgs),
    /// Show evidence-bound next actions for an artwork job.
    Guide { job: PathBuf },
    /// Record a scoped review verdict against exact saved evidence.
    Accept(AcceptArgs),
    /// Import an existing mesh or completed generation into an immutable artwork job.
    Import(ImportArgs),
    /// Recheck the current artwork geometry with independent external engines.
    Inspect { job: PathBuf },
    /// Smooth vertices inside explicit normalized bounds and recheck the result.
    Smooth(SmoothArgs),
    /// Rebuild geometry under explicit repair policies and recheck the result.
    Repair(RepairArgs),
    /// Apply a geometry-bound primitive request and independently recheck its output.
    Patch(PatchArgs),
    /// Attach editable text relief to exact selected geometry.
    Text(PatchArgs),
    /// Assign a bounded filament palette and spatial corrections.
    Colours(ColoursArgs),
    /// Edit named material regions from exact saved colour evidence.
    Regions(RegionsArgs),
    /// Save one named selection bound to the current geometry and rendered evidence.
    SelectRegion(SelectRegionArgs),
    /// Slice an artwork job or an engineered project part offline.
    Slice(SliceArgs),
    /// Freeze manufacturing intent and exact inputs; request format: robot-docs slice-plan.
    SlicePlan(SlicePlanArgs),
    /// Freeze named existing parts and declared build placements; request format: help plate-plan.
    PlatePlan(PlatePlanArgs),
    /// Experimental FSlicer (on hold). Use slice with external QIDI Studio or PrusaSlicer for printing.
    SliceNative(SliceNativeArgs),
    /// Reopen an experimental FSlicer package by its selected manifest hash (on hold).
    NativePackage(NativePackageArgs),
    /// Compare experimental FSlicer alternatives offline (on hold).
    OptimizeNative(OptimizeNativeArgs),
    /// Recheck saved CAD, slice or support evidence offline.
    Assess(AssessArgs),
    /// Record an immutable explicit choice of one verified engineered slice.
    SliceSelect(SliceSelectArgs),
    /// Compare two retained offline slice attempts and their settings.
    Compare(CompareArgs),
    /// Read installed configuration and historical printer evidence offline.
    OperatingStatus {
        #[arg(long)]
        project: Option<PathBuf>,
    },
    /// Read-only next actions across engineered projects and artwork jobs.
    Triage(TriageArgs),
    /// Diagnose the host, bundled skills and project; apply only scoped, reversible repairs.
    Doctor(DoctorArgs),
    /// Machine caller handbook carried with the executable.
    RobotDocs { topic: Option<String> },
    /// Build an offline interactive nominal toolpath review page.
    PathView(PathViewArgs),
    /// Expose colour, support and surface-speed tradeoffs from an actual offline slice.
    PrintIntel {
        source: PathBuf,
        #[arg(long)]
        context: Option<PathBuf>,
    },
    /// Create or validate an engineered design brief.
    Brief(BriefArgs),
    /// Measure reference images, compare models and retain immutable evidence.
    Reference(ReferenceArgs),
    /// Record validated Solidcraft or Solidcraft or build123d exports as engineered project evidence.
    Cad(CadArgs),
    /// Analyse physical measurements and generate calibration coupons.
    Qa(QaArgs),
    /// Inspect, edit, render and export versioned Blender artwork.
    Scene(SceneArgs),
    /// Prepare mesh artwork, inspect and protect named features, edit, verify and slice offline.
    Model(threedp_rs::modeller::cli::ModelArgs),
    /// Suggest explicit support contacts or build separate checked pin supports.
    Support(SupportArgs),
    /// Verify a constructed surface or volume against exact saved G-code paths.
    MaterialHandoff(MaterialHandoffArgs),
    /// Draw a KiCad frame or verify its exported enclosure handoff.
    Board(BoardArgs),
    /// Run the canonical author-time checker over named or all bundled skills.
    Skill(SkillArgs),
    /// Capture actual production prints, original photos and measured outcomes.
    Capture(CaptureArgs),
    /// Predict printed geometry and physical behavior from sliced G-code.
    Simulate(SimulateArgs),
    /// Submit and retrieve optional fal.ai generation jobs.
    Fal(FalArgs),
    /// Render and answer an offline print confirmation gate.
    Gate(GateArgs),
}

#[derive(clap::Args)]
struct ReferenceArgs {
    /// JSON operation and arguments; see docs/REFERENCE.md.
    #[arg(long)]
    request: PathBuf,
    /// New directory for the immutable record and generated artifacts.
    #[arg(long)]
    output: PathBuf,
    /// Previous 3dp/reference/1 record to extend.
    #[arg(long)]
    input: Option<PathBuf>,
    /// Python interpreter with the optional reference requirements installed.
    #[arg(long)]
    interpreter: Option<PathBuf>,
    /// Blender executable, for the explicit model action only.
    #[arg(long)]
    blender: Option<PathBuf>,
    /// Maximum worker execution time in seconds (1–1800).
    #[arg(long, default_value_t = 600)]
    timeout: u64,
}

#[derive(clap::Args)]
struct CaptureArgs {
    #[arg(long, global = true)]
    root: Option<PathBuf>,
    #[command(subcommand)]
    action: Option<CaptureAction>,
}

#[derive(clap::Args)]
struct SimulateArgs {
    #[command(subcommand)]
    action: Option<SimulateAction>,
}

#[derive(Subcommand)]
enum SimulateAction {
    /// Replayed whole-plate native events and independently audited final G-code.
    NativePlate {
        /// Exact existing native plate package directory.
        package: PathBuf,
        /// Lowercase SHA-256 of its native-package.json manifest.
        #[arg(long)]
        sha256: String,
        /// New local output directory; existing paths are never overwritten.
        #[arg(long)]
        output: PathBuf,
        /// Independent caller admission limits JSON; original source caps still apply.
        #[arg(long)]
        limits: Option<PathBuf>,
        /// Independent reader memory/time ceilings JSON.
        #[arg(long)]
        resources: Option<PathBuf>,
        /// Existing simulator model name or TOML path.
        #[arg(long)]
        model: Option<String>,
        /// Checked model calibration JSON or TOML.
        #[arg(long)]
        calibration: Option<PathBuf>,
        /// Exact simulation context JSON.
        #[arg(long)]
        context: Option<PathBuf>,
        /// Existing simulator feature selectors JSON.
        #[arg(long)]
        features: Option<PathBuf>,
        /// Bounded physics element budget; cannot exceed the original default.
        #[arg(long, default_value_t = 3_000_000)]
        max_elements: usize,
        /// Physics element size in millimetres (0.05..=5).
        #[arg(long, default_value_t = 0.5)]
        element_mm: f64,
        /// Raster spacing in millimetres (0.02..=0.25).
        #[arg(long, default_value_t = 0.1)]
        raster_mm: f64,
        /// Disable the existing dynamics model on both routes.
        #[arg(long)]
        no_dynamics: bool,
        /// Shared thermal model on both complete routes.
        #[arg(long, value_parser = ["field", "lumped"], default_value = "field")]
        thermal: String,
    },
    /// Simulate a sliced job and render its predicted finish beside a design STL or GLB.
    Preview {
        source: PathBuf,
        #[arg(long)]
        output: PathBuf,
        #[arg(long)]
        design: PathBuf,
        #[arg(long)]
        region: Option<String>,
        #[arg(long)]
        context: Option<PathBuf>,
        #[arg(long, conflicts_with = "printer_state")]
        ambient_c: Option<f64>,
        #[arg(long)]
        printer_state: Option<PathBuf>,
        #[arg(long)]
        model: Option<String>,
        #[arg(long)]
        calibration: Option<PathBuf>,
        #[arg(long)]
        features: Option<PathBuf>,
        #[arg(long, default_value = "iso,detail,side")]
        views: String,
        #[arg(long, value_parser = ["kept", "removed"], default_value = "removed")]
        supports: String,
        #[arg(long, value_parser = ["raking", "studio"], default_value = "raking")]
        light: String,
        #[arg(long, default_value_t = 1600)]
        size: u32,
        #[arg(long, default_value_t = 64)]
        samples: u32,
        #[arg(long, default_value_t = 0.0)]
        detail_mm: f64,
        #[arg(long)]
        focus: Option<String>,
        #[arg(long)]
        direction: Option<String>,
        #[arg(long)]
        colour: Option<String>,
        #[arg(long, value_parser = ["field", "lumped"], default_value = "field")]
        thermal: String,
    },
    Run {
        source: Option<PathBuf>,
        #[arg(long)]
        output: Option<PathBuf>,
        #[arg(long)]
        region: Option<String>,
        #[arg(long, conflicts_with = "printer_state")]
        ambient_c: Option<f64>,
        #[arg(long)]
        printer_state: Option<PathBuf>,
        #[arg(long)]
        model: Option<String>,
        #[arg(long)]
        calibration: Option<PathBuf>,
        #[arg(long)]
        context: Option<PathBuf>,
        #[arg(long)]
        features: Option<PathBuf>,
        #[arg(long)]
        colour: Option<String>,
        #[arg(long)]
        no_mesh: bool,
        #[arg(long)]
        ply: bool,
        #[arg(long)]
        no_dynamics: bool,
        #[arg(long, value_parser = ["warn", "fail"])]
        fail_on: Option<String>,
        #[arg(long, default_value_t = 0.5)]
        element_mm: f64,
        #[arg(long, default_value_t = 0.1)]
        raster_mm: f64,
        #[arg(long, default_value_t = 3_000_000)]
        max_elements: usize,
        #[arg(long, default_value_t = 1_500_000)]
        mesh_max_elements: usize,
        #[arg(long)]
        allow_partial_parse: bool,
        #[arg(long, value_parser = ["field", "lumped"], default_value = "field")]
        thermal: String,
        #[arg(long)]
        force: bool,
    },
    /// Render into DIR/photo/kept or DIR/photo/removed, with matching cameras for both states.
    Render {
        directory: Option<PathBuf>,
        #[arg(long)]
        design: Option<PathBuf>,
        #[arg(long, default_value = "iso,detail,side")]
        views: String,
        #[arg(long, value_parser = ["kept", "removed"], default_value = "kept")]
        supports: String,
        #[arg(long, value_parser = ["filament", "risk", "heat"], default_value = "filament")]
        colour_mode: String,
        #[arg(long, value_parser = ["raking", "studio"], default_value = "raking")]
        light: String,
        #[arg(long, default_value_t = 1600)]
        size: u32,
        #[arg(long, default_value_t = 64)]
        samples: u32,
        #[arg(long, default_value_t = 0.0)]
        detail_mm: f64,
        #[arg(long)]
        focus: Option<String>,
        #[arg(long)]
        direction: Option<String>,
        #[arg(long, default_value_t = 0.0)]
        design_remesh_mm: f64,
        #[arg(long)]
        force: bool,
    },
    Fit {
        report: Option<PathBuf>,
        #[arg(long)]
        measured: Option<PathBuf>,
    },
    SelfTest,
    Study {
        source: PathBuf,
        #[arg(long)]
        output: PathBuf,
    },
    Convergence {
        source: PathBuf,
        #[arg(long)]
        output: PathBuf,
        #[arg(long)]
        features: Option<PathBuf>,
        #[arg(long)]
        model: Option<String>,
        #[arg(long)]
        context: Option<PathBuf>,
        #[arg(long)]
        region: Option<String>,
        /// Concurrent simulations (1–8); each worker needs its own simulation memory.
        #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u8).range(1..=8))]
        jobs: u8,
    },
    Uncertainty {
        source: PathBuf,
        #[arg(long)]
        parameters: PathBuf,
        #[arg(long)]
        output: PathBuf,
        #[arg(long)]
        features: Option<PathBuf>,
        #[arg(long)]
        model: Option<String>,
        #[arg(long)]
        context: Option<PathBuf>,
        #[arg(long)]
        region: Option<String>,
        /// Concurrent simulations (1–8); each worker needs its own simulation memory.
        #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u8).range(1..=8))]
        jobs: u8,
    },
}

#[derive(Subcommand)]
enum CaptureAction {
    /// Freeze audited native prediction into an explicit local capture archive; no transport or print.
    PrepareNative(capture::native_cli::Args),
    Prepare {
        source: PathBuf,
        #[arg(long)]
        context: PathBuf,
        #[arg(long = "asset")]
        assets: Vec<PathBuf>,
        #[arg(long)]
        prediction: Option<PathBuf>,
    },
    Send {
        source: PathBuf,
        #[arg(long)]
        context: PathBuf,
        #[arg(long = "asset")]
        assets: Vec<PathBuf>,
        #[arg(long)]
        prediction: Option<PathBuf>,
        #[arg(long)]
        host: String,
    },
    Watch {
        #[arg(long)]
        printer: String,
        #[arg(long, default_value_t = 600.0)]
        cooldown: f64,
        #[arg(long = "camera-interval", default_value_t = 5.0)]
        camera_interval: f64,
        #[arg(long = "camera-origin")]
        camera_origin: Option<String>,
        #[arg(long = "min-free-gb", default_value_t = 2.0)]
        min_free_gb: f64,
        #[arg(long = "motion-trace")]
        motion_trace: bool,
    },
    Status,
    Photo {
        #[arg(long)]
        run: String,
        #[arg(long)]
        specimen: String,
        #[arg(long, value_parser = ["on-bed", "before-removal", "after-removal", "after-finishing"])]
        stage: String,
        #[arg(long, value_parser = ["overview", "top", "bottom", "front", "back", "left", "right", "oblique", "detail", "scale"])]
        view: String,
        #[arg(long, default_value = "")]
        note: String,
        #[arg(required = true, num_args = 1..)]
        files: Vec<PathBuf>,
    },
    Observe {
        source: PathBuf,
        #[arg(long)]
        run: String,
        #[arg(long)]
        specimen: String,
    },
    Label {
        source: PathBuf,
        #[arg(long)]
        run: String,
    },
    Bind {
        #[arg(long)]
        run: String,
        #[arg(long)]
        input: String,
    },
    Dataset {
        #[arg(long)]
        output: PathBuf,
    },
    Verify {
        #[arg(long)]
        run: String,
    },
    Fit {
        #[arg(long)]
        run: String,
    },
    Replay {
        #[arg(long)]
        run: String,
        #[arg(long)]
        output: PathBuf,
        #[arg(long)]
        model: Option<String>,
        #[arg(long)]
        region: Option<String>,
        #[arg(long, value_parser = ["field", "lumped"], default_value = "field")]
        thermal: String,
    },
    Measure {
        source: PathBuf,
        #[arg(long)]
        run: String,
        #[arg(long)]
        specimen: String,
    },
    Learn {
        source: PathBuf,
        #[arg(long)]
        output: PathBuf,
    },
    Compare {
        #[arg(long)]
        run: String,
        #[arg(long)]
        candidate: Option<PathBuf>,
    },
}

#[derive(clap::Args)]
struct GateArgs {
    #[command(subcommand)]
    action: GateAction,
}

#[derive(clap::Args, Default)]
struct TriageArgs {
    job: Option<PathBuf>,
    #[arg(long)]
    project: Option<String>,
}

#[derive(clap::Args)]
struct DoctorArgs {
    #[arg(long)]
    only: Option<String>,
    #[arg(long, conflicts_with = "deep")]
    quick: bool,
    #[arg(long)]
    deep: bool,
    #[arg(long)]
    online: bool,
    #[arg(long)]
    project: Option<PathBuf>,
    #[arg(long)]
    explain: Option<String>,
    #[arg(long)]
    no_artifacts: bool,
    #[arg(long)]
    fix: bool,
    #[arg(long, global = true)]
    dry_run: bool,
    #[arg(long)]
    yes: bool,
    #[arg(long)]
    ls: bool,
    #[arg(long, num_args = 0..=1, default_missing_value = "latest")]
    undo: Option<String>,
    #[command(subcommand)]
    action: Option<DoctorAction>,
}

#[derive(Subcommand)]
enum DoctorAction {
    Ls,
    Undo { run_id: Option<String> },
}

#[derive(clap::Args)]
struct PathViewArgs {
    /// G-code file to display.
    gcode: PathBuf,
    /// Optional second G-code file for a side-by-side comparison.
    #[arg(long)]
    after: Option<PathBuf>,
    /// Destination HTML file for the local viewer.
    #[arg(long)]
    output: PathBuf,
    #[arg(long)]
    report: Option<PathBuf>,
    #[arg(long = "after-report")]
    after_report: Option<PathBuf>,
}

#[derive(clap::Args)]
struct BriefArgs {
    #[command(subcommand)]
    action: Option<BriefAction>,
}

#[derive(clap::Args)]
struct CadArgs {
    #[command(subcommand)]
    action: Option<CadAction>,
}

#[derive(Subcommand)]
enum CadAction {
    /// Record one Solidcraft or build123d export set. Use --dry-run to preview moves.
    Record(Box<CadRecordArgs>),
    SelfTest,
}

#[derive(clap::Args)]
struct CadRecordArgs {
    /// Existing engineered project directory.
    #[arg(long)]
    project: PathBuf,
    /// Common filename stem, for example base for base.sc and base.step.
    #[arg(long)]
    part: String,
    /// Scratch directory outside the project namespace with PART.step and PART.sc (Solidcraft) or PART.py (build123d).
    #[arg(long = "from")]
    source: PathBuf,
    /// Brief path relative to the project. Required for the standard CAD checks.
    #[arg(long)]
    brief: Option<PathBuf>,
    /// Pass "$(solidcraft-cli --version)", a version object like {"build123d":"0.11.1"}, or @FILE.
    #[arg(long = "toolchain-json")]
    toolchain_json: Option<String>,
    /// Version evidence source (solidcraft_cli or importlib). Inferred from the supplied versions.
    #[arg(long = "toolchain-source")]
    toolchain_source: Option<String>,
    /// Required when the export set includes STL or 3MF. Supply the matching mesh check report.
    #[arg(long = "export-check")]
    export_check: Option<PathBuf>,
    /// Printability report to retain with the part. Required for the standard CAD checks.
    #[arg(long)]
    printability: Option<PathBuf>,
    /// Measurement report to retain with the part.
    #[arg(long)]
    measure: Option<PathBuf>,
    /// Manufacturing criteria document.
    #[arg(long)]
    criteria: Option<PathBuf>,
    /// Parameter names and numeric values as JSON or @FILE.
    #[arg(long = "parameters-json")]
    parameters_json: Option<String>,
    /// Comma-separated object names.
    #[arg(long)]
    objects: Option<String>,
    #[arg(long)]
    notes: Option<String>,
    /// Required even for dry runs. Use only after the CAD kernel validated this design.
    #[arg(long = "validate-passed")]
    validate_passed: bool,
    /// Allow replacing existing files for this part.
    #[arg(long)]
    replace: bool,
    /// Show the planned moves without writing to the project.
    #[arg(long = "dry-run")]
    dry_run: bool,
    /// External document validator script.
    #[arg(long = "validate-doc")]
    validate_doc: Option<PathBuf>,
}

#[derive(clap::Args)]
struct SkillArgs {
    #[command(subcommand)]
    action: Option<SkillAction>,
}

#[derive(clap::Args)]
struct QaArgs {
    #[command(subcommand)]
    action: Option<QaAction>,
}

#[derive(clap::Args)]
struct SceneArgs {
    #[command(subcommand)]
    action: SceneAction,
}

#[derive(clap::Args)]
struct MaterialHandoffArgs {
    #[arg(long)]
    manifest: PathBuf,
    #[arg(long)]
    gcode: PathBuf,
    #[arg(long)]
    spool_tools: PathBuf,
    #[arg(long)]
    zones: PathBuf,
    #[arg(long)]
    project_report: Option<PathBuf>,
    #[arg(long)]
    project: Option<PathBuf>,
    #[arg(long)]
    output: Option<PathBuf>,
}

#[derive(clap::Args)]
struct BoardArgs {
    #[command(subcommand)]
    action: Option<BoardAction>,
}

#[derive(Subcommand)]
enum BoardAction {
    Frame {
        pcb: PathBuf,
        #[arg(long)]
        width: f64,
        #[arg(long)]
        height: f64,
        #[arg(long, default_value_t = 0.0)]
        radius: f64,
        #[arg(long = "place-at", default_value = "100,100")]
        place_at: String,
        #[arg(long,default_value="lower-left",value_parser=["lower-left","lower-right","upper-left","upper-right","center","none"])]
        origin: String,
        #[arg(long="grid-origin",default_value="match",value_parser=["match","keep"])]
        grid_origin: String,
        #[arg(long = "line-width", default_value_t = 0.1)]
        line_width: f64,
        #[arg(long="mounting-holes",default_value="none",value_parser=["none","corners"])]
        mounting_holes: String,
        #[arg(long = "hole-diameter", default_value_t = 3.2)]
        hole_diameter: f64,
        #[arg(long = "hole-inset")]
        hole_inset: Option<f64>,
        #[arg(long = "hole-pad", default_value_t = 0.0)]
        hole_pad: f64,
        #[arg(long)]
        replace: bool,
        #[arg(long = "dry-run")]
        dry_run: bool,
        #[arg(long)]
        interpreter: Option<PathBuf>,
        #[arg(long, default_value_t = 120.0)]
        timeout: f64,
    },
    Handoff {
        project: Option<PathBuf>,
        #[arg(long)]
        step: Option<PathBuf>,
        #[arg(long)]
        dxf: Option<PathBuf>,
        #[arg(long = "frame-summary")]
        frame_summary: Option<PathBuf>,
        #[arg(long = "drc-report")]
        drc_report: Option<PathBuf>,
        #[arg(long)]
        out: Option<PathBuf>,
        #[arg(long = "copy-dir")]
        copy_dir: Option<PathBuf>,
        #[arg(long = "no-copy")]
        no_copy: bool,
        #[arg(long = "allow-outline-only")]
        allow_outline_only: bool,
        #[arg(long, default_value_t = 0.005)]
        tolerance: f64,
        #[arg(long = "verify-reexport")]
        verify_reexport: Option<PathBuf>,
        #[arg(long = "dry-run")]
        dry_run: bool,
        #[arg(long)]
        force: bool,
        #[arg(long = "self-test")]
        self_test: bool,
    },
}

#[derive(Subcommand)]
enum SceneAction {
    Init {
        #[arg(long)]
        source: PathBuf,
        #[arg(long)]
        job: PathBuf,
        #[arg(long = "height-mm")]
        height_mm: Option<f64>,
    },
    Status {
        job: PathBuf,
    },
    Feature {
        job: PathBuf,
        #[arg(long)]
        name: String,
        #[arg(long = "object")]
        objects: Vec<String>,
        #[arg(long = "objects-file")]
        objects_file: Option<PathBuf>,
    },
    Apply {
        job: PathBuf,
        #[arg(long)]
        request: PathBuf,
    },
    Render {
        job: PathBuf,
        #[arg(long)]
        views: PathBuf,
    },
    Export {
        job: PathBuf,
        #[arg(long)]
        feature: Option<String>,
        #[arg(long = "object")]
        objects: Vec<String>,
        #[arg(long, default_value = "candidate")]
        label: String,
    },
    Construct {
        job: PathBuf,
        #[arg(long)]
        recipe: PathBuf,
    },
    Gallery {
        job: PathBuf,
    },
}

#[derive(clap::Args)]
struct SupportArgs {
    #[command(subcommand)]
    action: SupportAction,
}

#[derive(Subcommand)]
enum SupportAction {
    Suggest {
        #[arg(long)]
        mesh: PathBuf,
        #[arg(long)]
        output: PathBuf,
        #[arg(long = "min-z")]
        min_z: Option<f64>,
        #[arg(long)]
        radius: Option<f64>,
        #[arg(long = "exclude-box")]
        exclude_boxes: Vec<String>,
    },
    Build {
        #[arg(long)]
        mesh: PathBuf,
        #[arg(long)]
        contacts: PathBuf,
        #[arg(long)]
        output: PathBuf,
        #[arg(long)]
        tip: Option<f64>,
        #[arg(long)]
        gap: Option<f64>,
        #[arg(long)]
        stem: Option<f64>,
        #[arg(long = "base-diam")]
        base_diam: Option<f64>,
        #[arg(long = "arm-max")]
        arm_max: Option<f64>,
        #[arg(long = "index-max-edge")]
        index_max_edge: Option<f64>,
        #[arg(long = "bed-centre")]
        bed_centre: Option<String>,
        #[arg(long = "bed-mast")]
        bed_mast: bool,
        #[arg(long = "drop-refused")]
        drop_refused: bool,
        #[arg(long = "exclude-box")]
        exclude_boxes: Vec<String>,
    },
}

#[derive(Subcommand)]
enum QaAction {
    /// Compare confirmed physical measurements and recurring defects under matched print conditions.
    History {
        /// Read each project's qa/measurement/*.json files. Repeat for multiple projects.
        #[arg(long = "project", value_name = "PATH")]
        projects: Vec<PathBuf>,
        /// One or more existing 3dp/measurement/1 documents.
        #[arg(value_name = "MEASUREMENT")]
        documents: Vec<PathBuf>,
    },
    /// Analyse a single measurement and optionally propose slicer adjustments.
    Fit {
        document: Option<PathBuf>,
        #[arg(long, value_parser = ["qidi_studio", "orca", "prusaslicer"])]
        route: Option<String>,
        #[arg(long = "physical-evidence")]
        physical_evidence: bool,
        #[arg(long = "self-test")]
        self_test: bool,
    },
    /// Generate editable calibration coupons without slicing or printing.
    Coupon {
        #[arg(long = "out-dir")]
        out_dir: PathBuf,
        #[arg(long = "with-hex")]
        with_hex: bool,
        #[arg(long = "no-step")]
        no_step: bool,
        #[arg(long = "no-plate")]
        no_plate: bool,
        #[arg(long, default_value = "")]
        only: String,
        #[arg(long, default_value_t = 0.005)]
        tolerance: f64,
        #[arg(long)]
        interpreter: Option<PathBuf>,
        #[arg(long, default_value_t = 600.0)]
        timeout: f64,
    },
}

#[derive(Subcommand)]
enum SkillAction {
    Check {
        directories: Vec<PathBuf>,
        #[arg(long = "all")]
        every: bool,
        #[arg(long)]
        strict: bool,
    },
}

#[derive(Subcommand)]
enum BriefAction {
    /// Create a project tree and honest unknown-dimension brief.
    Init {
        #[arg(long)]
        name: String,
        #[arg(long)]
        intent: String,
        #[arg(long = "ref")]
        refs: Vec<String>,
        #[arg(long, default_value = "parametric", value_parser = ["parametric", "organic", "hybrid", "buy"])]
        route: String,
        #[arg(long)]
        base: Option<PathBuf>,
    },
    /// Validate a 3dp/brief/1 document and its optional exact artifacts.
    Validate {
        #[arg(default_value = "brief/brief.md")]
        document: PathBuf,
        #[arg(long)]
        require_artifacts: bool,
        #[arg(long)]
        strict: bool,
    },
}

#[derive(Subcommand)]
enum GateAction {
    /// Render an offline machine-command gate from the reviewed effects in a JSON request.
    MachineRender {
        /// Printer, purpose, command, heats, moves, expected_duration_s, abort and leaves.
        request: PathBuf,
        #[arg(long)]
        out_dir: PathBuf,
    },
    /// Verify and record one operator reply. Never sends the command.
    MachineAuthorise {
        /// Directory containing machine-gate.txt and its unanswered draft.
        directory: PathBuf,
        /// Operator's exact response. Omit to prompt on a terminal.
        #[arg(long, allow_hyphen_values = true)]
        confirmation: Option<String>,
        #[arg(long)]
        by: String,
    },
    /// Render the offline print gate and an unanswered draft when every check passes.
    Render {
        /// Exact exported G-code. For offline review add --rehearsal.
        gcode: Option<PathBuf>,
        #[arg(long)]
        self_test: bool,
        /// Normalised summary.json beside the G-code by default.
        #[arg(long)]
        bundle: Option<PathBuf>,
        /// Directory for the human-readable review and any unanswered draft.
        #[arg(long = "out-dir")]
        out_dir: Option<PathBuf>,
        /// Unique name uploaded to the printer for this exact attempt.
        #[arg(long = "printer-filename")]
        printer_filename: Option<String>,
        /// Saved file metadata JSON for the uploaded job, including size.
        #[arg(long = "remote-metadata")]
        remote_metadata: Option<PathBuf>,
        /// Saved ready, idle and current heater state in JSON.
        #[arg(long = "printer-state")]
        printer_state: Option<PathBuf>,
        /// Saved Box enable and slot variables for a mapped job.
        #[arg(long = "box-readback")]
        box_readback: Option<PathBuf>,
        /// Inspect the file offline and write rehearsal.txt only. No approval is possible.
        #[arg(long)]
        rehearsal: bool,
        /// Re-render an unanswered gate. Existing authorisations are immutable.
        #[arg(long)]
        force: bool,
    },
    /// Bind an explicit answer to an exact rendered gate and G-code file.
    Authorise {
        gcode: PathBuf,
        #[arg(long)]
        gate: PathBuf,
        /// Operator's exact response. Omit to prompt on a terminal.
        #[arg(long, allow_hyphen_values = true)]
        confirmation: Option<String>,
        #[arg(long)]
        by: Option<String>,
        #[arg(long)]
        draft: Option<PathBuf>,
        #[arg(long = "out-dir")]
        out_dir: Option<PathBuf>,
    },
}

#[derive(clap::Args)]
struct DocArgs {
    #[command(subcommand)]
    action: Option<DocAction>,
}

#[derive(Subcommand)]
enum DocAction {
    /// Validate a CAD or slice JSON document and its exact artifact references.
    Validate {
        document: PathBuf,
        #[arg(long)]
        require_artifacts: bool,
        #[arg(long)]
        strict: bool,
    },
    /// Read PRINT_START and bare M-code setpoints from the file header.
    ParseGcode {
        file: PathBuf,
        #[arg(long, default_value_t = docs_gcode::DEFAULT_SCAN_LINES)]
        scan_lines: i64,
    },
    /// Print a contract example for one document schema.
    Example { schema: String },
    /// Check the embedded examples, safety refusals, and header parser.
    SelfTest,
}

#[derive(clap::Args)]
struct FalArgs {
    #[command(subcommand)]
    action: FalAction,
}

#[derive(clap::Subcommand)]
enum FalAction {
    /// Submit one paid request; sends the provided JSON and optional image to fal.ai.
    Submit {
        #[arg(long)] model: String,
        #[arg(long)] request: PathBuf,
        #[arg(long)] output: PathBuf,
        #[arg(long)] image: Vec<PathBuf>,
        #[arg(long, default_value = "image_url")] image_field: String,
        /// Ask fal not to retain request and response payloads in request history.
        #[arg(long)] no_store: bool,
    },
    /// Read the state of an already-submitted request.
    Status { #[arg(long)] receipt: PathBuf },
    /// Attach a known provider request ID to a retained submission intent.
    Recover { #[arg(long)] intent: PathBuf, #[arg(long)] request_id: String, #[arg(long)] output: PathBuf },
    /// Retrieve and save the completed model to a new directory.
    Result { #[arg(long)] receipt: PathBuf, #[arg(long)] output: PathBuf,
             #[arg(long)] field: Option<String>,
             /// Save the provider's JSON result, including any private URLs, instead of downloading a GLB.
             #[arg(long)] json_result: bool },
}

#[derive(clap::Args)]
struct PatchArgs {
    job: PathBuf,
    #[arg(long)]
    request: PathBuf,
}

#[derive(clap::Args)]
struct PlatePlanArgs {
    /// Native plate request with named frozen-plan artifacts and explicit allowed placements.
    #[arg(long)]
    request: PathBuf,
    /// New frozen plate JSON file; an existing file is never replaced.
    #[arg(long)]
    output: PathBuf,
    /// Independent Limits JSON; bounded defaults never adopt request-supplied ceilings.
    #[arg(long)]
    limits: Option<PathBuf>,
    /// Independent ReaderResources JSON; defaults to 2 GiB and 120 s.
    #[arg(long)]
    resources: Option<PathBuf>,
}

#[derive(clap::Args)]
struct SliceNativeArgs {
    /// Existing engineered project or artwork job; its layout is preserved.
    workspace: PathBuf,
    /// Frozen manufacturing plan, or frozen native plate with --plate-owner.
    #[arg(long)]
    plan: PathBuf,
    /// Explicit native-slice-policy/1 including the real FS07 envelope/process profile.
    #[arg(long)]
    policy: PathBuf,
    /// Retained FS00 Q2 reference G-code; exact captured digest is required by FS03.
    #[arg(long)]
    reference_gcode: PathBuf,
    /// Publish a frozen plate in this original instance's existing workspace.
    #[arg(long)]
    plate_owner: Option<String>,
    /// Independent Limits JSON for plate admission/replay; bounded defaults apply.
    #[arg(long, requires = "plate_owner")]
    limits: Option<PathBuf>,
    /// Independent ReaderResources JSON for plate admission/replay; defaults to 2 GiB and 120 s.
    #[arg(long, requires = "plate_owner")]
    resources: Option<PathBuf>,
}
#[derive(clap::Args)]
struct OptimizeNativeArgs {
    /// Existing exact FS08 package directory; original FS01 sources are required for variants.
    directory: PathBuf,
    /// Selected lowercase SHA-256 of native-package.json.
    #[arg(long)]
    sha256: String,
    /// Explicit bounded native-optimization-policy/1 JSON (maximum 1 MiB); see help optimize-native.
    #[arg(long)]
    policy: PathBuf,
    /// Complete immutable simulation model JSON.
    #[arg(long)]
    model: PathBuf,
    /// Frozen context JSON, including direct/emitted prediction tolerances.
    #[arg(long)]
    context: PathBuf,
    /// New output directory. Existing evidence is never overwritten.
    #[arg(long)]
    output: PathBuf,
}

#[derive(clap::Args)]
struct NativePackageArgs {
    /// Native attempt directory (may be relocated).
    directory: PathBuf,
    /// Previously selected SHA-256 of native-package.json.
    #[arg(long)]
    sha256: String,
    /// Explicit reader Limits JSON; defaults remain bounded and never adopt package-supplied limits.
    #[arg(long)]
    limits: Option<PathBuf>,
    /// ReaderResources JSON with memory_bytes and wall_time_seconds; defaults to 2 GiB and 120 s.
    #[arg(long)]
    resources: Option<PathBuf>,
}

#[derive(clap::Args)]
struct SlicePlanArgs {
    /// Existing artwork/scene/model workspace or engineered project directory.
    #[arg(required_unless_present = "project", conflicts_with = "project")]
    workspace: Option<PathBuf>,
    /// Existing engineered project directory (alternative to WORKSPACE).
    #[arg(
        long,
        required_unless_present = "workspace",
        conflicts_with = "workspace"
    )]
    project: Option<PathBuf>,
    /// Manufacturing request with exact source/profile references and intended requirements.
    #[arg(long)]
    request: PathBuf,
}

#[derive(clap::Args)]
struct ColoursArgs {
    job: PathBuf,
    #[arg(long)]
    reclassify: bool,
    #[arg(long, value_parser=["vertexcolour","textured"],conflicts_with="colour_source")]
    source_variant: Option<String>,
    #[arg(long)]
    colour_source: Option<PathBuf>,
    #[arg(long)]
    source_map: Option<PathBuf>,
    #[arg(long)]
    palette: Option<String>,
    #[arg(long)]
    base_colour: Option<String>,
    #[arg(long)]
    assign: Option<String>,
    #[arg(long)]
    to: Option<String>,
    #[arg(long = "box", num_args = 6)]
    box_bounds: Option<Vec<f64>>,
    #[arg(long)]
    from_colour: Option<String>,
    #[arg(long)]
    clear_edits: bool,
}

#[derive(clap::Args)]
struct RegionsArgs {
    job: PathBuf,
    #[arg(long)]
    operations: PathBuf,
    #[arg(long)]
    from_attempt: Option<String>,
}

#[derive(clap::Args)]
struct SelectRegionArgs {
    job: PathBuf,
    #[arg(long)]
    request: PathBuf,
}

#[derive(clap::Args)]
struct AssessArgs {
    /// Choose cad, slice or support.
    kind: String,
    /// CAD record JSON for cad, attempt directory for slice, G-code file for support.
    input: PathBuf,
    #[arg(long)]
    output: Option<PathBuf>,
    /// For support, supply the removal review bound to this G-code.
    #[arg(long = "removal-review")]
    removal_review: Option<PathBuf>,
}

#[derive(clap::Args)]
struct SliceSelectArgs {
    gcode: PathBuf,
    #[arg(long)]
    reason: String,
    /// SHA-256 of the reviewed current selection, or `none` for the first choice.
    #[arg(long)]
    expected_selection: String,
}

#[derive(clap::Args)]
struct CompareArgs {
    /// Baseline slice attempt directory.
    before: PathBuf,
    /// Candidate slice attempt directory.
    after: PathBuf,
    #[arg(long)]
    output: Option<PathBuf>,
}

#[derive(clap::Args)]
struct SliceArgs {
    /// Artwork job directory. Engineered parts require --project, --model, --label and --route instead.
    job: Option<PathBuf>,
    /// Engineered project directory; attempt goes into print/NNNN-label/.
    #[arg(long)]
    project: Option<PathBuf>,
    /// STL or 3MF, also resolved relative to --project.
    #[arg(long)]
    model: Option<PathBuf>,
    /// Append-only attempt label: lowercase letters, numbers, underscore and dash.
    #[arg(long)]
    label: Option<String>,
    /// Prusa is single material; QIDI supports painted and multi material jobs.
    #[arg(long, value_parser = ["prusa", "qidi"])]
    route: Option<String>,
    /// PrusaSlicer INI under profiles/qidi-q2/ or an absolute path. Default prusa/q2-0.4-pla.ini.
    #[arg(long)]
    config: Option<String>,
    /// QIDI process profile JSON; required with --route qidi.
    #[arg(long)]
    process: Option<String>,
    /// Required for --route qidi. Separate filament profiles by semicolons in extruder order.
    #[arg(long)]
    filaments: Option<String>,
    /// QIDI machine profile; required for multiple filaments.
    #[arg(long)]
    machine: Option<String>,
    /// QIDI 1-based filament ID per input file.
    #[arg(long = "filament-ids")]
    filament_ids: Option<String>,
    /// Keep each 3MF object's saved position; needed for modelled supports and aligned parts.
    #[arg(long = "preserve-assembly")]
    preserve_assembly: bool,
    /// Record the user's instruction when explicitly discarding painted 3MF data.
    #[arg(long = "override-instruction")]
    override_instruction: Option<String>,
    /// Also hash the QIDI AppImage named in SHA256SUMS.
    #[arg(long = "verify-asset")]
    verify_asset: bool,
    /// Directory holding the two slice kernels and Rust mesh probe.
    #[arg(long = "kernel-dir")]
    kernel_dir: Option<PathBuf>,
    /// Legacy document validator path, recorded for audit; Rust validates the bundle.
    #[arg(long = "validate-doc")]
    validate_doc: Option<PathBuf>,
    /// Run native normalization and gate checks without slicing.
    #[arg(long = "self-test")]
    self_test: bool,
    /// Artwork job only. Record a recipe file with the attempt.
    #[arg(long)]
    recipe: Option<PathBuf>,
    /// Artwork job only. Check deposited material against spatial expectations.
    #[arg(long)]
    expectations: Option<PathBuf>,
    /// Artwork job only. Increase the analysis budget for large toolpaths.
    #[arg(long = "toolpath-budget", default_value = "standard", value_parser = ["standard", "large"])]
    toolpath_budget: String,
    /// Artwork job only. Single-filament colour.
    #[arg(long, default_value = "white", value_parser = ["white", "pink", "purple", "black", "glow"])]
    filament: String,
    /// Artwork job only. Use the saved colour assignments.
    #[arg(long = "use-colours")]
    use_colours: bool,
}

#[derive(clap::Args)]
struct RepairArgs {
    job: PathBuf,
    #[arg(
        long = "dilation-mm",
        conflicts_with = "recipe",
        allow_hyphen_values = true
    )]
    dilation_mm: Option<f64>,
    #[arg(long, conflicts_with = "dilation_mm")]
    recipe: Option<PathBuf>,
    #[arg(long = "pitch-mm", default_value_t = 0.25, allow_hyphen_values = true)]
    pitch_mm: f64,
    #[arg(long = "smooth-mm", allow_hyphen_values = true)]
    smooth_mm: Option<f64>,
    #[arg(long = "closing-steps", default_value_t = 0)]
    closing_steps: i32,
    #[arg(long, default_value = "surface")]
    interior: String,
    #[arg(long = "offset-mm", allow_hyphen_values = true)]
    offset_mm: Option<f64>,
    #[arg(long = "fit-height")]
    fit_height: bool,
    #[arg(long = "fill-enclosed")]
    fill_enclosed: bool,
    #[arg(long, default_value = "preserve")]
    components: String,
    #[arg(long = "floor-mm", allow_hyphen_values = true)]
    floor_mm: Option<f64>,
    #[arg(long = "rescale-input")]
    rescale_input: bool,
    #[arg(long = "remesh-mm", allow_hyphen_values = true)]
    remesh_mm: Option<f64>,
}

#[derive(clap::Args)]
struct SmoothArgs {
    job: PathBuf,
    #[arg(
        long = "box",
        required = true,
        num_args = 6,
        allow_hyphen_values = true
    )]
    bounds: Vec<f64>,
    #[arg(long, default_value_t = 10)]
    iterations: i32,
    #[arg(
        long = "max-move-mm",
        default_value_t = 0.5,
        allow_hyphen_values = true
    )]
    max_move_mm: f64,
    #[arg(
        long = "bed-band-mm",
        default_value_t = 0.5,
        allow_hyphen_values = true
    )]
    bed_band_mm: f64,
}

#[derive(clap::Args)]
struct ImportArgs {
    #[arg(long)]
    job: PathBuf,
    #[arg(long, conflicts_with = "from_generation")]
    mesh: Option<PathBuf>,
    #[arg(long, conflicts_with = "mesh")]
    from_generation: Option<PathBuf>,
    #[arg(long)]
    colour_source: Option<PathBuf>,
    #[arg(long)]
    recipe: Option<PathBuf>,
    #[arg(long = "height-mm", allow_hyphen_values = true)]
    height_mm: f64,
    #[arg(long, default_value = "white:#F5F5F2")]
    palette: String,
    #[arg(long)]
    front: Option<PathBuf>,
    #[arg(long)]
    back: Option<PathBuf>,
    #[arg(long)]
    left: Option<PathBuf>,
    #[arg(long)]
    right: Option<PathBuf>,
}

#[derive(clap::Args)]
struct StatusArgs {
    job: PathBuf,
    #[arg(long)]
    history: bool,
    #[arg(long, default_value_t = 20, allow_hyphen_values = true)]
    limit: i64,
}

#[derive(clap::Args)]
struct SelectArgs {
    job: PathBuf,
    #[arg(long)]
    attempt: String,
}

#[derive(clap::Args)]
struct AcceptArgs {
    job: PathBuf,
    #[arg(long, required = true)]
    decision: PathBuf,
}

#[derive(clap::Args)]
struct PackageArgs {
    job: PathBuf,
    #[arg(long)]
    output: PathBuf,
    #[arg(long = "asset-permissions")]
    asset_permissions: Option<PathBuf>,
}

#[derive(clap::Args)]
struct ReviewArgs {
    job: PathBuf,
    #[arg(long = "compare-to")]
    compare_to: Option<String>,
}

#[derive(clap::Args)]
struct ViewerArgs {
    #[arg(long)]
    spec: PathBuf,
    #[arg(long)]
    output: PathBuf,
}

#[derive(clap::Args)]
struct ProjectViewArgs {
    project: PathBuf,
    /// One or more concept images; inputs/ or refs/ is discovered on the first build.
    #[arg(long = "concept")]
    concepts: Vec<PathBuf>,
    /// The edited design GLB or STL. Saved for later refreshes.
    #[arg(long)]
    design: Option<PathBuf>,
    /// Directory containing simulation.json and print.mesh.
    #[arg(long)]
    simulation: Option<PathBuf>,
    /// Optional Blender stills shown below the interactive design.
    #[arg(long = "render")]
    renders: Vec<PathBuf>,
    /// Refresh this command's managed page after an input changes.
    #[arg(long)]
    force: bool,
}

#[derive(clap::Args)]
struct ColourArgs {
    #[command(subcommand)]
    action: ColourAction,
}

#[derive(Subcommand)]
enum ColourAction {
    Plan {
        gcode: PathBuf,
        #[arg(long)]
        first: String,
        #[arg(long)]
        second: String,
        #[arg(long = "change-z", allow_hyphen_values = true)]
        change_z: f64,
        #[arg(long)]
        output: PathBuf,
    },
    Check {
        gcode: PathBuf,
        plan: PathBuf,
        #[arg(long)]
        output: Option<PathBuf>,
    },
}

#[derive(clap::Args)]
struct CapabilityArgs {
    #[command(subcommand)]
    action: CapabilityAction,
}

#[derive(Subcommand)]
enum CapabilityAction {
    Init {
        #[arg(long)]
        output: PathBuf,
        #[arg(long)]
        printer: String,
        #[arg(long, allow_hyphen_values = true)]
        nozzle: f64,
        #[arg(long)]
        material: String,
        #[arg(long)]
        plate: String,
        #[arg(long)]
        process: PathBuf,
    },
    Inspect {
        profile: PathBuf,
    },
    Assess {
        profile: PathBuf,
        requirements: PathBuf,
        #[arg(long)]
        output: Option<PathBuf>,
    },
}

#[derive(clap::Args)]
struct CostArgs {
    /// Candidate QIDI result.json files.
    #[arg(required = true, num_args = 1..)]
    results: Vec<PathBuf>,
    /// Baseline QIDI result.json files.
    #[arg(long, num_args = 1..)]
    baseline: Vec<PathBuf>,
    #[arg(long)]
    price_per_kg: Option<f64>,
    #[arg(long)]
    currency: Option<String>,
    #[arg(long)]
    machine_hourly: Option<f64>,
    #[arg(long)]
    labor_hourly: Option<f64>,
    #[arg(long)]
    assembly_minutes: Option<f64>,
    #[arg(long)]
    baseline_assembly_minutes: Option<f64>,
    #[arg(long)]
    output: Option<PathBuf>,
}

fn recovery_bin() -> String {
    let name = if cfg!(windows) { "3dp.cmd" } else { "3dp" };
    if let Ok(root) = repository::root() {
        return root.join(name).display().to_string();
    }
    std::env::current_exe()
        .map(|path| path.display().to_string())
        .unwrap_or_else(|_| name.to_owned())
}

fn command_arguments(command: &clap::Command) -> Vec<Value> {
    let mut arguments: Vec<Value> = command
        .get_arguments()
        .filter(|arg| arg.get_id().as_str() != "help")
        .map(|arg| {
            let mut flags = Vec::new();
            if let Some(short) = arg.get_short() {
                flags.push(format!("-{short}"));
            }
            if let Some(long) = arg.get_long() {
                flags.push(format!("--{long}"));
            }
            let choices: Vec<_> = arg
                .get_possible_values()
                .iter()
                .map(|value| value.get_name().to_owned())
                .collect();
            let defaults: Vec<_> = arg
                .get_default_values()
                .iter()
                .map(|value| value.to_string_lossy().into_owned())
                .collect();
            json!({"name":arg.get_id().as_str(),"flags":flags,"required":arg.is_required_set(),
                "choices":if choices.is_empty() {None} else {Some(choices)},
                "nargs":arg.get_num_args().map(|value|value.to_string()),
                "default":defaults.first(),
                "help":arg.get_help().map(ToString::to_string)})
        })
        .collect();
    let actions: Vec<_> = command
        .get_subcommands()
        .filter(|action| action.get_name() != "help")
        .map(|action| action.get_name().to_owned())
        .collect();
    if !actions.is_empty() {
        arguments.push(json!({"name":"ACTION","flags":[],"required":command.is_subcommand_required_set(),
            "choices":actions,"nargs":"1","default":null,"help":"Subcommand"}));
    }
    if !arguments.iter().any(|arg| {
        arg["flags"]
            .as_array()
            .is_some_and(|flags| flags.contains(&json!("--json")))
    }) {
        arguments.push(json!({"name":"json","flags":["--json"],"required":false,
            "choices":null,"nargs":"0","default":null,"help":"JSON output; accepted in any position"}));
    }
    arguments
}

fn capabilities_payload(compact: bool, workflow: Option<&str>, available: bool) -> Map<String, Value> {
    let commands = discovery::commands(workflow);
    let names: Vec<_> = commands.iter().map(|command| command.get_name()).collect();
    let mut payload = json!({
        "commands":names,"result_schema":"3dp/1",
        "workflows":discovery::workflow_names().collect::<Vec<_>>(),
        "help":["help","VERB","[ACTION]"],
        "slicing":{"supported":["prusa","qidi"],"on_hold":["fslicer"]},
        "exit_codes":{"0":"operation succeeded; inspect checks_passed separately",
            "1":"gate failed","2":"invalid input","3":"environment unavailable",
            "4":"engine failed","5":"conflict or changed artifact","130":"interrupted"},
        "limits":["Only listed Rust commands are available in this build",
            "Physical printing requires a separate explicit --yes gate"]
    }).as_object().unwrap().clone();
    if available {
        payload.insert("availability".into(), discovery::availability());
    }
    if !compact && (!available || workflow.is_some()) {
        let arguments: Map<String, Value> = commands.iter().map(|command| {
            (command.get_name().to_owned(), Value::Array(command_arguments(command)))
        }).collect();
        payload.insert("arguments".into(), Value::Object(arguments));
    }
    if compact || workflow.is_some() || available {
        discovery::describe(&mut payload, &commands, workflow);
        return payload;
    }
    let doctor_contract = repository::root().ok().map(|root| {
        let mut inventory = doctor::inventory(&root);
        inventory["fix"] = doctor_fix::capabilities(&root);
        inventory
    });
    payload.extend(json!({
        "native_model":threedp_rs::modeller::cli::contract(),
        "native_plate":threedp_rs::native_plate::io::contract(),
        "native_slice":{"status":"on_hold","route":"fslicer","command":"slice-native","reader":"native-package",
            "policy_schema":"3dp/native-slice-policy/1","package_schema":"3dp/native-route-package/1",
            "package_schemas":["3dp/native-route-package/1","3dp/native-route-package/2"],
            "plate":{"planner":"plate-plan","flag":"--plate-owner","plan_schema":"3dp/native-plate/1",
                "publication":"Named original instance workspace; every target and source remains independently bound",
                "reader_limits":"Independent --limits and --resources ceilings; bounded defaults, never package authority"},
            "physics":{"command":"simulate native-plate","report_schema":"3dp/native-plate-physics/1",
                "output":"new local directory with atomic complete/ child or failure.json; no selection or print authorization"},
            "layouts":["engineered","artwork","model"],"external_slicer":false,"printer_dispatch":false,
            "scope":"Native composition and exact-source replay; inspect gates before any selection. Separate explicit per-print authorization remains required."},
        "native_optimization":{"command":"optimize-native","policy_schema":threedp_rs::optimization::cli::POLICY_SCHEMA,
            "report_schema":"3dp/native-optimization-run/1","worker":"packaged sibling fslicer-worker; exact SHA bound",
            "selection":false,"printer_dispatch":false,"bounded_runtime_platform":"linux"},
        "native_capture":{"command":"capture prepare-native","policy_schema":capture::native_cli::POLICY_SCHEMA,
            "record_schema":"3dp/capture-input/1","local_only":true,"remote_archived":false,"selection":false,"printer_dispatch":false},
        "job_schema":"3dp/job/1","units":"mm","up":"Z","front":"-Y",
        "doctor":doctor_contract})
    .as_object()
    .unwrap()
    .clone());
    payload
}

fn help_payload(path: &[String], bin: &str) -> Result<Map<String, Value>, (Vec<String>, String)> {
    // Assess accepts a positional kind rather than a Clap subcommand.
    if let [verb, kind] = path
        && verb == "assess" && matches!(kind.as_str(), "slice" | "cad" | "support")
    {
        let mut payload = help_payload(&path[..1], bin)?;
        payload["help"]["invocation"] = json!([bin,verb,kind]);
        payload["help"]["examples"] = json!(discovery::examples(verb).iter()
            .filter(|example| example.split_whitespace().nth(1) == Some(kind.as_str())).collect::<Vec<_>>());
        return Ok(payload);
    }
    let commands = discovery::commands(None);
    let names: Vec<String> = commands
        .iter()
        .map(|command| command.get_name().to_owned())
        .collect();
    let mut payload = json!({
        "contract":{"stdout":"exactly one 3dp/1 JSON object, always",
            "stderr":"diagnostics only; never JSON",
            "json_flag":"--json is accepted in any position and changes nothing"},
        "first_actions":[{"argv":[bin,"capabilities","--compact"],"effect":"List the command and workflow index."}]
    });
    if let Some((verb, rest)) = path.split_first() {
        let mut command = commands.iter().find(|command| command.get_name() == verb)
            .ok_or_else(|| (names, verb.clone()))?;
        for action in rest {
            command = command.find_subcommand(action).filter(|_| action != "help").ok_or_else(|| {
                let choices = command.get_subcommands()
                    .filter(|sub| sub.get_name() != "help")
                    .map(|sub| sub.get_name().to_owned()).collect();
                (choices, action.clone())
            })?;
        }
        let name = path.join(" ");
        let usage = command.clone().render_usage().to_string();
        let invocation: Vec<_> = std::iter::once(bin).chain(path.iter().map(String::as_str)).collect();
        payload["help"] = json!({"verb":name,
            "usage":usage.trim_start_matches("Usage: ").replacen("threedp-rs",bin,1),
            "summary":command.get_about().map(ToString::to_string),
            "description":command.get_long_about().map(ToString::to_string),
            "arguments":command_arguments(command),"invocation":invocation,
            "examples":discovery::examples(&name)});
        if name == "model" {
            payload["model_contract"] = threedp_rs::modeller::cli::contract();
        }
        if let Some(action) = name.strip_prefix("model ") {
            let model = threedp_rs::modeller::cli::contract();
            let request = match action {
                "observe" | "pick" | "check" => model["requests"][format!("{action}_example")].clone(),
                "export" => model["export_requests"]["example"].clone(),
                "feature" => model["selection_requests"]["feature_example"].clone(),
                _ => Value::Null,
            };
            if !request.is_null() {
                payload["help"]["request_example"] = request;
            }
            if action == "repair" {
                payload["help"]["repair"] = model["repair"].clone();
            }
            if action == "pick" {
                payload["help"]["start"] = json!("Use views[].pick_template from model observe --output and set pixel to [x,y] on the original unscaled PNG.");
            }
        }
        if name == "model prepare" {
            payload["prepare_contract"] = threedp_rs::modeller::prepare::contract();
        }
        if name == "plate-plan" {
            payload["plate_contract"] = threedp_rs::native_plate::io::contract();
        }
        if name == "optimize-native" {
            payload["policy_contract"] = threedp_rs::optimization::cli::policy_contract();
        }
        if name == "capture" {
            payload["native_prepare"] = capture::native_cli::contract();
        }
        if name == "reference" {
            payload["reference_contract"] = reference::contract();
        }
    } else {
        payload["usage"] = json!(format!("{bin} <COMMAND> [arguments]"));
        payload["verbs"] = Value::Array(
            commands
                .iter()
                .map(|command| {
                    json!({"verb":command.get_name(),
                        "summary":command.get_about().map(ToString::to_string)})
                })
                .collect(),
        );
        payload["help_for_one_verb"] = json!([bin, "help", "VERB"]);
    }
    Ok(payload.as_object().unwrap().clone())
}

struct CliContext<'a> {
    argv: &'a [String],
    bin: &'a str,
    epoch: Option<&'a str>,
}

fn make_envelope(
    command: Option<&str>,
    payload: Map<String, Value>,
    code: i32,
    error: Option<ErrorObject>,
    warnings: Vec<Warning>,
    context: &CliContext<'_>,
) -> Value {
    envelope(EnvelopeInput {
        command,
        payload,
        exit_code: code,
        error,
        warnings,
        recovery: match code {
            2 => discovery::recovery(context.bin, context.argv),
            3 => vec![RecoveryAction {
                argv: vec![context.bin.into(), "capabilities".into(), "--available".into()],
                effect: "Check the machine profile and local executables without running them.".into(),
            }],
            _ => Vec::new(),
        },
        argv: context.argv,
        recovery_bin: context.bin,
        source_date_epoch: context.epoch,
    })
    .expect("the CLI must only construct valid envelopes")
}

fn refusal(
    command: Option<&str>,
    code: i32,
    error_code: &str,
    message: String,
    context: &CliContext<'_>,
) -> ! {
    let body = make_envelope(
        command,
        Map::new(),
        code,
        Some(ErrorObject {
            code: error_code.to_owned(),
            message,
            field: None,
            hint: Some(if let Some(verb) = command {
                format!("Run {} help {verb} for accepted inputs.", context.bin)
            } else {
                "Use recovery[0].argv to see accepted arguments for this command.".to_owned()
            }),
        }),
        Vec::new(),
        context,
    );
    println!("{body}");
    std::process::exit(code);
}

fn domain_refusal(
    command: &str,
    code: i32,
    error_code: &str,
    message: String,
    context: &CliContext<'_>,
) -> ! {
    domain_refusal_hinted(command, code, error_code, message, None, context)
}

fn attempt_refusal(
    command: &str,
    attempt_directory: Value,
    code: i32,
    error: ErrorObject,
    context: &CliContext<'_>,
) -> ! {
    let mut payload = Map::new();
    payload.insert("attempt_directory".to_owned(), attempt_directory);
    let body = make_envelope(
        Some(command),
        payload,
        code,
        Some(error),
        Vec::new(),
        context,
    );
    println!("{body}");
    std::process::exit(code);
}

fn domain_refusal_hinted(
    command: &str,
    code: i32,
    error_code: &str,
    message: String,
    hint: Option<String>,
    context: &CliContext<'_>,
) -> ! {
    let body = make_envelope(
        Some(command),
        Map::new(),
        code,
        Some(ErrorObject {
            code: error_code.to_owned(),
            message,
            field: None,
            hint,
        }),
        Vec::new(),
        context,
    );
    println!("{body}");
    std::process::exit(code);
}

fn capability_refusal(error: CapabilityFailure, context: &CliContext<'_>) -> ! {
    domain_refusal(
        "capability",
        error.exit_code,
        error.code,
        error.message,
        context,
    )
}

fn job_refusal(command: &str, error: JobFailure, context: &CliContext<'_>) -> ! {
    domain_refusal(command, error.exit_code, error.code, error.message, context)
}

fn attempt_io_refusal(command: &str, error: std::io::Error, context: &CliContext<'_>) -> ! {
    let busy = error.kind() == std::io::ErrorKind::WouldBlock;
    domain_refusal(
        command,
        if busy { 5 } else { 2 },
        if busy { "job_busy" } else { "os_error" },
        error.to_string(),
        context,
    )
}

fn manufacturing_result(
    command: &str,
    result: Value,
    code: i32,
    output: Option<PathBuf>,
    context: &CliContext<'_>,
) {
    let mut public = result;
    if let Some(path) = output {
        if let Err(error) = write_json(&path, &public) {
            let exists = error.kind() == std::io::ErrorKind::AlreadyExists;
            let message = if exists {
                format!("[Errno 17] File exists: '{}'", path.display())
            } else {
                error.to_string()
            };
            domain_refusal_hinted(
                command,
                2,
                if exists { "already_exists" } else { "os_error" },
                message,
                if exists {
                    Some(format!(
                        "{} exists already and 3dp never overwrites evidence; choose a fresh path.",
                        path.display()
                    ))
                } else {
                    None
                },
                context,
            );
        }
        let saved = artifact(&path).unwrap_or_else(|error| {
            domain_refusal(command, 4, "missing_artifact", error.to_string(), context)
        });
        public = serde_json::json!({"report":saved,"result":public});
    }
    if public.get("schema").is_some() {
        public = serde_json::json!({"document":public});
    }
    let body = envelope(EnvelopeInput {
        command: Some(command),
        payload: public.as_object().unwrap().clone(),
        exit_code: code,
        error: if code == 0 {
            None
        } else {
            Some(ErrorObject {
                code: "manufacturing_incomplete".to_owned(),
                message: "One or more checks failed, are stale or remain unmeasured.".to_owned(),
                field: None,
                hint: None,
            })
        },
        warnings: Vec::new(),
        recovery: if code == 0 {
            Vec::new()
        } else {
            vec![RecoveryAction {
                argv: vec![
                    context.bin.to_owned(),
                    "help".to_owned(),
                    command.to_owned(),
                ],
                effect: "Read the evidence requirements; correct the reported checks.".to_owned(),
            }]
        },
        argv: context.argv,
        recovery_bin: context.bin,
        source_date_epoch: context.epoch,
    })
    .expect("manufacturing commands only construct valid envelopes");
    println!("{body}");
    std::process::exit(code);
}

fn request_geometry_command(
    verb: &str,
    args: PatchArgs,
    operation: fn(
        &Value,
        f64,
        &std::path::Path,
        &str,
        &std::path::Path,
    ) -> Result<Value, geometry::GeometryFailure>,
    context: &CliContext<'_>,
) {
    let (root, spec) =
        jobs::load(&args.job).unwrap_or_else(|error| job_refusal(verb, error, context));
    let _lock =
        JobLock::acquire(&root).unwrap_or_else(|error| attempt_io_refusal(verb, error, context));
    let current = jobs::current(&root).unwrap_or_else(|error| job_refusal(verb, error, context));
    let height = spec["height_mm"].as_f64().unwrap_or_else(|| {
        domain_refusal(
            verb,
            2,
            "invalid_job",
            "Job height_mm is invalid.".to_owned(),
            context,
        )
    });
    let attempt = Attempt::begin(&root, verb, json!({"version":false,"request":args.request}))
        .unwrap_or_else(|error| attempt_io_refusal(verb, error, context));
    let attempt_directory = attempt.path.clone();
    let attempt_id = attempt_directory
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let mut operation_failure = None;
    let result = attempt.run(|directory, record| {
        record["selected_candidate"] = json!({"id":current["id"],"mesh":current["mesh"]});
        let candidate = operation(&current, height, directory, &attempt_id, &args.request)
            .map_err(|error| {
                let failure = AttemptFailure::new(error.code, &error.message);
                operation_failure = Some(error);
                failure
            })?;
        record["candidate"] = candidate.clone();
        record["ok"] = json!(candidate["checks_passed"] == true);
        Ok(candidate)
    });
    let candidate = match result {
        Ok(candidate) => candidate,
        Err(error) => {
            let (code, error_code, message) = operation_failure.map_or_else(
                || (2, error.code, error.message),
                |failure| (failure.exit_code, failure.code.to_owned(), failure.message),
            );
            attempt_refusal(
                verb,
                json_path(&attempt_directory),
                code,
                ErrorObject {
                    code: error_code,
                    message,
                    field: None,
                    hint: None,
                },
                context,
            )
        }
    };
    let code = i32::from(candidate["checks_passed"] != true);
    let mut payload = Map::new();
    payload.insert("job".to_owned(), json_path(&root));
    payload.insert("attempt".to_owned(), json!(attempt_id));
    payload.insert("candidate".to_owned(), status::compact(&candidate));
    let body = make_envelope(Some(verb), payload, code,
        (code != 0).then(|| ErrorObject {
            code:"gate_failed".to_owned(),
            message:"The operation ran and its evidence did not meet the gate; this envelope carries the checks that failed.".to_owned(),
            field:None,
            hint:Some("Read the checks in this envelope; 3dp status JOB --history lists the attempt directory holding the full evidence.".to_owned()),
        }), Vec::new(), context);
    println!("{body}");
    std::process::exit(code);
}

fn patch_command(args: PatchArgs, context: &CliContext<'_>) {
    request_geometry_command("patch", args, geometry::patch, context)
}

fn text_command(args: PatchArgs, context: &CliContext<'_>) {
    request_geometry_command("text", args, geometry::text_relief, context)
}

fn colours_command(args: ColoursArgs, context: &CliContext<'_>) {
    let (root, spec) = jobs::load(&args.job).unwrap_or_else(|e| job_refusal("colours", e, context));
    let _lock =
        JobLock::acquire(&root).unwrap_or_else(|e| attempt_io_refusal("colours", e, context));
    let history = jobs::records(&root).unwrap_or_else(|e| job_refusal("colours", e, context));
    let current = jobs::current(&root).unwrap_or_else(|e| job_refusal("colours", e, context));
    let previous = status::latest_colours(&history, &current)
        .unwrap_or_else(|e| domain_refusal("colours", e.exit_code, e.code, e.message, context));
    let bounds = args
        .box_bounds
        .as_ref()
        .map(|v| <[f64; 6]>::try_from(v.as_slice()).expect("clap accepts six bounds"));
    let options = geometry::ColoursOptions {
        reclassify: args.reclassify,
        source_variant: args.source_variant.clone(),
        colour_source: args.colour_source.clone(),
        source_map: args.source_map.clone(),
        palette: args.palette.clone(),
        base_colour: args.base_colour.clone(),
        assign: args.assign.clone(),
        to: args.to.clone(),
        bounds,
        from_colour: args.from_colour.clone(),
        clear_edits: args.clear_edits,
    };
    let parameters = json!({"version":false,"reclassify":args.reclassify,"source_variant":args.source_variant,"colour_source":args.colour_source.as_ref().map(|p|p.display().to_string()),"source_map":args.source_map.as_ref().map(|p|p.display().to_string()),"palette":args.palette,"base_colour":args.base_colour,"assign":args.assign,"to":args.to,"box":args.box_bounds,"from_colour":args.from_colour,"clear_edits":args.clear_edits});
    let attempt = Attempt::begin(&root, "colours", parameters)
        .unwrap_or_else(|e| attempt_io_refusal("colours", e, context));
    let directory = attempt.path.clone();
    let id = directory
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let mut operation_failure = None;
    let result = attempt.run(|directory, record| {
        record["selected_candidate"] = json!({"id":current["id"],"mesh":current["mesh"]});
        let colours = geometry::colours(&spec, &current, previous.as_ref(), directory, &options)
            .map_err(|e| {
                let failure = AttemptFailure::new(e.code, &e.message);
                operation_failure = Some(e);
                failure
            })?;
        record["colours"] = colours.clone();
        record["ok"] = json!(true);
        Ok(colours)
    });
    let value = match result {
        Ok(value) => value,
        Err(error) => {
            let (code, error_code, message) = operation_failure.map_or_else(
                || (2, error.code, error.message),
                |e| (e.exit_code, e.code.to_owned(), e.message),
            );
            attempt_refusal(
                "colours",
                json!(directory),
                code,
                ErrorObject {
                    code: error_code,
                    message,
                    field: None,
                    hint: None,
                },
                context,
            )
        }
    };
    let body = make_envelope(
        Some("colours"),
        json!({"job":root,"attempt":id,"colours":value})
            .as_object()
            .unwrap()
            .clone(),
        0,
        None,
        Vec::new(),
        context,
    );
    println!("{body}");
}

fn regions_command(args: RegionsArgs, context: &CliContext<'_>) {
    let (root, spec) = jobs::load(&args.job).unwrap_or_else(|e| job_refusal("regions", e, context));
    let _lock =
        JobLock::acquire(&root).unwrap_or_else(|e| attempt_io_refusal("regions", e, context));
    let history = jobs::records(&root).unwrap_or_else(|e| job_refusal("regions", e, context));
    let current = jobs::current(&root).unwrap_or_else(|e| job_refusal("regions", e, context));
    let previous = if let Some(id) = &args.from_attempt {
        history
            .iter()
            .find(|r| r["attempt"] == *id)
            .and_then(|r| r.get("colours"))
            .cloned()
    } else {
        status::latest_colours(&history, &current)
            .unwrap_or_else(|e| domain_refusal("regions", e.exit_code, e.code, e.message, context))
    };
    let previous = previous.unwrap_or_else(|| {
        domain_refusal(
            "regions",
            2,
            "missing_colours",
            "Run colours first or select an explicit historical --from-attempt.".to_owned(),
            context,
        )
    });
    let parameters = json!({"version":false,"operations":args.operations.display().to_string(),"from_attempt":args.from_attempt});
    let attempt = Attempt::begin(&root, "regions", parameters)
        .unwrap_or_else(|e| attempt_io_refusal("regions", e, context));
    let directory = attempt.path.clone();
    let id = directory
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let mut operation_failure = None;
    let result = attempt.run(|directory, record| {
        record["selected_candidate"] = json!({"id":current["id"],"mesh":current["mesh"]});
        let colours = geometry::edit_regions(
            &spec,
            &current,
            &previous,
            directory,
            &args.operations,
            args.from_attempt.is_some(),
        )
        .map_err(|e| {
            let failure = AttemptFailure::new(e.code, &e.message);
            operation_failure = Some(e);
            failure
        })?;
        record["colours"] = colours.clone();
        record["ok"] = json!(true);
        Ok(colours)
    });
    let value = match result {
        Ok(v) => v,
        Err(e) => {
            let (code, error_code, message) = operation_failure.map_or_else(
                || (2, e.code, e.message),
                |v| (v.exit_code, v.code.to_owned(), v.message),
            );
            attempt_refusal(
                "regions",
                json!(directory),
                code,
                ErrorObject {
                    code: error_code,
                    message,
                    field: None,
                    hint: None,
                },
                context,
            )
        }
    };
    let body = make_envelope(
        Some("regions"),
        json!({"job":root,"attempt":id,"colours":value})
            .as_object()
            .unwrap()
            .clone(),
        0,
        None,
        Vec::new(),
        context,
    );
    println!("{body}");
}

fn select_region_command(args: SelectRegionArgs, context: &CliContext<'_>) {
    let (root, _) =
        jobs::load(&args.job).unwrap_or_else(|error| job_refusal("select-region", error, context));
    let _lock = JobLock::acquire(&root)
        .unwrap_or_else(|error| attempt_io_refusal("select-region", error, context));
    let current =
        jobs::current(&root).unwrap_or_else(|error| job_refusal("select-region", error, context));
    let attempt = Attempt::begin(
        &root,
        "select-region",
        json!({"version":false,"request":args.request}),
    )
    .unwrap_or_else(|error| attempt_io_refusal("select-region", error, context));
    let attempt_directory = attempt.path.clone();
    let attempt_id = attempt_directory
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let mut operation_failure = None;
    let result = attempt.run(|directory, record| {
        record["selected_candidate"] = json!({"id":current["id"],"mesh":current["mesh"]});
        let selection =
            geometry::select_region(&current, directory, &args.request).map_err(|error| {
                let failure = AttemptFailure::new(error.code, &error.message);
                operation_failure = Some(error);
                failure
            })?;
        record["selection"] = selection.clone();
        record["ok"] = json!(true);
        Ok(selection)
    });
    let selection = match result {
        Ok(selection) => selection,
        Err(error) => {
            let (code, error_code, message) = operation_failure.map_or_else(
                || (2, error.code, error.message),
                |failure| (failure.exit_code, failure.code.to_owned(), failure.message),
            );
            attempt_refusal(
                "select-region",
                json_path(&attempt_directory),
                code,
                ErrorObject {
                    code: error_code,
                    message,
                    field: None,
                    hint: None,
                },
                context,
            )
        }
    };
    let mut payload = Map::new();
    payload.insert("job".to_owned(), json_path(&root));
    payload.insert("attempt".to_owned(), json!(attempt_id));
    payload.insert("selection".to_owned(), selection);
    let body = make_envelope(Some("select-region"), payload, 0, None, Vec::new(), context);
    println!("{body}");
}

fn doc_command(args: DocArgs, context: &CliContext<'_>) {
    let Some(action) = args.action else {
        domain_refusal_hinted(
            "doc",
            2,
            "missing_subcommand",
            "Give one of: validate, example, parse-gcode, self-test.".to_owned(),
            Some(format!(
                "Run {} doc --help for the implemented actions.",
                context.bin
            )),
            context,
        );
    };
    match action {
        DocAction::SelfTest => {
            let result = doc_selftest::run();
            let failed = result["failed"].as_array().unwrap();
            let code = i32::from(!failed.is_empty());
            let payload = json!({"self_test":result});
            let body = make_envelope(
                Some("doc self-test"),
                payload.as_object().unwrap().clone(),
                code,
                (code != 0).then(|| ErrorObject {
                    code: "self_test_failed".to_owned(),
                    message: format!(
                        "{} of {} contract checks failed.",
                        failed.len(),
                        result["checks"]
                    ),
                    field: None,
                    hint: Some("Each entry of self_test.failed names the check.".to_owned()),
                }),
                Vec::new(),
                context,
            );
            println!("{body}");
            std::process::exit(code);
        }
        DocAction::Example { schema } => {
            let (document, example) = docs_examples::example(&schema).unwrap_or_else(|| {
                let body = make_envelope(
                    Some("doc example"),
                    Map::new(),
                    2,
                    Some(ErrorObject {
                        code: "unknown_schema".to_owned(),
                        message: format!(
                            "{schema:?} is not a 3dp document schema; expected one of: {}",
                            docs_examples::SCHEMAS.join(", ")
                        ),
                        field: Some("schema".to_owned()),
                        hint: Some(
                            "The short form works too: `3dp doc example brief` is `3dp/brief/1`."
                                .to_owned(),
                        ),
                    }),
                    Vec::new(),
                    context,
                );
                println!("{body}");
                std::process::exit(2);
            });
            let payload = json!({"document":document,"example":example});
            let body = make_envelope(
                Some("doc example"),
                payload.as_object().unwrap().clone(),
                0,
                None,
                Vec::new(),
                context,
            );
            println!("{body}");
        }
        DocAction::Validate {
            document,
            require_artifacts,
            strict,
        } => {
            let is_log = document
                .extension()
                .and_then(|s| s.to_str())
                .is_some_and(|s| s.eq_ignore_ascii_case("jsonl"));
            let schema = docs_input::read_one(&document)
                .ok()
                .map(|(_, data)| data)
                .and_then(|data| data["schema"].as_str().map(str::to_owned));
            let validated = match if is_log {
                Some("3dp/iteration/1")
            } else {
                schema.as_deref()
            } {
                Some("3dp/brief/1") => {
                    docs_brief::validate(&document, require_artifacts).map(|item| {
                        (
                            "3dp/brief/1",
                            item.source,
                            item.gates,
                            item.unresolved,
                            1,
                            None,
                        )
                    })
                }
                Some("3dp/measurement/1" | "3dp/calibration/1" | "3dp/iteration/1") => {
                    docs_other::validate(&document, require_artifacts).map(|item| {
                        (
                            item.schema,
                            item.source,
                            item.gates,
                            item.unresolved,
                            item.records,
                            item.summary,
                        )
                    })
                }
                Some("3dp/slice-bundle/1") => docs_slice::validate(&document, require_artifacts)
                    .map(|item| {
                        (
                            "3dp/slice-bundle/1",
                            item.source,
                            item.gates,
                            item.unresolved,
                            1,
                            None,
                        )
                    }),
                Some("3dp/machine-command/1") => {
                    docs_machine::validate(&document, require_artifacts).map(|item| {
                        (
                            "3dp/machine-command/1",
                            item.source,
                            item.gates,
                            item.unresolved,
                            1,
                            None,
                        )
                    })
                }
                Some("3dp/print-authorisation/1") => {
                    docs_authorisation::validate(&document, require_artifacts).map(|item| {
                        (
                            "3dp/print-authorisation/1",
                            item.source,
                            item.gates,
                            item.unresolved,
                            1,
                            None,
                        )
                    })
                }
                _ => docs_cad::validate(&document, require_artifacts).map(|item| {
                    (
                        "3dp/cad-part/1",
                        item.source,
                        item.gates,
                        item.unresolved,
                        1,
                        None,
                    )
                }),
            }
            .unwrap_or_else(|error| {
                let body = make_envelope(
                    Some("doc validate"),
                    Map::new(),
                    error.exit_code,
                    Some(ErrorObject {
                        code: error.code,
                        message: error.message,
                        field: Some(error.field),
                        hint: Some(
                            "Fix the named document field and re-run validation.".to_owned(),
                        ),
                    }),
                    Vec::new(),
                    context,
                );
                println!("{body}");
                std::process::exit(error.exit_code);
            });
            let unmet: Vec<_> = validated
                .2
                .iter()
                .filter(|gate| gate["ok"] != true)
                .map(|gate| gate["id"].clone())
                .collect();
            let code = i32::from(strict && !unmet.is_empty());
            let mut payload = json!({"document":validated.0,"source":validated.1,
                "records":validated.4,"gates":validated.2,"gates_unmet":unmet,
                "artifacts_unresolved":validated.3});
            if let Some(summary) = validated.5 {
                payload["summary"] = summary;
            }
            let body = make_envelope(
                Some("doc validate"),
                payload.as_object().unwrap().clone(),
                code,
                (code != 0).then(|| ErrorObject {
                    code: "gates_unmet".to_owned(),
                    message: format!(
                        "The document is structurally valid and {} gate(s) are unmet: {}",
                        unmet.len(),
                        unmet
                            .iter()
                            .map(|item| item.as_str().unwrap())
                            .collect::<Vec<_>>()
                            .join(", ")
                    ),
                    field: None,
                    hint: Some("Each unmet gate in `gates` carries its own reason.".to_owned()),
                }),
                Vec::new(),
                context,
            );
            println!("{body}");
            std::process::exit(code);
        }
        DocAction::ParseGcode { file, scan_lines } => {
            let result = docs_gcode::parse_file(&file, scan_lines).unwrap_or_else(|error| {
                let code = if error.kind() == std::io::ErrorKind::NotFound {
                    "missing_file"
                } else {
                    "unreadable_file"
                };
                domain_refusal(
                    "doc parse-gcode",
                    2,
                    code,
                    format!("Cannot read {}: {error}", file.display()),
                    context,
                )
            });
            let code = i32::from(result["ok"] != true);
            let mut payload = Map::new();
            payload.insert("print_start".to_owned(), result.clone());
            let body = make_envelope(
                Some("doc parse-gcode"), payload, code,
                (code != 0).then(|| ErrorObject {
                    code:"setpoints_unknown".to_owned(),
                    message:format!("No PRINT_START and no usable M-code setpoints in the first {scan_lines} lines: {}",
                        result.get("error").or(result.get("reason")).and_then(Value::as_str).unwrap_or("unparsed")),
                    field:Some("file".to_owned()),
                    hint:Some("The gate cannot state temperatures it did not read. Re-slice with a start G-code that emits PRINT_START, or raise --scan-lines.".to_owned()),
                }),
                Vec::new(), context,
            );
            println!("{body}");
            std::process::exit(code);
        }
    }
}

fn review_command(args: ReviewArgs, context: &CliContext<'_>) {
    let (root, spec) = jobs::load(&args.job).unwrap_or_else(|e| job_refusal("review", e, context));
    let _lock =
        JobLock::acquire(&root).unwrap_or_else(|e| attempt_io_refusal("review", e, context));
    let history = jobs::records(&root).unwrap_or_else(|e| job_refusal("review", e, context));
    let spec =
        jobs::effective_spec(&spec, &history).unwrap_or_else(|e| job_refusal("review", e, context));
    let candidate = jobs::current(&root).unwrap_or_else(|e| job_refusal("review", e, context));
    let colours = status::latest_colours(&history, &candidate)
        .unwrap_or_else(|e| domain_refusal("review", e.exit_code, e.code, e.message, context));
    let before = if let Some(id) = &args.compare_to {
        jobs::candidate_by_id(&root, id).unwrap_or_else(|e| job_refusal("review", e, context))
    } else {
        history
            .iter()
            .find_map(|r| r.get("candidate").filter(|v| !v.is_null()))
            .cloned()
            .unwrap_or_else(|| {
                domain_refusal(
                    "review",
                    2,
                    "missing_candidate",
                    "No earlier geometry candidate exists.".to_owned(),
                    context,
                )
            })
    };
    let attempt = Attempt::begin(
        &root,
        "review",
        json!({"version":false,"compare_to":args.compare_to}),
    )
    .unwrap_or_else(|e| attempt_io_refusal("review", e, context));
    let directory = attempt.path.clone();
    let id = directory.file_name().unwrap().to_string_lossy().to_string();
    let mut operation_failure: Option<(i32, String, String)> = None;
    let result = attempt.run(|path, record| {
        record["selected_candidate"] = json!({"id":candidate["id"],"mesh":candidate["mesh"]});
        let value =
            review_build::build(&spec, &candidate, &before, path, &history, colours.as_ref())
                .map_err(|e| {
                    operation_failure = Some((e.exit_code, e.code.to_owned(), e.message.clone()));
                    AttemptFailure::new(e.code, e.message)
                })?;
        for (key, value) in value.as_object().unwrap() {
            record[key] = value.clone();
        }
        record["review_geometry"] = candidate["mesh"].clone();
        record["review_colour_sha256"] = colours
            .as_ref()
            .map(|v| v["glb"]["sha256"].clone())
            .unwrap_or(Value::Null);
        record["ok"] = json!(true);
        Ok(record["page"].clone())
    });
    let page = match result {
        Ok(value) => value,
        Err(e) => {
            let (code, error_code, message) = operation_failure.unwrap_or((2, e.code, e.message));
            attempt_refusal(
                "review",
                json!(directory),
                code,
                ErrorObject {
                    code: error_code,
                    message,
                    field: None,
                    hint: None,
                },
                context,
            )
        }
    };
    let body = make_envelope(
        Some("review"),
        json!({"job":root,"attempt":id,"page":page})
            .as_object()
            .unwrap()
            .clone(),
        0,
        None,
        Vec::new(),
        context,
    );
    println!("{body}");
}

fn package_command(args: PackageArgs, context: &CliContext<'_>) {
    let (root, spec) = jobs::load(&args.job).unwrap_or_else(|e| job_refusal("package", e, context));
    let _lock =
        JobLock::acquire(&root).unwrap_or_else(|e| attempt_io_refusal("package", e, context));
    let history = jobs::records(&root).unwrap_or_else(|e| job_refusal("package", e, context));
    let spec = jobs::effective_spec(&spec, &history)
        .unwrap_or_else(|e| job_refusal("package", e, context));
    let candidate = jobs::current(&root).unwrap_or_else(|e| job_refusal("package", e, context));
    let colours = status::latest_colours(&history, &candidate)
        .unwrap_or_else(|e| domain_refusal("package", e.exit_code, e.code, e.message, context));
    let attempt = Attempt::begin(
        &root,
        "package",
        json!({"version":false,"output":args.output,"asset_permissions":args.asset_permissions}),
    )
    .unwrap_or_else(|e| attempt_io_refusal("package", e, context));
    let attempt_directory = attempt.path.clone();
    let attempt_id = attempt_directory
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();
    let mut operation_failure: Option<(i32, String, String)> = None;
    let result = attempt.run(|directory, record| {
        record["selected_candidate"] = json!({"id":candidate["id"],"mesh":candidate["mesh"]});
        let sliced = status::latest_slice(&history, &candidate, colours.as_ref()).map_err(|e| {
            operation_failure = Some((e.exit_code, e.code.to_owned(), e.message.clone()));
            AttemptFailure::new(e.code, e.message)
        })?;
        let states = decision::summaries(
            &spec,
            &candidate,
            colours.as_ref(),
            &history,
            sliced.as_ref(),
        );
        let package = package_build::build(&package_build::BuildOptions {
            root: &root,
            spec: &spec,
            candidate: &candidate,
            colours: colours.as_ref(),
            sliced: sliced.as_ref(),
            states: &states,
            output: &args.output,
            directory,
            permissions: args.asset_permissions.as_deref(),
        })
        .map_err(|e| {
            operation_failure = Some((e.exit_code, e.code.to_owned(), e.message.clone()));
            AttemptFailure::new(e.code, e.message)
        })?;
        record["package"] = package.clone();
        record["ok"] = json!(true);
        Ok(package)
    });
    let package = match result {
        Ok(value) => value,
        Err(e) => {
            let (code, error_code, message) = operation_failure.unwrap_or((2, e.code, e.message));
            attempt_refusal(
                "package",
                json!(attempt_directory),
                code,
                ErrorObject {
                    code: error_code,
                    message,
                    field: None,
                    hint: None,
                },
                context,
            )
        }
    };
    let body = make_envelope(
        Some("package"),
        json!({"job":root,"attempt":attempt_id,"package":package})
            .as_object()
            .unwrap()
            .clone(),
        0,
        None,
        Vec::new(),
        context,
    );
    println!("{body}");
}

fn board_command(args: BoardArgs, context: &CliContext<'_>) {
    let (name, result, dry_run) = match args.action {
        None => domain_refusal(
            "board",
            2,
            "missing_argument",
            "Give one sub-command: frame or handoff.".to_owned(),
            context,
        ),
        Some(BoardAction::Frame {
            pcb,
            width,
            height,
            radius,
            place_at,
            origin,
            grid_origin,
            line_width,
            mounting_holes,
            hole_diameter,
            hole_inset,
            hole_pad,
            replace,
            dry_run,
            interpreter,
            timeout,
        }) => (
            "board frame",
            board::frame(&FrameOptions {
                pcb,
                width,
                height,
                radius,
                place_at,
                origin,
                grid_origin,
                line_width,
                mounting_holes,
                hole_diameter,
                hole_inset,
                hole_pad,
                replace,
                dry_run,
                interpreter,
                timeout,
            }),
            false,
        ),
        Some(BoardAction::Handoff {
            project,
            step,
            dxf,
            frame_summary,
            drc_report,
            out,
            copy_dir,
            no_copy,
            allow_outline_only,
            tolerance,
            verify_reexport,
            dry_run,
            force,
            self_test,
        }) => {
            if self_test {
                let result = board::self_test().unwrap_or_else(|failure| {
                    domain_refusal(
                        "board handoff",
                        failure.exit_code,
                        failure.code,
                        failure.message,
                        context,
                    )
                });
                let code = i32::from(!result["self_test"]["failed"].as_array().unwrap().is_empty());
                let body = make_envelope(
                    Some("board handoff"),
                    result.as_object().unwrap().clone(),
                    code,
                    (code != 0).then(|| ErrorObject {
                        code: "self_test_failed".to_owned(),
                        message: "The board baseline did not reproduce.".to_owned(),
                        field: None,
                        hint: None,
                    }),
                    Vec::new(),
                    context,
                );
                println!("{body}");
                std::process::exit(code);
            }
            (
                "board handoff",
                board::handoff(&HandoffOptions {
                    project,
                    step,
                    dxf,
                    frame_summary,
                    drc_report,
                    out,
                    copy_dir,
                    no_copy,
                    allow_outline_only,
                    tolerance,
                    verify_reexport,
                    dry_run,
                    force,
                }),
                dry_run,
            )
        }
    };
    let (payload, code, error) = match result {
        Ok(value) => (value, 0, None),
        Err(failure) => (
            *failure.payload,
            failure.exit_code,
            Some(ErrorObject {
                code: failure.code.to_owned(),
                message: failure.message,
                field: failure.field.map(str::to_owned),
                hint: Some(format!(
                    "Run {} help {name} for accepted inputs.",
                    context.bin
                )),
            }),
        ),
    };
    let warnings = if dry_run && payload.get("dry_run") == Some(&Value::Bool(true)) {
        vec![Warning {
            code: "dry_run_wrote_nothing".to_owned(),
            message: "--dry-run wrote no record or export copies.".to_owned(),
        }]
    } else {
        Vec::new()
    };
    let body = make_envelope(
        Some(name),
        payload.as_object().unwrap().clone(),
        code,
        error,
        warnings,
        context,
    );
    println!("{body}");
    std::process::exit(code);
}

fn support_command(args: SupportArgs, context: &CliContext<'_>) {
    let (name, result) = match args.action {
        SupportAction::Suggest {
            mesh,
            output,
            min_z,
            radius,
            exclude_boxes,
        } => (
            "support suggest",
            support_pins::suggest(&SuggestOptions {
                mesh,
                output,
                min_z,
                radius,
                exclude_boxes,
            }),
        ),
        SupportAction::Build {
            mesh,
            contacts,
            output,
            tip,
            gap,
            stem,
            base_diam,
            arm_max,
            index_max_edge,
            bed_centre,
            bed_mast,
            drop_refused,
            exclude_boxes,
        } => (
            "support build",
            support_pins::build(&BuildOptions {
                mesh,
                contacts,
                output,
                tip,
                gap,
                stem,
                base_diam,
                arm_max,
                index_max_edge,
                bed_centre,
                bed_mast,
                drop_refused,
                exclude_boxes,
            }),
        ),
    };
    let result = result.unwrap_or_else(|error| {
        domain_refusal(name, error.exit_code, error.code, error.message, context)
    });
    manufacturing_result(name, result, 0, None, context);
}

fn scene_command(args: SceneArgs, context: &CliContext<'_>) {
    let (name, job) = match &args.action {
        SceneAction::Init { job, .. } => ("scene init", job),
        SceneAction::Status { job } => ("scene status", job),
        SceneAction::Feature { job, .. } => ("scene feature", job),
        SceneAction::Apply { job, .. } => ("scene apply", job),
        SceneAction::Render { job, .. } => ("scene render", job),
        SceneAction::Export { job, .. } => ("scene export", job),
        SceneAction::Construct { job, .. } => ("scene construct", job),
        SceneAction::Gallery { job } => ("scene gallery", job),
    };
    let job = job.clone();
    let _lock = if matches!(
        &args.action,
        SceneAction::Init { .. } | SceneAction::Status { .. }
    ) {
        None
    } else {
        if !job.join("scene.json").is_file() {
            domain_refusal(
                name,
                2,
                "missing_scene_job",
                format!("No scene job at {}", job.display()),
                context,
            );
        }
        let root = job.canonicalize().unwrap_or_else(|error| {
            domain_refusal(name, 2, "missing_scene_job", error.to_string(), context)
        });
        Some(
            JobLock::acquire_named(&root, ".scene.lock")
                .unwrap_or_else(|error| attempt_io_refusal(name, error, context)),
        )
    };
    let result = match args.action {
        SceneAction::Init {
            source,
            job,
            height_mm,
        } => scene::init(&source, &job, height_mm),
        SceneAction::Status { job } => scene::status(&job),
        SceneAction::Feature {
            job,
            name,
            objects,
            objects_file,
        } => {
            let objects = if let Some(path) = objects_file {
                if !objects.is_empty() {
                    domain_refusal(
                        "scene feature",
                        2,
                        "invalid_selection",
                        "Give --object or --objects-file, not both.".to_owned(),
                        context,
                    );
                }
                let value: Value =
                    serde_json::from_slice(&std::fs::read(&path).unwrap_or_else(|error| {
                        domain_refusal(
                            "scene feature",
                            2,
                            "missing_file",
                            error.to_string(),
                            context,
                        )
                    }))
                    .unwrap_or_else(|error| {
                        domain_refusal(
                            "scene feature",
                            2,
                            "invalid_json",
                            error.to_string(),
                            context,
                        )
                    });
                value
                    .as_array()
                    .unwrap_or_else(|| {
                        domain_refusal(
                            "scene feature",
                            2,
                            "invalid_selection",
                            "Objects file must contain a JSON array of exact object names."
                                .to_owned(),
                            context,
                        )
                    })
                    .iter()
                    .map(|v| {
                        v.as_str().map(str::to_owned).unwrap_or_else(|| {
                            domain_refusal(
                                "scene feature",
                                2,
                                "invalid_selection",
                                "Objects file must contain only names.".to_owned(),
                                context,
                            )
                        })
                    })
                    .collect()
            } else {
                objects
            };
            scene::feature(&job, &name, &objects)
        }
        SceneAction::Apply { job, request } => scene::apply(&job, &request),
        SceneAction::Render { job, views } => {
            let value: Value =
                serde_json::from_slice(&std::fs::read(&views).unwrap_or_else(|error| {
                    domain_refusal(
                        "scene render",
                        2,
                        "missing_file",
                        error.to_string(),
                        context,
                    )
                }))
                .unwrap_or_else(|error| {
                    domain_refusal(
                        "scene render",
                        2,
                        "invalid_json",
                        error.to_string(),
                        context,
                    )
                });
            scene::render(&job, &value)
        }
        SceneAction::Export {
            job,
            feature,
            objects,
            label,
        } => {
            if feature.is_some() == !objects.is_empty() {
                domain_refusal(
                    "scene export",
                    2,
                    "invalid_selection",
                    "Name exactly one --feature or one or more --object.".to_owned(),
                    context,
                );
            }
            scene::export(&job, &objects, feature.as_deref(), &label)
        }
        SceneAction::Construct { job, recipe } => scene::construct(&job, &recipe),
        SceneAction::Gallery { job } => scene::gallery(&job),
    }
    .unwrap_or_else(|error| {
        domain_refusal(name, error.exit_code, &error.code, error.message, context)
    });
    let code = i32::from(
        matches!(name, "scene export" | "scene construct")
            && result["report"]["geometry_gate_passed"] != true,
    );
    let body=make_envelope(Some(name),result.as_object().unwrap().clone(),code,
        (code!=0).then(||ErrorObject{code:"geometry_gate_failed".to_owned(),message:"The reopened STL is not one closed dimensionally stable component. Review the export report.".to_owned(),field:None,hint:Some(format!("Run {} scene status {} to inspect the retained scene.",context.bin,job.display()))}),Vec::new(),context);
    println!("{body}");
    std::process::exit(code);
}

fn material_handoff_command(args: MaterialHandoffArgs, context: &CliContext<'_>) {
    let read = |path: &PathBuf| -> Value {
        let bytes = std::fs::read(path).unwrap_or_else(|error| {
            domain_refusal(
                "material-handoff",
                2,
                "missing_file",
                format!("{}: {error}", path.display()),
                context,
            )
        });
        serde_json::from_slice(&bytes).unwrap_or_else(|error| {
            domain_refusal(
                "material-handoff",
                2,
                "invalid_json",
                format!("{}: {error}", path.display()),
                context,
            )
        })
    };
    let manifest = read(&args.manifest);
    let tools = read(&args.spool_tools);
    let zones = read(&args.zones);
    let result = if manifest["schema"] == "3dp/material-volume-handoff/1" {
        let path = args.project_report.as_ref().unwrap_or_else(|| {
            domain_refusal(
                "material-handoff",
                2,
                "missing_file",
                "Volume handoff needs --project-report.".to_owned(),
                context,
            )
        });
        construction_material::verify_volume_handoff(
            &manifest,
            &read(path),
            &args.gcode,
            &tools,
            &zones,
            args.project.as_deref(),
        )
    } else {
        construction_material::verify_surface_handoff(
            &manifest,
            &args.gcode,
            &tools,
            &zones,
            args.project.as_deref(),
        )
    }
    .unwrap_or_else(|error| {
        domain_refusal(
            "material-handoff",
            error.exit_code,
            error.code,
            error.message,
            context,
        )
    });
    manufacturing_result("material-handoff", result, 0, args.output, context);
}

fn doctor_failure(
    command: &str,
    code: i32,
    error_code: &str,
    message: String,
    field: Option<String>,
    hint: Option<String>,
    context: &CliContext<'_>,
) -> ! {
    let body = make_envelope(
        Some(command),
        Map::new(),
        code,
        Some(ErrorObject {
            code: error_code.to_owned(),
            message,
            field,
            hint,
        }),
        Vec::new(),
        context,
    );
    println!("{body}");
    std::process::exit(code);
}
fn doctor_output(
    command: &str,
    result: doctor_fix::ResultData,
    error_code: &str,
    message: String,
    context: &CliContext<'_>,
) -> ! {
    let code = result.exit_code;
    let body = make_envelope(
        Some(command),
        result.payload.as_object().unwrap().clone(),
        code,
        (code != 0).then(|| ErrorObject {
            code: error_code.to_owned(),
            message,
            field: None,
            hint: Some(
                "Read findings[], fix.refused[] or undo.outcomes[] for the exact remaining action."
                    .to_owned(),
            ),
        }),
        Vec::new(),
        context,
    );
    println!("{body}");
    std::process::exit(code);
}
fn doctor_command(args: DoctorArgs, context: &CliContext<'_>) -> ! {
    let root = repository::root().unwrap_or_else(|error| {
        doctor_failure(
            "doctor",
            error.exit_code,
            error.code,
            error.message,
            None,
            None,
            context,
        )
    });
    let selected = usize::from(args.fix)
        + usize::from(args.ls)
        + usize::from(args.undo.is_some())
        + usize::from(args.action.is_some());
    if selected > 1 {
        doctor_failure(
            "doctor",
            2,
            "conflicting_arguments",
            "Choose one of --fix, ls or undo.".to_owned(),
            None,
            None,
            context,
        );
    }
    if args.ls || matches!(args.action, Some(DoctorAction::Ls)) {
        let payload = doctor_fix::ls(&root);
        let body = make_envelope(
            Some("doctor ls"),
            payload.as_object().unwrap().clone(),
            0,
            None,
            Vec::new(),
            context,
        );
        println!("{body}");
        std::process::exit(0);
    }
    let undo = args.undo.or_else(|| match args.action {
        Some(DoctorAction::Undo { run_id }) => Some(run_id.unwrap_or_else(|| "latest".to_owned())),
        _ => None,
    });
    if let Some(identifier) = undo {
        let result = doctor_fix::undo(&root, &identifier, args.dry_run).unwrap_or_else(|error| {
            doctor_failure(
                "doctor undo",
                error.exit_code,
                error.code,
                error.message,
                error.field,
                error.hint,
                context,
            )
        });
        let count = result.payload["undo"]["counts"]["refused"]
            .as_u64()
            .unwrap_or(0)
            + result.payload["undo"]["counts"]["failed"]
                .as_u64()
                .unwrap_or(0);
        doctor_output(
            "doctor undo",
            result,
            "refused_unsafe",
            format!("{count} inverse action(s) were refused or failed."),
            context,
        );
    }
    let depth = if args.quick {
        Depth::Quick
    } else if args.deep {
        Depth::Deep
    } else {
        Depth::Normal
    };
    if args.fix {
        if args.explain.is_some() || args.no_artifacts {
            doctor_failure(
                "doctor --fix",
                2,
                "conflicting_arguments",
                "--explain and --no-artifacts apply to detect-only doctor runs.".to_owned(),
                None,
                None,
                context,
            );
        }
        let options = FixOptions {
            only: args.only,
            depth,
            online: args.online,
            project: args.project,
            dry_run: args.dry_run,
            yes: args.yes,
        };
        let result = doctor_fix::apply(&root, &options).unwrap_or_else(|error| {
            doctor_failure(
                "doctor --fix",
                error.exit_code,
                error.code,
                error.message,
                error.field,
                error.hint,
                context,
            )
        });
        let code = result.exit_code;
        let error_code = match code {
            5 => "concurrency_lost",
            4 => "fix_rolled_back",
            2 => "refused_unsafe",
            _ if args.dry_run => "findings_present",
            _ => "fix_partial",
        };
        let message = if args.dry_run {
            format!(
                "--dry-run changed nothing. {} action(s) planned, {} finding(s) refused.",
                result.payload["fix"]["planned"]
                    .as_array()
                    .map_or(0, Vec::len),
                result.payload["fix"]["refused"]
                    .as_array()
                    .map_or(0, Vec::len)
            )
        } else {
            format!(
                "{} action(s) applied; review remaining findings and refusals.",
                result.payload["fix"]["applied"]
                    .as_array()
                    .map_or(0, Vec::len)
            )
        };
        doctor_output("doctor --fix", result, error_code, message, context);
    }
    if args.dry_run || args.yes {
        doctor_failure(
            "doctor",
            2,
            "conflicting_arguments",
            "--dry-run and --yes require --fix or undo.".to_owned(),
            None,
            None,
            context,
        );
    }
    let options = doctor::Options {
        only: args.only,
        depth,
        online: args.online,
        project: args.project,
        explain: args.explain,
        no_artifacts: args.no_artifacts,
    };
    let result = doctor::run(&root, &options).unwrap_or_else(|error| {
        doctor_failure(
            "doctor",
            error.exit_code,
            error.code,
            error.message,
            error.field,
            error.hint,
            context,
        )
    });
    let code = result.exit_code;
    let count = result.payload["summary"]["findings"].as_u64().unwrap_or(0);
    let body = make_envelope(
        Some("doctor"),
        result.payload.as_object().unwrap().clone(),
        code,
        (code != 0).then(|| ErrorObject {
            code: "findings_present".to_owned(),
            message: format!("{count} doctor finding(s) need attention."),
            field: None,
            hint: Some(format!(
                "Run {} doctor --explain DETECTOR-ID for one finding.",
                context.bin
            )),
        }),
        Vec::new(),
        context,
    );
    println!("{body}");
    std::process::exit(code);
}

fn simulate_command(args: SimulateArgs, context: &CliContext<'_>) {
    let Some(action) = args.action else {
        domain_refusal(
            "simulate",
            2,
            "missing_subcommand",
            "Choose preview, run, native-plate, render, fit, self-test, study, convergence or uncertainty."
                .to_owned(),
            context,
        );
    };
    let name = match &action {
        SimulateAction::Preview { .. } => "preview",
        SimulateAction::Run { .. } => "run",
        SimulateAction::NativePlate { .. } => "native-plate",
        SimulateAction::Render { .. } => "render",
        SimulateAction::Fit { .. } => "fit",
        SimulateAction::SelfTest => "self-test",
        SimulateAction::Study { .. } => "study",
        SimulateAction::Convergence { .. } => "convergence",
        SimulateAction::Uncertainty { .. } => "uncertainty",
    };
    let command = format!("simulate {name}");
    let result = match action {
        SimulateAction::NativePlate {
            package,
            sha256,
            output,
            limits,
            resources,
            model,
            calibration,
            context: input_context,
            features,
            max_elements,
            element_mm,
            raster_mm,
            no_dynamics,
            thermal,
        } => simulate_cli::native_plate_command(
            package,
            sha256,
            output,
            limits,
            resources,
            model,
            calibration,
            input_context,
            features,
            max_elements,
            element_mm,
            raster_mm,
            no_dynamics,
            thermal,
        )
        .unwrap_or_else(|error| {
            let mut payload = Map::new();
            if let Some(output) = error.attempt {
                payload.insert("output".into(), json!(output));
            }
            let body = make_envelope(
                Some(&command),
                payload,
                error.exit_code,
                Some(ErrorObject {
                    code: error.code,
                    message: error.message,
                    field: None,
                    hint: Some(error.hint),
                }),
                Vec::new(),
                context,
            );
            println!("{body}");
            std::process::exit(error.exit_code);
        }),
        other => simulate_cli::execute(other).unwrap_or_else(|error| {
            domain_refusal(
                &command,
                error.exit_code,
                error.code,
                error.message,
                context,
            )
        }),
    };
    let payload = result.payload.as_object().cloned().unwrap_or_default();
    let warnings = result
        .warnings
        .into_iter()
        .map(|warning| Warning {
            code: warning["code"]
                .as_str()
                .unwrap_or("simulation_warning")
                .to_owned(),
            message: warning["message"].as_str().unwrap_or("").to_owned(),
        })
        .collect();
    let error = result.gate_error.map(|(code, message)| ErrorObject {
        code: code.to_owned(),
        message,
        field: None,
        hint: Some("Read the saved report and its located findings.".to_owned()),
    });
    let body = make_envelope(
        Some(&command),
        payload,
        result.exit_code,
        error,
        warnings,
        context,
    );
    println!("{body}");
    if result.exit_code != 0 {
        std::process::exit(result.exit_code);
    }
}

fn capture_command(args: CaptureArgs, context: &CliContext<'_>) {
    let Some(action) = args.action else {
        domain_refusal("capture", 2, "missing_subcommand", "Choose prepare, prepare-native, send, watch, status, photo, observe, label, bind, dataset, verify, fit, replay, measure, learn or compare.".to_owned(), context);
    };
    let name = match &action {
        CaptureAction::Prepare { .. } => "prepare",
        CaptureAction::PrepareNative(_) => "prepare-native",
        CaptureAction::Send { .. } => "send",
        CaptureAction::Watch { .. } => "watch",
        CaptureAction::Status => "status",
        CaptureAction::Photo { .. } => "photo",
        CaptureAction::Observe { .. } => "observe",
        CaptureAction::Label { .. } => "label",
        CaptureAction::Bind { .. } => "bind",
        CaptureAction::Dataset { .. } => "dataset",
        CaptureAction::Verify { .. } => "verify",
        CaptureAction::Fit { .. } => "fit",
        CaptureAction::Replay { .. } => "replay",
        CaptureAction::Measure { .. } => "measure",
        CaptureAction::Learn { .. } => "learn",
        CaptureAction::Compare { .. } => "compare",
    };
    let command = format!("capture {name}");
    let mut options = CaptureOptions {
        root: args.root.unwrap_or_default(),
        ..CaptureOptions::default()
    };
    if name != "send" && options.root.as_os_str().is_empty() {
        domain_refusal(
            &command,
            2,
            "missing_input",
            "Provide --root capture storage directory.".to_owned(),
            context,
        );
    }
    let result = match action {
        CaptureAction::PrepareNative(args) => capture::native_cli::execute(args, &options.root).map(Some),
        CaptureAction::Prepare {
            source,
            context,
            assets,
            prediction,
        } => {
            options.source = Some(source);
            options.context = Some(context);
            options.assets = assets;
            options.prediction = prediction;
            capture::execute_store(name, &options)
        }
        CaptureAction::Send {
            source,
            context,
            assets,
            prediction,
            host,
        } => {
            options.source = Some(source);
            options.context = Some(context);
            options.assets = assets;
            options.prediction = prediction;
            options.host = Some(host);
            capture::execute_store(name, &options)
        }
        CaptureAction::Watch {
            printer,
            cooldown,
            camera_interval,
            camera_origin,
            min_free_gb,
            motion_trace,
        } => {
            if !min_free_gb.is_finite() || min_free_gb < 0.0 {
                domain_refusal(
                    &command,
                    2,
                    "invalid_disk_limit",
                    "--min-free-gb must be nonnegative.".to_owned(),
                    context,
                );
            }
            let watch = capture::agent::RecorderOptions {
                root: options.root.clone(),
                printer,
                camera_origin,
                cooldown_s: cooldown,
                camera_interval_s: camera_interval,
                min_free_bytes: (min_free_gb * 1024_f64.powi(3)) as u64,
                reconnect_s: 10.0,
                anchor_s: 30.0,
                motion_trace,
                api_key: std::env::var("MOONRAKER_API_KEY").ok(),
            };
            capture::agent::watch(watch).map(Some)
        }
        CaptureAction::Status => capture::execute_store(name, &options),
        CaptureAction::Photo {
            run,
            specimen,
            stage,
            view,
            note,
            files,
        } => {
            options.run = Some(run);
            options.specimen = Some(specimen);
            options.stage = Some(stage);
            options.view = Some(view);
            options.note = note;
            options.files = files;
            capture::execute_store(name, &options)
        }
        CaptureAction::Observe {
            source,
            run,
            specimen,
        }
        | CaptureAction::Measure {
            source,
            run,
            specimen,
        } => {
            options.source = Some(source);
            options.run = Some(run);
            options.specimen = Some(specimen);
            capture::execute_store(name, &options)
        }
        CaptureAction::Label { source, run } => {
            options.source = Some(source);
            options.run = Some(run);
            capture::execute_store(name, &options)
        }
        CaptureAction::Bind { run, input } => {
            options.run = Some(run);
            options.input = Some(input);
            capture::execute_store(name, &options)
        }
        CaptureAction::Dataset { output } => {
            options.output = Some(output);
            capture::execute_store(name, &options)
        }
        CaptureAction::Verify { run } | CaptureAction::Fit { run } => {
            options.run = Some(run);
            capture::execute_store(name, &options)
        }
        CaptureAction::Compare { run, candidate } => {
            options.run = Some(run);
            options.candidate = candidate;
            capture::execute_store(name, &options)
        }
        CaptureAction::Learn { source, output } => {
            options.source = Some(source);
            options.output = Some(output);
            capture::execute_store(name, &options)
        }
        CaptureAction::Replay {
            run,
            output,
            model,
            region,
            thermal,
        } => {
            options.run = Some(run);
            options.output = Some(output);
            options.model = model;
            options.region = region;
            options.thermal = Some(thermal);
            capture::execute_store(name, &options)
        }
    }
    .unwrap_or_else(|error| {
        domain_refusal(&command, error.exit, &error.code, error.message, context)
    });
    let result = result.unwrap_or_else(|| {
        domain_refusal(
            &command,
            2,
            "unknown_subcommand",
            "Unsupported capture action.".to_owned(),
            context,
        )
    });
    let payload = json!({"capture": result});
    let body = make_envelope(
        Some(&command),
        payload.as_object().unwrap().clone(),
        0,
        None,
        Vec::new(),
        context,
    );
    println!("{body}");
}

// Discovery output can legitimately be truncated by pagers and shell pipelines.
fn write_discovery(body: &Value) {
    use std::io::Write;
    if let Err(error) = writeln!(std::io::stdout().lock(), "{body}")
        && error.kind() != std::io::ErrorKind::BrokenPipe
    {
        eprintln!("Cannot write discovery output: {error}");
        std::process::exit(4);
    }
}

fn main() {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let epoch = std::env::var("SOURCE_DATE_EPOCH").ok();
    let bin = recovery_bin();
    let context = CliContext {
        argv: &argv,
        bin: &bin,
        epoch: epoch.as_deref(),
    };
    let parsed = match Cli::try_parse_from(
        std::iter::once("threedp-rs".to_owned()).chain(argv.iter().cloned()),
    ) {
        Ok(value) => value,
        Err(error)
            if matches!(
                error.kind(),
                ErrorKind::DisplayHelp | ErrorKind::DisplayVersion
            ) =>
        {
            let mut payload = Map::new();
            let help = error.to_string().replace("Usage: threedp-rs", &format!("Usage: {bin}"));
            payload.insert("help".to_owned(), Value::String(help));
            let body = make_envelope(None, payload, 0, None, Vec::new(), &context);
            println!("{body}");
            return;
        }
        Err(error) => {
            let message = error.to_string().replace("Usage: threedp-rs", &format!("Usage: {bin}"));
            refusal(None, 2, "invalid_arguments", message, &context)
        }
    };
    let quiet = parsed.json;
    match parsed
        .command
        .unwrap_or(Command::Triage(TriageArgs::default()))
    {
        Command::Reference(args) => {
            let options = ReferenceOptions { request: args.request, output: args.output,
                input: args.input, interpreter: args.interpreter, blender: args.blender, timeout: args.timeout };
            let payload = reference::run(&options).unwrap_or_else(|error| {
                let mut detail = Map::new();
                if let Some(path) = error.output { detail.insert("output".into(), json!(path)); }
                let body = make_envelope(Some("reference"), detail, error.exit_code,
                    Some(ErrorObject { code: error.code, message: error.message, field: None,
                        hint: Some("Inspect the request and docs/REFERENCE.md before retrying with a new output directory.".into()) }),
                    Vec::new(), &context);
                println!("{body}");
                std::process::exit(error.exit_code);
            });
            let code = i32::from(payload["passed"] == false);
            let error = (code != 0).then(|| ErrorObject { code: "reference_gate_failed".into(),
                message: "Reference comparison or mesh check needs attention.".into(), field: None,
                hint: Some("Inspect the retained record and generated overlays before revising the model.".into()) });
            let body = make_envelope(Some("reference"), payload.as_object().unwrap().clone(), code, error, Vec::new(), &context);
            println!("{body}");
            if code != 0 { std::process::exit(code); }
        }
        Command::Capture(args) => capture_command(args, &context),
        Command::Simulate(args) => simulate_command(args, &context),
        Command::Doctor(args) => doctor_command(args, &context),
        Command::Review(args) => review_command(args, &context),
        Command::Package(args) => package_command(args, &context),
        Command::Board(args) => board_command(args, &context),
        Command::Scene(args) => scene_command(args, &context),
        Command::Model(args) => {
            let name = args.command_name();
            let payload = threedp_rs::modeller::cli::run(args).unwrap_or_else(|error| {
                // A located model recovery (e.g. the changed pinned script) replaces the default.
                let recovery = error.recovery.iter().map(|r| RecoveryAction {
                    argv: r.argv.clone(), effect: r.effect.clone() }).collect();
                let body = envelope(EnvelopeInput { command: Some(name), payload: Map::new(),
                    exit_code: error.exit_code, error: Some(ErrorObject { code: error.code,
                        message: error.message, field: error.field, hint: Some(error.hint) }),
                    warnings: Vec::new(), recovery, argv: context.argv, recovery_bin: context.bin,
                    source_date_epoch: context.epoch })
                    .expect("the CLI must only construct valid envelopes");
                println!("{body}");
                std::process::exit(error.exit_code);
            });
            let (exit, error) = threedp_rs::modeller::cli::result_status(name, &payload);
            // A located recovery (e.g. a prepare resume with its request copy) replaces the default.
            let recovery: Vec<RecoveryAction> = error.as_ref().map(|e| e.recovery.iter().map(|r| RecoveryAction {
                argv: r.argv.clone(), effect: r.effect.clone() }).collect()).unwrap_or_default();
            let error = error.map(|e| ErrorObject {code:e.code,message:e.message,field:e.field,hint:Some(e.hint)});
            let warnings = threedp_rs::modeller::cli::result_warnings(&payload).into_iter()
                .map(|(code, message)| Warning { code, message }).collect();
            let mut body = envelope(EnvelopeInput { command: Some(name),
                payload: payload.as_object().expect("model payload object").clone(), exit_code: exit, error,
                warnings, recovery, argv: context.argv, recovery_bin: context.bin,
                source_date_epoch: context.epoch }).expect("the CLI must only construct valid envelopes");
            // Imports generate IDs; observations/checks also carry measured timings and backend identity.
            body["meta"]["deterministic"] = json!(name == "model status");
            println!("{body}");
            if exit != 0 { std::process::exit(exit); }
        }
        Command::Support(args) => support_command(args, &context),
        Command::MaterialHandoff(args) => material_handoff_command(args, &context),
        Command::Qa(args) => match args.action {
            None => domain_refusal(
                "qa",
                2,
                "missing_subcommand",
                "Give one of: fit, history, coupon.".to_owned(),
                &context,
            ),
            Some(QaAction::History { projects, documents }) => {
                let report = qa_fit::history::compare(&projects, documents).unwrap_or_else(|error| {
                    domain_refusal(
                        "qa history", error.exit_code, error.code, error.message, &context,
                    )
                });
                let incomplete = report["excluded"].as_array().is_some_and(|rows| !rows.is_empty());
                let body = make_envelope(
                    Some("qa history"),
                    report.as_object().unwrap().clone(),
                    i32::from(incomplete),
                    incomplete.then(|| ErrorObject {
                        code: "incomplete_history".to_owned(),
                        message: "Some measurements could not be used. The report covers the remaining evidence only.".to_owned(),
                        field: Some("excluded".to_owned()),
                        hint: Some("Inspect each exclusion and verify the original readback, print and measurement records before drawing conclusions.".to_owned()),
                    }),
                    Vec::new(),
                    &context,
                );
                println!("{body}");
                std::process::exit(i32::from(incomplete));
            }
            Some(QaAction::Coupon {
                out_dir,
                with_hex,
                no_step,
                no_plate,
                only,
                tolerance,
                interpreter,
                timeout,
            }) => {
                let options = CouponOptions {
                    out_dir,
                    with_hex,
                    no_step,
                    no_plate,
                    only,
                    tolerance,
                    interpreter,
                    timeout,
                };
                let result = qa_coupon::generate(&options).unwrap_or_else(|error| {
                    let payload = error.payload.unwrap_or_else(|| json!({}));
                    let body = make_envelope(
                        Some("qa coupon"),
                        payload.as_object().unwrap().clone(),
                        error.exit_code,
                        Some(ErrorObject {
                            code: error.code.to_owned(),
                            message: error.message,
                            field: None,
                            hint: Some(
                                "Check the named generator and interpreter paths, then retry."
                                    .to_owned(),
                            ),
                        }),
                        Vec::new(),
                        &context,
                    );
                    println!("{body}");
                    std::process::exit(error.exit_code)
                });
                let body = make_envelope(
                    Some("qa coupon"),
                    result.as_object().unwrap().clone(),
                    0,
                    None,
                    Vec::new(),
                    &context,
                );
                println!("{body}");
            }
            Some(QaAction::Fit {
                document,
                route,
                physical_evidence,
                self_test,
            }) => {
                if self_test {
                    let result = qa_fit::self_test();
                    let failed = result["failed"].as_array().unwrap();
                    let code = i32::from(!failed.is_empty());
                    let body = make_envelope(
                        Some("qa fit"),
                        json!({"self_test":result}).as_object().unwrap().clone(),
                        code,
                        (code != 0).then(|| ErrorObject {
                            code: "self_test_failed".to_owned(),
                            message: format!(
                                "{} of {} fit checks failed.",
                                failed.len(),
                                result["checks"]
                            ),
                            field: None,
                            hint: Some(
                                "Read self_test.failed to see which worked example changed."
                                    .to_owned(),
                            ),
                        }),
                        Vec::new(),
                        &context,
                    );
                    println!("{body}");
                    std::process::exit(code);
                }
                let document = document.unwrap_or_else(|| {
                    domain_refusal(
                        "qa fit",
                        2,
                        "missing_argument",
                        "Give one 3dp/measurement/1 document, or --self-test.".to_owned(),
                        &context,
                    )
                });
                let mut result = qa_fit::analyse(&document, route.as_deref(), physical_evidence)
                    .unwrap_or_else(|error| {
                        domain_refusal(
                            "qa fit",
                            error.exit_code,
                            error.code,
                            error.message,
                            &context,
                        )
                    });
                let ok = result["ok"] == true;
                result.as_object_mut().unwrap().remove("ok");
                let (code, error) = if ok {
                    (0, None)
                } else if result["gates_unmet"].as_array().is_some_and(|rows| rows.iter().any(|id| id == "instrument_zeroed")) {
                    (1, Some(ErrorObject {
                        code: "instrument_not_zeroed".to_owned(),
                        message: "The measurement record says the instrument was not zeroed.".to_owned(),
                        field: Some("instrument.zeroed".to_owned()),
                        hint: Some("Zero the instrument, repeat the measurements and confirm the new readback.".to_owned()),
                    }))
                } else if let Some(flagged) = result["flagged_spread"]
                    .as_array()
                    .filter(|f| !f.is_empty())
                {
                    (1,Some(ErrorObject{code:"spread_flagged".to_owned(),message:format!("Spread above the instrument limit on {}: rule R3 is re-measure, not act. No compensation key is proposed.",flagged.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", ")),field:Some("features[].measured_mm".to_owned()),hint:Some("Re-measure the flagged features with the caliper zeroed and the part at room temperature, then run this again.".to_owned())}))
                } else {
                    (1,Some(ErrorObject{code:"relative_nested_ref".to_owned(),message:"This measurement has relative nested artifact refs and cannot be cited as packaged physical evidence.".to_owned(),field:Some("$.readback".to_owned()),hint:Some("Rewrite each nested artifact ref as an absolute path, then run this again.".to_owned())}))
                };
                let body = make_envelope(
                    Some("qa fit"),
                    result.as_object().unwrap().clone(),
                    code,
                    error,
                    Vec::new(),
                    &context,
                );
                println!("{body}");
                std::process::exit(code);
            }
        },
        Command::Skill(args) => {
            match args.action {
                None => domain_refusal(
                    "skill",
                    2,
                    "missing_subcommand",
                    "Give one of: check.".to_owned(),
                    &context,
                ),
                Some(SkillAction::Check {
                    directories,
                    every,
                    strict,
                }) => {
                    let result =
                        skill_check::check(&directories, every, strict).unwrap_or_else(|error| {
                            domain_refusal(
                                "skill check",
                                error.exit_code,
                                error.code,
                                error.message,
                                &context,
                            )
                        });
                    let failed = result.failed;
                    let total = result.payload["skills"].as_array().unwrap().len();
                    let code = i32::from(!failed.is_empty());
                    let body=make_envelope(Some("skill check"),result.payload.as_object().unwrap().clone(),code,
                    (code!=0).then(||ErrorObject {code:"skill_findings".to_owned(),message:format!("{} of {total} skill(s) carry error-level findings: {}",failed.len(),failed.join(", ")),field:None,hint:Some("Each entry of skills[].findings names its check id, file and line.".to_owned())}),Vec::new(),&context);
                    println!("{body}");
                    std::process::exit(code);
                }
            }
        }
        Command::Cad(args) => match args.action {
            None => domain_refusal(
                "cad",
                2,
                "missing_subcommand",
                "Give one of: record, self-test.".to_owned(),
                &context,
            ),
            Some(CadAction::SelfTest) => {
                let result = cad_record::self_test();
                let failed = result["failed"].as_array().unwrap();
                let code = i32::from(!failed.is_empty());
                let body = make_envelope(
                    Some("cad self-test"),
                    json!({"self_test":result}).as_object().unwrap().clone(),
                    code,
                    (code != 0).then(|| ErrorObject {
                        code: "self_test_failed".to_owned(),
                        message: format!("{} recorder checks failed", failed.len()),
                        field: None,
                        hint: Some("Inspect self_test.failed.".to_owned()),
                    }),
                    Vec::new(),
                    &context,
                );
                println!("{body}");
                std::process::exit(code);
            }
            Some(CadAction::Record(args)) => {
                let CadRecordArgs {
                    project,
                    part,
                    source,
                    brief,
                    toolchain_json,
                    toolchain_source,
                    export_check,
                    printability,
                    measure,
                    criteria,
                    parameters_json,
                    objects,
                    notes,
                    validate_passed,
                    replace,
                    dry_run,
                    validate_doc,
                } = *args;
                let root = repository::root().unwrap_or_else(|error| {
                    domain_refusal(
                        "cad record",
                        error.exit_code,
                        error.code,
                        error.message,
                        &context,
                    )
                });
                let namespace = threedp_rs::machine::MachineContext::from_process(&root)
                    .project_base()
                    .parent()
                    .map(std::path::Path::to_path_buf)
                    .unwrap_or(root);
                let options = RecordOptions {
                    project,
                    part,
                    source,
                    project_namespace: namespace,
                    brief,
                    toolchain_json,
                    toolchain_source,
                    export_check,
                    printability,
                    measure,
                    criteria,
                    parameters_json,
                    objects,
                    notes,
                    validate_passed,
                    replace,
                    dry_run,
                    validate_doc,
                };
                let result = cad_record::record(&options).unwrap_or_else(|error| {
                    domain_refusal(
                        "cad record",
                        error.exit_code,
                        error.code,
                        error.message,
                        &context,
                    )
                });
                let body = make_envelope(
                    Some("cad record"),
                    result.as_object().unwrap().clone(),
                    0,
                    None,
                    Vec::new(),
                    &context,
                );
                println!("{body}");
            }
        },
        Command::Brief(args) => match args.action {
            Some(BriefAction::Init {
                name,
                intent,
                refs,
                route,
                base,
            }) => {
                let base = match base {
                    Some(base) => base,
                    None => {
                        let root = repository::root().unwrap_or_else(|error| {
                            domain_refusal(
                                "brief init",
                                error.exit_code,
                                error.code,
                                error.message,
                                &context,
                            )
                        });
                        threedp_rs::machine::MachineContext::from_process(&root).project_base()
                    }
                };
                let options = brief::InitOptions {
                    name,
                    intent,
                    refs,
                    route,
                    base,
                };
                let result = brief::init(&options).unwrap_or_else(|error| {
                    let body = make_envelope(
                        Some("brief init"),
                        Map::new(),
                        error.exit_code,
                        Some(ErrorObject {
                            code: error.code.to_owned(),
                            message: error.message,
                            field: Some(error.field.to_owned()),
                            hint: Some(
                                "Change the named argument and run the command again.".to_owned(),
                            ),
                        }),
                        Vec::new(),
                        &context,
                    );
                    println!("{body}");
                    std::process::exit(error.exit_code);
                });
                let body = make_envelope(
                    Some("brief init"),
                    result.as_object().unwrap().clone(),
                    0,
                    None,
                    Vec::new(),
                    &context,
                );
                println!("{body}");
            }
            Some(BriefAction::Validate {
                document,
                require_artifacts,
                strict,
            }) => {
                let checked = docs_brief::validate(&document, require_artifacts).unwrap_or_else(|error| {
                    let body = make_envelope(Some("brief validate"), Map::new(), error.exit_code,
                        Some(ErrorObject {code:error.code,message:error.message,field:Some(error.field),hint:Some("The field is a JSON path into the document; fix that field and re-run. Nothing was written.".to_owned())}),
                        Vec::new(), &context);
                    println!("{body}"); std::process::exit(error.exit_code);
                });
                let unmet = checked
                    .gates
                    .iter()
                    .filter(|g| g["ok"] == false)
                    .map(|g| g["id"].clone())
                    .collect::<Vec<_>>();
                let code = i32::from(strict && !unmet.is_empty());
                let payload = json!({"document":"3dp/brief/1","source":checked.source,"records":1,"gates":checked.gates,"gates_unmet":unmet,"artifacts_unresolved":checked.unresolved});
                let body = make_envelope(Some("brief validate"), payload.as_object().unwrap().clone(), code,
                    (code != 0).then(|| ErrorObject {code:"gates_unmet".to_owned(),message:format!("The document is structurally valid and {} gate(s) are unmet: {}",unmet.len(),unmet.iter().map(|v| v.as_str().unwrap()).collect::<Vec<_>>().join(", ")),field:None,hint:Some("Each unmet gate in `gates` carries its own reason. Fill the document in; --strict is what makes an unmet gate an exit code.".to_owned())}),Vec::new(),&context);
                println!("{body}");
                std::process::exit(code);
            }
            None => domain_refusal_hinted(
                "brief",
                2,
                "missing_subcommand",
                "Give one of: init, validate.".to_owned(),
                Some("Run brief init --help or brief validate --help.".to_owned()),
                &context,
            ),
        },
        Command::PathView(args) => {
            let root = repository::root().unwrap_or_else(|error| {
                domain_refusal(
                    "path-view",
                    error.exit_code,
                    error.code,
                    error.message,
                    &context,
                )
            });
            let options = path_view::Options {
                gcode: args.gcode,
                output: args.output,
                after: args.after,
                report: args.report,
                after_report: args.after_report,
            };
            let result = path_view::build(&options, &root).unwrap_or_else(|error| {
                domain_refusal(
                    "path-view",
                    error.exit_code,
                    error.code,
                    error.message,
                    &context,
                )
            });
            manufacturing_result("path-view", result, 0, None, &context);
        }
        Command::PrintIntel {
            source,
            context: input,
        } => {
            let result = print_intel::analyse_with_context(&source, input.as_deref())
                .unwrap_or_else(|error| {
                    domain_refusal(
                        "print-intel",
                        error.exit_code,
                        error.code,
                        error.message,
                        &context,
                    )
                });
            manufacturing_result("print-intel", result, 0, None, &context);
        }
        Command::RobotDocs { topic } => {
            let root = repository::root().unwrap_or_else(|error| {
                domain_refusal(
                    "robot-docs",
                    error.exit_code,
                    error.code,
                    error.message,
                    &context,
                )
            });
            let docs = robotdocs::run(topic.as_deref(), &root, &bin);
            let recovery = docs
                .recovery
                .into_iter()
                .map(|(argv, effect)| RecoveryAction { argv, effect })
                .collect();
            let body = envelope(EnvelopeInput {
                command: Some("robot-docs"),
                payload: docs.payload.as_object().unwrap().clone(),
                exit_code: docs.code,
                error: docs.error.map(|(code, message, field, hint)| ErrorObject {
                    code,
                    message,
                    field: Some(field),
                    hint: Some(hint),
                }),
                warnings: Vec::new(),
                recovery,
                argv: context.argv,
                recovery_bin: context.bin,
                source_date_epoch: context.epoch,
            })
            .expect("robot-docs envelope");
            println!("{body}");
            std::process::exit(docs.code);
        }
        Command::Triage(args) => {
            let root = repository::root().unwrap_or_else(|error| {
                domain_refusal(
                    "triage",
                    error.exit_code,
                    error.code,
                    error.message,
                    &context,
                )
            });
            let triaged = triage::run(args.project.as_deref(), args.job.as_deref(), &root, &bin);
            let warnings = triaged
                .warnings
                .iter()
                .map(|warning| Warning {
                    code: warning["code"]
                        .as_str()
                        .unwrap_or("triage_warning")
                        .to_owned(),
                    message: warning["message"].as_str().unwrap_or("").to_owned(),
                })
                .collect();
            let body = make_envelope(
                Some("triage"),
                triaged.payload.as_object().unwrap().clone(),
                triaged.code,
                triaged
                    .error
                    .map(|(code, message, field, hint)| ErrorObject {
                        code,
                        message,
                        field: Some(field),
                        hint: Some(hint),
                    }),
                warnings,
                &context,
            );
            println!("{body}");
            std::process::exit(triaged.code);
        }
        Command::OperatingStatus { project } => {
            let root = repository::root().unwrap_or_else(|error| {
                domain_refusal(
                    "operating-status",
                    error.exit_code,
                    error.code,
                    error.message,
                    &context,
                )
            });
            let result = operating::snapshot(project.as_deref(), &root);
            let body = make_envelope(
                Some("operating-status"),
                result.as_object().unwrap().clone(),
                0,
                None,
                Vec::new(),
                &context,
            );
            println!("{body}");
        }
        Command::Gate(args) => match args.action {
            GateAction::MachineRender { request, out_dir } => {
                let name = "gate machine-render";
                let result = threedp_rs::gate_machine::render(&request, &out_dir)
                    .unwrap_or_else(|e| domain_refusal(name, e.exit_code, e.code, e.message, &context));
                if !quiet {
                    eprint!("{}", result["text"].as_str().unwrap_or_default());
                }
                manufacturing_result(name, result, 0, None, &context);
            }
            GateAction::MachineAuthorise { directory, confirmation, by } => {
                let name = "gate machine-authorise";
                let result = threedp_rs::gate_machine::authorise(&directory, confirmation, &by)
                    .unwrap_or_else(|e| domain_refusal(name, e.exit_code, e.code, e.message, &context));
                manufacturing_result(name, result, 0, None, &context);
            }
            GateAction::Render {
                gcode,
                self_test,
                bundle,
                out_dir,
                printer_filename,
                remote_metadata,
                printer_state,
                box_readback,
                rehearsal,
                force,
            } => {
                if self_test {
                    let result = gate_render::self_test();
                    let code = i32::from(!result["failed"].as_array().unwrap().is_empty());
                    let body = make_envelope(
                        Some("gate render"),
                        json!({"self_test":result}).as_object().unwrap().clone(),
                        code,
                        (code != 0).then(|| ErrorObject {
                            code: "self_test_failed".to_owned(),
                            message: "The offline print gate self-test failed.".to_owned(),
                            field: None,
                            hint: None,
                        }),
                        Vec::new(),
                        &context,
                    );
                    println!("{body}");
                    std::process::exit(code);
                }
                let gcode = gcode.unwrap_or_else(|| {
                    let body = make_envelope(
                        Some("gate render"), Map::new(), 2,
                        Some(ErrorObject {code:"missing_input".to_owned(),message:"give one G-code file".to_owned(),field:Some("gcode".to_owned()),hint:Some("Run 3dp gate render PATH/plate_1.gcode; the slice bundle is read from summary.json beside it unless --bundle names another.".to_owned())}),
                        Vec::new(), &context,
                    );
                    println!("{body}");
                    std::process::exit(2);
                });
                let options = RenderOptions {
                    gcode,
                    bundle,
                    out_dir,
                    printer_filename,
                    remote_metadata,
                    printer_state,
                    box_readback,
                    rehearsal,
                    force,
                };
                let rendered = gate_render::render(&options).unwrap_or_else(|error| {
                    domain_refusal(
                        "gate render",
                        error.exit_code,
                        error.code,
                        error.message,
                        &context,
                    )
                });
                if !quiet {
                    eprintln!(
                        "{}\nwritten: {}",
                        rendered.text,
                        rendered.payload["rendered"]["path"].as_str().unwrap_or("")
                    );
                    if let Some(draft) = rendered.payload["draft"]["path"].as_str() {
                        eprintln!("draft  : {draft}");
                    }
                }
                let unmet = rendered.payload["gates_unmet"].as_array().unwrap();
                let code = i32::from(!unmet.is_empty());
                let body = make_envelope(
                    Some("gate render"), rendered.payload.as_object().unwrap().clone(), code,
                    (code != 0).then(|| ErrorObject {
                        code:"gate_blocked".to_owned(),
                        message:format!("At least one row of the rendered gate is UNMET: {}",unmet.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", ")),
                        field:None,
                        hint:Some("Clear the named rows and render again; a blocked gate is never answered, and no authorisation was drafted for it.".to_owned()),
                    }),
                    Vec::new(), &context,
                );
                println!("{body}");
                std::process::exit(code);
            }
            GateAction::Authorise {
                gcode,
                gate,
                confirmation,
                by,
                draft,
                out_dir,
            } => {
                let confirmation = gate_authorise::answer(confirmation, &gate)
                    .unwrap_or_else(|e| domain_refusal("gate authorise", e.exit_code, e.code, e.message, &context));
                let options = AuthoriseOptions {
                    gcode,
                    gate,
                    confirmation,
                    by: by.unwrap_or_else(|| {
                        std::env::var("USER").unwrap_or_else(|_| "unknown".to_owned())
                    }),
                    draft,
                    out_dir,
                };
                let result = gate_authorise::authorise(&options).unwrap_or_else(|error| {
                    domain_refusal(
                        "gate authorise",
                        error.exit_code,
                        error.code,
                        error.message,
                        &context,
                    )
                });
                manufacturing_result("gate authorise", result, 0, None, &context);
            }
        },
        Command::Doc(args) => doc_command(args, &context),
        Command::Patch(args) => patch_command(args, &context),
        Command::Text(args) => text_command(args, &context),
        Command::Colours(args) => colours_command(args, &context),
        Command::Regions(args) => regions_command(args, &context),
        Command::SelectRegion(args) => select_region_command(args, &context),
        Command::RecipeValidate { recipe: path } => {
            let (document, source) = recipe::load(&path).unwrap_or_else(|error| {
                let body = make_envelope(
                    Some("recipe-validate"),
                    Map::new(),
                    error.exit_code,
                    Some(ErrorObject {
                        code: error.code.to_owned(),
                        message: error.message,
                        field: error.field,
                        hint: None,
                    }),
                    Vec::new(),
                    &context,
                );
                println!("{body}");
                std::process::exit(error.exit_code);
            });
            let payload = json!({"recipe":document,"source":source});
            let body = make_envelope(
                Some("recipe-validate"),
                payload.as_object().unwrap().clone(),
                0,
                None,
                Vec::new(),
                &context,
            );
            println!("{body}");
        }
        Command::SliceNative(args) => {
            let options = threedp_rs::native_slice::RunOptions {
                workspace: args.workspace, plan: args.plan, policy: args.policy,
                reference_gcode: args.reference_gcode,
            };
            let result = if let Some(owner) = args.plate_owner {
                let limits = args.limits.as_ref().map(|path| {
                    threedp_rs::native_slice::read_limits(path)
                }).transpose();
                let resources = args.resources.as_ref().map(|path| {
                    threedp_rs::native_slice::read_reader_resources(path)
                }).transpose();
                limits.and_then(|limits| resources.and_then(|resources| {
                    threedp_rs::native_slice::run_plate(&options, &owner,
                        &limits.unwrap_or_default(), &resources.unwrap_or_default())
                }))
            } else {
                threedp_rs::native_slice::run(&options)
            };
            let outcome = result.unwrap_or_else(|error| {
                let mut payload = Map::new();
                if let Some(path) = error.attempt { payload.insert("attempt".into(), json!(path)); }
                let body = make_envelope(Some("slice-native"), payload, error.exit_code,
                    Some(ErrorObject { code: error.code, message: error.message,
                        field: None, hint: Some(error.hint) }), Vec::new(), &context);
                println!("{body}"); std::process::exit(error.exit_code);
            });
            let error = (outcome.exit_code != 0).then(|| ErrorObject {
                code: "native_gates_pending".into(), message: "Native offline stages completed; the retained qualification gates remain open.".into(),
                field: Some("gates".into()), hint: Some("Inspect the immutable attempt and named gates; use native-package with the selected manifest hash to replay its exact evidence.".into()),
            });
            let body = make_envelope(Some("slice-native"), outcome.payload, outcome.exit_code, error, Vec::new(), &context);
            println!("{body}"); if outcome.exit_code != 0 { std::process::exit(outcome.exit_code); }
        }
        Command::OptimizeNative(args) => {
            let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let triggered = cancel.clone();
            ctrlc::set_handler(move || triggered.store(true, std::sync::atomic::Ordering::Relaxed))
                .unwrap_or_else(|e| domain_refusal("optimize-native", 3, "signal_unavailable", e.to_string(), &context));
            let outcome = threedp_rs::optimization::cli::run(&threedp_rs::optimization::cli::RunOptions {
                directory: args.directory, sha256: args.sha256, policy: args.policy,
                model: args.model, context: args.context, output: args.output,
            }, &cancel).unwrap_or_else(|e| {
                let mut payload = Map::new();
                if let Some(output) = e.output { payload.insert("output".into(), json!(output)); }
                if let Some(partial) = e.partial_report { payload.insert("partial_report".into(), json!(partial)); }
                let body = make_envelope(Some("optimize-native"), payload, e.exit_code,
                    Some(ErrorObject { code: e.code, message: e.message, field: None,
                        hint: Some("Inspect help optimize-native and retained evidence; retry only with explicit bounds and a new output directory.".into()) }), Vec::new(), &context);
                println!("{body}"); std::process::exit(e.exit_code);
            });
            let error = outcome.error.map(|e| ErrorObject { code: e.code, message: e.message,
                field: Some("report".into()), hint: Some("Read the full immutable report for gates, unknowns and every attempt. No selection or print was authorized.".into()) });
            let mut body = make_envelope(Some("optimize-native"), outcome.payload, outcome.exit_code, error, Vec::new(), &context);
            // The published report hash includes observational wall time, even
            // with SOURCE_DATE_EPOCH; source/search/product identities do not.
            body["meta"]["deterministic"] = json!(false);
            println!("{body}"); if outcome.exit_code != 0 { std::process::exit(outcome.exit_code); }
        }
        Command::NativePackage(args) => {
            let limits = args.limits.as_ref().map(|path| {
                threedp_rs::native_slice::read_limits(path).unwrap_or_else(|error| {
                    domain_refusal_hinted("native-package", error.exit_code, &error.code,
                        error.message, Some(error.hint), &context)
                })
            }).unwrap_or_default();
            let resources = args.resources.as_ref().map(|path| {
                threedp_rs::native_slice::read_reader_resources(path).unwrap_or_else(|error| {
                    domain_refusal_hinted("native-package", error.exit_code, &error.code,
                        error.message, Some(error.hint), &context)
                })
            }).unwrap_or_default();
            let inspection = threedp_rs::native_slice::inspect_package_with_resources(&args.directory, &args.sha256,
                &limits, &resources).unwrap_or_else(|error| {
                domain_refusal_hinted("native-package", error.exit_code, &error.code,
                    error.message, Some(error.hint), &context)
            });
            let payload = json!({"native_package":inspection,"scope":"Exact archived-source semantic replay; remaining qualification gates and print authorization are separate."}).as_object().unwrap().clone();
            let body=make_envelope(Some("native-package"),payload,0,None,Vec::new(),&context);
            println!("{body}");
        }
        Command::PlatePlan(args) => {
            let limits = args.limits.as_ref().map(|path| {
                threedp_rs::native_slice::read_limits(path).unwrap_or_else(|error| {
                    domain_refusal_hinted("plate-plan", error.exit_code, &error.code,
                        error.message, Some(error.hint), &context)
                })
            }).unwrap_or_default();
            let resources = args.resources.as_ref().map(|path| {
                threedp_rs::native_slice::read_reader_resources(path).unwrap_or_else(|error| {
                    domain_refusal_hinted("plate-plan", error.exit_code, &error.code,
                        error.message, Some(error.hint), &context)
                })
            }).unwrap_or_default();
            let payload = threedp_rs::native_plate::io::run(&threedp_rs::native_plate::io::PlanOptions {
                request: args.request, output: args.output, limits, resources,
            }).unwrap_or_else(|error| {
                let mut payload = Map::new();
                // The adapter retains this path only after atomic publication.
                // A later durability/deadline failure must expose the complete
                // output so an agent does not retry blindly or lose evidence.
                if let Some(path) = error.attempt { payload.insert("output".into(), json!(path)); }
                let body = make_envelope(Some("plate-plan"), payload, error.exit_code,
                    Some(ErrorObject { code: error.code, message: error.message,
                        field: None, hint: Some(error.hint) }), Vec::new(), &context);
                println!("{body}"); std::process::exit(error.exit_code);
            });
            let body = make_envelope(Some("plate-plan"), payload, 0, None, Vec::new(), &context);
            println!("{body}");
        }
        Command::SlicePlan(args) => {
            let workspace = args
                .workspace
                .or(args.project)
                .expect("clap requires one workspace");
            let payload = manufacturing::run(&manufacturing::PlanOptions {
                workspace,
                request: args.request,
            })
            .unwrap_or_else(|error| {
                domain_refusal_hinted(
                    "slice-plan",
                    error.exit_code,
                    &error.code,
                    error.message,
                    Some(error.hint),
                    &context,
                )
            });
            let body = make_envelope(Some("slice-plan"), payload, 0, None, Vec::new(), &context);
            println!("{body}");
        }
        Command::Capabilities { compact, workflow, available } => {
            let body = make_envelope(
                Some("capabilities"),
                capabilities_payload(compact, workflow.as_deref(), available),
                0,
                None,
                Vec::new(),
                &context,
            );
            write_discovery(&body);
        }
        Command::Help { path } => {
            let payload = help_payload(&path, context.bin).unwrap_or_else(|(names, unknown)| {
                let mut payload = Map::new();
                payload.insert("verbs".to_owned(), json!(names));
                let body = make_envelope(
                    Some("help"),
                    payload,
                    2,
                    Some(ErrorObject {
                        code: "unknown_verb".to_owned(),
                        message: format!("Unknown command or action {unknown:?} in {path:?}."),
                        field: Some(unknown),
                        hint: Some("Check verbs for accepted choices or run recovery[0].argv.".into()),
                    }),
                    Vec::new(),
                    &context,
                );
                write_discovery(&body);
                std::process::exit(2);
            });
            let body = make_envelope(Some("help"), payload, 0, None, Vec::new(), &context);
            write_discovery(&body);
        }
        Command::Fal(args) => {
            let result = match args.action {
                FalAction::Submit { model, request, output, image, image_field, no_store } =>
                    fal::submit(&model, &request, &output, &image, &image_field, no_store),
                FalAction::Status { receipt } => fal::status(&receipt),
                FalAction::Recover { intent, request_id, output } => fal::recover(&intent, &request_id, &output),
                FalAction::Result { receipt, output, field, json_result } => fal::result(&receipt, &output, field.as_deref(), json_result),
            };
            let payload = result.unwrap_or_else(|error| {
                let mut payload = Map::new();
                if let Some(path) = error.output { payload.insert("output".into(), json!(path)); }
                let body = make_envelope(Some("fal"), payload, error.exit_code,
                    Some(ErrorObject { code: error.code, message: error.message, field: None,
                        hint: Some("Inspect the retained attempt and docs/FAL.md; never blindly resubmit an ambiguous request.".into()) }),
                    Vec::new(), &context);
                println!("{body}");
                std::process::exit(error.exit_code);
            });
            let body = make_envelope(Some("fal"), payload.as_object().unwrap().clone(), 0, None, Vec::new(), &context);
            println!("{body}");
        }
        Command::Assess(args) => {
            if args.kind == "cad" {
                let result = assurance::cad_readiness(&args.input);
                let code = i32::from(result["state"] != "pass");
                manufacturing_result("assess", result, code, args.output, &context);
                return;
            }
            if args.kind == "slice" {
                let result = readiness::slice_readiness(&args.input);
                let code = i32::from(result["state"] != "pass");
                manufacturing_result("assess", result, code, args.output, &context);
                return;
            }
            if args.kind != "support" {
                domain_refusal(
                    "assess",
                    2,
                    "invalid_input",
                    "Rust assess currently supports kind=cad, slice or support.".to_owned(),
                    &context,
                );
            }
            let root = repository::root().unwrap_or_else(|error| {
                domain_refusal(
                    "assess",
                    error.exit_code,
                    error.code,
                    error.message,
                    &context,
                )
            });
            let executable = std::env::current_exe().unwrap_or_else(|error| {
                domain_refusal("assess", 3, "missing_runtime", error.to_string(), &context)
            });
            let foundation = foundation::audit(
                &args.input,
                &executable,
                &root.join("profiles/thresholds-default.toml"),
            )
            .unwrap_or_else(|error| domain_refusal("assess", 2, "invalid_input", error, &context));
            let removal = capability::removal_review(args.removal_review.as_deref(), &args.input)
                .unwrap_or_else(|error| capability_refusal(error, &context));
            let code = i32::from(
                foundation["status"] != "pass"
                    || foundation["complete"] != true
                    || removal["state"] != "pass",
            );
            manufacturing_result(
                "assess",
                serde_json::json!({"foundation":foundation,"removal":removal}),
                code,
                args.output,
                &context,
            );
        }
        Command::SliceSelect(args) => {
            let result = readiness::select_cas(&args.gcode, &args.reason, &args.expected_selection)
                .unwrap_or_else(|error| {
                    domain_refusal(
                        "slice-select",
                        error.exit_code,
                        error.code,
                        error.message,
                        &context,
                    )
                });
            manufacturing_result("slice-select", result, 0, None, &context);
        }
        Command::Compare(args) => {
            let result =
                slice_compare::compare(&args.before, &args.after).unwrap_or_else(|error| {
                    domain_refusal("compare", 2, "invalid_input", error, &context)
                });
            manufacturing_result("compare", result, 0, args.output, &context);
        }
        Command::Cost(args) => {
            let request = CostRequest {
                results: args.results,
                baseline: args.baseline,
                rates: Rates {
                    price_per_kg: args.price_per_kg,
                    machine_hourly: args.machine_hourly,
                    labor_hourly: args.labor_hourly,
                    currency: args.currency,
                },
                assembly_minutes: args.assembly_minutes,
                baseline_assembly_minutes: args.baseline_assembly_minutes,
            };
            let (payload, warnings) = match cost::report(&request) {
                Ok(value) => value,
                Err(message) => refusal(Some("cost"), 2, "invalid_cost_input", message, &context),
            };
            let body = make_envelope(
                Some("cost"),
                payload.as_object().unwrap().clone(),
                0,
                None,
                warnings,
                &context,
            );
            if let Some(path) = args.output
                && let Err(error) = write_json(&path, &body)
            {
                if error.kind() == std::io::ErrorKind::AlreadyExists {
                    refusal(
                        Some("cost"),
                        5,
                        "output_exists",
                        "Cost report already exists; choose a new --output path.".to_owned(),
                        &context,
                    );
                }
                refusal(Some("cost"), 2, "os_error", error.to_string(), &context);
            }
            println!("{body}");
        }
        Command::Capability(args) => {
            let (result, output, code) = match args.action {
                CapabilityAction::Init {
                    output,
                    printer,
                    nozzle,
                    material,
                    plate,
                    process,
                } => {
                    let result =
                        capability::template(&printer, nozzle, &material, &plate, &process)
                            .unwrap_or_else(|error| capability_refusal(error, &context));
                    (result, Some(output), 0)
                }
                CapabilityAction::Inspect { profile } => {
                    let result = capability::inspect(&profile)
                        .unwrap_or_else(|error| capability_refusal(error, &context));
                    let code = i32::from(result["complete"] != true);
                    (result, None, code)
                }
                CapabilityAction::Assess {
                    profile,
                    requirements,
                    output,
                } => {
                    let result = capability::assess(&profile, &requirements)
                        .unwrap_or_else(|error| capability_refusal(error, &context));
                    let code = i32::from(result["ready"] != true);
                    (result, output, code)
                }
            };
            manufacturing_result("capability", result, code, output, &context);
        }
        Command::Colour(args) => {
            let (result, output, code) = match args.action {
                ColourAction::Plan {
                    gcode,
                    first,
                    second,
                    change_z,
                    output,
                } => {
                    let result =
                        colour::plan(&gcode, &first, &second, change_z).unwrap_or_else(|error| {
                            domain_refusal(
                                "colour",
                                error.exit_code,
                                error.code,
                                error.message,
                                &context,
                            )
                        });
                    (result, Some(output), 0)
                }
                ColourAction::Check {
                    gcode,
                    plan,
                    output,
                } => {
                    let result = colour::check(&gcode, &plan).unwrap_or_else(|error| {
                        domain_refusal(
                            "colour",
                            error.exit_code,
                            error.code,
                            error.message,
                            &context,
                        )
                    });
                    let code = i32::from(result["layout_passed"] != true);
                    (result, output, code)
                }
            };
            manufacturing_result("colour", result, code, output, &context);
        }
        Command::Viewer(args) => {
            let result = viewer::build(&args.spec, &args.output).unwrap_or_else(|error| {
                let output_exists =
                    error.code == "os_error" && error.message == args.output.display().to_string();
                domain_refusal_hinted(
                    "viewer",
                    error.exit_code,
                    error.code,
                    error.message,
                    if output_exists {
                        Some("Check the path argument: the path this command was given".to_owned())
                    } else if error.code == "artifact_changed" {
                        Some(
                            "Import the changed file as a new job; old checks cannot be reused."
                                .to_owned(),
                        )
                    } else {
                        None
                    },
                    &context,
                )
            });
            let body = make_envelope(
                Some("viewer"),
                result.as_object().unwrap().clone(),
                0,
                None,
                Vec::new(),
                &context,
            );
            println!("{body}");
        }
        Command::ProjectView(args) => {
            let options = project_view::Options {
                project: args.project,
                concepts: args.concepts,
                design: args.design,
                simulation: args.simulation,
                renders: args.renders,
                force: args.force,
            };
            let result = project_view::build(&options).unwrap_or_else(|error| {
                domain_refusal(
                    "project-view",
                    error.exit_code,
                    error.code,
                    error.message,
                    &context,
                )
            });
            manufacturing_result("project-view", result, 0, None, &context);
        }
        Command::PackageValidate { directory } => {
            let result = package::validate(&directory).unwrap_or_else(|error| {
                domain_refusal_hinted(
                    "package-validate",
                    error.exit_code,
                    error.code,
                    error.message,
                    if error.code == "artifact_changed" {
                        Some(
                            "Import the changed file as a new job; old checks cannot be reused."
                                .to_owned(),
                        )
                    } else {
                        None
                    },
                    &context,
                )
            });
            let mut payload = result.as_object().unwrap().clone();
            for key in ["schema", "command", "ok"] {
                payload.remove(key);
            }
            let body = make_envelope(
                Some("package-validate"),
                payload,
                0,
                None,
                Vec::new(),
                &context,
            );
            println!("{body}");
        }
        Command::Select(args) => {
            let (root, _) = jobs::load(&args.job)
                .unwrap_or_else(|error| job_refusal("select", error, &context));
            let _lock = JobLock::acquire(&root)
                .unwrap_or_else(|error| attempt_io_refusal("select", error, &context));
            let current =
                jobs::current(&root).unwrap_or_else(|error| job_refusal("select", error, &context));
            let selected_candidate = serde_json::json!({
                "id":current["id"],
                "mesh":current["mesh"]
            });
            let parameters = serde_json::json!({"version":false,"attempt":args.attempt});
            let attempt = Attempt::begin(&root, "select", parameters)
                .unwrap_or_else(|error| attempt_io_refusal("select", error, &context));
            let attempt_directory = attempt.path.display().to_string();
            let attempt_id = attempt
                .path
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned();
            let mut domain_failure = None;
            let selected = attempt.run(|_, record| {
                record["selected_candidate"] = selected_candidate;
                let candidate = jobs::candidate_by_id(&root, &args.attempt).map_err(|error| {
                    let failure = AttemptFailure::new(error.code, &error.message);
                    domain_failure = Some(error);
                    failure
                })?;
                record["candidate"] = candidate.clone();
                record["ok"] = Value::Bool(true);
                Ok(candidate)
            });
            let selected = match selected {
                Ok(value) => value,
                Err(error) => {
                    let (code, error_code, message) = if let Some(failure) = domain_failure {
                        (failure.exit_code, failure.code.to_owned(), failure.message)
                    } else {
                        (2, error.code, error.message)
                    };
                    attempt_refusal(
                        "select",
                        Value::String(attempt_directory),
                        code,
                        ErrorObject {
                            code: error_code,
                            message,
                            field: None,
                            hint: None,
                        },
                        &context,
                    )
                }
            };
            let payload = serde_json::json!({
                "job":root,
                "attempt":attempt_id,
                "candidate":status::compact(&selected)
            });
            let body = make_envelope(
                Some("select"),
                payload.as_object().unwrap().clone(),
                0,
                None,
                Vec::new(),
                &context,
            );
            println!("{body}");
        }
        Command::Status(args) => {
            let result =
                status::report(&args.job, args.history, args.limit).unwrap_or_else(|error| {
                    domain_refusal(
                        "status",
                        error.exit_code,
                        error.code,
                        error.message,
                        &context,
                    )
                });
            let body = make_envelope(
                Some("status"),
                result.as_object().unwrap().clone(),
                0,
                None,
                Vec::new(),
                &context,
            );
            println!("{body}");
        }
        Command::Guide { job } => {
            let result = status::guide(&job, &recovery_bin()).unwrap_or_else(|error| {
                domain_refusal(
                    "guide",
                    error.exit_code,
                    error.code,
                    error.message,
                    &context,
                )
            });
            let body = make_envelope(
                Some("guide"),
                result.as_object().unwrap().clone(),
                0,
                None,
                Vec::new(),
                &context,
            );
            println!("{body}");
        }
        Command::Accept(args) => {
            let (root, spec) = jobs::load(&args.job)
                .unwrap_or_else(|error| job_refusal("accept", error, &context));
            let _lock = JobLock::acquire(&root)
                .unwrap_or_else(|error| attempt_io_refusal("accept", error, &context));
            let history =
                jobs::records(&root).unwrap_or_else(|error| job_refusal("accept", error, &context));
            let spec = jobs::effective_spec(&spec, &history)
                .unwrap_or_else(|error| job_refusal("accept", error, &context));
            let current =
                jobs::current(&root).unwrap_or_else(|error| job_refusal("accept", error, &context));
            let regions = status::latest_colours(&history, &current).unwrap_or_else(|error| {
                domain_refusal(
                    "accept",
                    error.exit_code,
                    error.code,
                    error.message,
                    &context,
                )
            });
            let parameters =
                serde_json::json!({"version":false,"decision":args.decision.display().to_string()});
            let attempt = Attempt::begin(&root, "accept", parameters)
                .unwrap_or_else(|error| attempt_io_refusal("accept", error, &context));
            let attempt_directory = attempt.path.clone();
            let attempt_id = attempt
                .path
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned();
            let mut operation_failure: Option<(i32, String, String)> = None;
            let result = attempt.run(|directory, record| {
                record["selected_candidate"] =
                    serde_json::json!({"id":current["id"],"mesh":current["mesh"]});
                let (request, source) =
                    decision::validate_request(&args.decision).map_err(|error| {
                        operation_failure = Some((
                            error.exit_code,
                            error.code.to_owned(),
                            error.message.clone(),
                        ));
                        AttemptFailure::new(error.code, error.message)
                    })?;
                record["decision_scope"] = request["scope"].clone();
                let sliced = if request["scope"] == "manufacturing" {
                    status::latest_slice(&history, &current, regions.as_ref()).map_err(|error| {
                        operation_failure = Some((
                            error.exit_code,
                            error.code.to_owned(),
                            error.message.clone(),
                        ));
                        AttemptFailure::new(error.code, error.message)
                    })?
                } else {
                    None
                };
                let item = decision::decide_validated(
                    (&request, &source),
                    &spec,
                    &current,
                    regions.as_ref(),
                    &history,
                    sliced.as_ref(),
                    directory,
                )
                .map_err(|error| {
                    operation_failure = Some((
                        error.exit_code,
                        error.code.to_owned(),
                        error.message.clone(),
                    ));
                    AttemptFailure::new(error.code, error.message)
                })?;
                let item = serde_json::to_value(item).unwrap();
                record["decision"] = item.clone();
                record["ok"] = Value::Bool(true);
                Ok(item)
            });
            let item = match result {
                Ok(item) => item,
                Err(error) => {
                    let (code, error_code, message) =
                        operation_failure.unwrap_or((2, error.code, error.message));
                    attempt_refusal("accept", json_path(&attempt_directory), code, ErrorObject{
                        code:error_code.clone(),message,field:None,
                        hint:(error_code=="acceptance_blocked").then(||"Record rejection/unchecked or resolve the listed evidence gaps.".to_owned())
                    },&context)
                }
            };
            let payload = serde_json::json!({"job":root,"attempt":attempt_id,"decision":item});
            let body = make_envelope(
                Some("accept"),
                payload.as_object().unwrap().clone(),
                0,
                None,
                Vec::new(),
                &context,
            );
            println!("{body}");
        }
        Command::Import(args) => {
            let mut references = BTreeMap::new();
            for (name, value) in [
                ("front", args.front),
                ("back", args.back),
                ("left", args.left),
                ("right", args.right),
            ] {
                if let Some(path) = value {
                    references.insert(name.to_owned(), path);
                }
            }
            let options = ImportOptions {
                job: args.job,
                mesh: args.mesh,
                from_generation: args.from_generation,
                colour_source: args.colour_source,
                recipe: args.recipe,
                height_mm: args.height_mm,
                palette: args.palette,
                references,
            };
            let result = r#import::run(&options).unwrap_or_else(|error| {
                let mut payload = Map::new();
                if let Some(path) = error.attempt_directory {
                    payload.insert("attempt_directory".to_owned(), json_path(&path));
                }
                let body = make_envelope(
                    Some("import"),
                    payload,
                    error.exit_code,
                    Some(ErrorObject {
                        code: error.code,
                        message: error.message,
                        field: None,
                        hint: None,
                    }),
                    Vec::new(),
                    &context,
                );
                println!("{body}");
                std::process::exit(error.exit_code);
            });
            let body = make_envelope(
                Some("import"),
                result.as_object().unwrap().clone(),
                0,
                None,
                Vec::new(),
                &context,
            );
            println!("{body}");
        }
        Command::Inspect { job } => {
            let (root, spec) =
                jobs::load(&job).unwrap_or_else(|error| job_refusal("inspect", error, &context));
            let _lock = JobLock::acquire(&root)
                .unwrap_or_else(|error| attempt_io_refusal("inspect", error, &context));
            let current = jobs::current(&root)
                .unwrap_or_else(|error| job_refusal("inspect", error, &context));
            let height = spec["height_mm"].as_f64().unwrap_or_else(|| {
                domain_refusal(
                    "inspect",
                    2,
                    "invalid_job",
                    "Job height_mm is missing or invalid.".to_owned(),
                    &context,
                )
            });
            let attempt = Attempt::begin(&root, "inspect", serde_json::json!({"version":false}))
                .unwrap_or_else(|error| attempt_io_refusal("inspect", error, &context));
            let attempt_directory = attempt.path.clone();
            let attempt_id = attempt
                .path
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned();
            let mut geometry_failure = None;
            let result = attempt.run(|directory, record| {
                record["selected_candidate"] = serde_json::json!({
                    "id":current["id"],"mesh":current["mesh"]
                });
                let checked = geometry::inspect(&current, height, directory).map_err(|error| {
                    let failure = AttemptFailure::new(error.code, &error.message);
                    geometry_failure = Some(error);
                    failure
                })?;
                record["candidate"] = checked.clone();
                record["ok"] = serde_json::json!(checked["checks_passed"] == true);
                Ok(checked)
            });
            let checked = match result {
                Ok(value) => value,
                Err(error) => {
                    let (code, error_code, message) = if let Some(geometry) = geometry_failure {
                        (
                            geometry.exit_code,
                            geometry.code.to_owned(),
                            geometry.message,
                        )
                    } else {
                        (2, error.code, error.message)
                    };
                    attempt_refusal(
                        "inspect",
                        json_path(&attempt_directory),
                        code,
                        ErrorObject {
                            code: error_code,
                            message,
                            field: None,
                            hint: None,
                        },
                        &context,
                    )
                }
            };
            let code = i32::from(checked["checks_passed"] != true);
            let mut payload = Map::new();
            payload.insert("job".to_owned(), json_path(&root));
            payload.insert("attempt".to_owned(), Value::String(attempt_id));
            payload.insert("candidate".to_owned(), status::compact(&checked));
            let body = make_envelope(
                Some("inspect"),
                payload,
                code,
                if code == 0 {
                    None
                } else {
                    Some(ErrorObject {
                    code:"gate_failed".to_owned(),
                    message:"The operation ran and its evidence did not meet the gate; this envelope carries the checks that failed.".to_owned(),
                    field:None,
                    hint:Some("Read the checks in this envelope; 3dp status JOB --history lists the attempt directory holding the full evidence.".to_owned()),
                })
                },
                Vec::new(),
                &context,
            );
            println!("{body}");
            std::process::exit(code);
        }
        Command::Slice(args) => {
            if args.self_test {
                let self_test = engineered_slice::self_test();
                let failed = self_test["failed"]
                    .as_array()
                    .is_some_and(|items| !items.is_empty());
                let mut payload = Map::new();
                payload.insert("self_test".to_owned(), self_test);
                let body = make_envelope(
                    Some("slice"),
                    payload,
                    i32::from(failed),
                    failed.then(|| ErrorObject {
                        code: "self_test_failed".to_owned(),
                        message: "Engineered slice self-test failed.".to_owned(),
                        field: None,
                        hint: Some(
                            "The native slice normalizer or gate checks need repair.".to_owned(),
                        ),
                    }),
                    Vec::new(),
                    &context,
                );
                println!("{body}");
                std::process::exit(i32::from(failed));
            }
            let engineered_flag = args.project.is_some()
                || args.model.is_some()
                || args.label.is_some()
                || args.route.is_some()
                || args.config.is_some()
                || args.process.is_some()
                || args.filaments.is_some()
                || args.machine.is_some()
                || args.filament_ids.is_some()
                || args.preserve_assembly
                || args.override_instruction.is_some()
                || args.verify_asset
                || args.kernel_dir.is_some()
                || args.validate_doc.is_some();
            if engineered_flag || args.job.is_none() {
                if args.job.is_some() {
                    domain_refusal(
                        "slice",
                        2,
                        "invalid_arguments",
                        "Pass either JOB or --project, not both.".to_owned(),
                        &context,
                    );
                }
                let artwork_flags = [
                    "--recipe",
                    "--expectations",
                    "--toolpath-budget",
                    "--filament",
                    "--use-colours",
                ];
                if context.argv.iter().any(|arg| {
                    artwork_flags
                        .iter()
                        .any(|flag| arg == flag || arg.starts_with(&format!("{flag}=")))
                }) {
                    domain_refusal(
                        "slice",
                        2,
                        "invalid_arguments",
                        "Artwork slice flags cannot be used with --project.".to_owned(),
                        &context,
                    );
                }
                let options = EngineeredSliceOptions {
                    project: args.project,
                    model: args.model,
                    label: args.label,
                    route: args.route,
                    config: args.config,
                    process: args.process,
                    filaments: args.filaments,
                    machine: args.machine,
                    filament_ids: args.filament_ids,
                    preserve_assembly: args.preserve_assembly,
                    override_instruction: args.override_instruction,
                    verify_asset: args.verify_asset,
                    kernel_dir: args.kernel_dir,
                    validate_doc: args.validate_doc,
                    argv: context.argv.to_vec(),
                };
                match engineered_slice::run(&options) {
                    Ok(mut payload) => {
                        discovery::slice_next(&mut payload, context.bin);
                        let mut warnings: Vec<Warning> = payload
                            .get("slicer_warning")
                            .and_then(Value::as_str)
                            .filter(|message| !message.trim().is_empty())
                            .map(|message| Warning {
                                code: "slicer_warning".to_owned(),
                                message: message.to_owned(),
                            })
                            .into_iter()
                            .collect();
                        if let Some(support_warnings) = payload
                            .get("slicer_support_warnings")
                            .and_then(Value::as_array)
                        {
                            for message in support_warnings.iter().filter_map(Value::as_str) {
                                if !warnings
                                    .iter()
                                    .any(|warning| message.contains(&warning.message))
                                {
                                    warnings.push(Warning {
                                        code: "slicer_support_warning".to_owned(),
                                        message: message.to_owned(),
                                    });
                                }
                            }
                        }
                        let body =
                            make_envelope(Some("slice"), payload, 0, None, warnings, &context);
                        println!("{body}");
                    }
                    Err(failure) => {
                        let mut payload = Map::new();
                        if let Some(route) = &options.route {
                            payload.insert(
                                "route".to_owned(),
                                json!(if route == "prusa" {
                                    "prusaslicer"
                                } else {
                                    "qidi_studio"
                                }),
                            );
                        }
                        if let Some(gate) = &failure.gate {
                            payload.insert("failed_gate".to_owned(), json!(gate));
                        }
                        if let Some(directory) = &failure.attempt_directory {
                            payload.insert("attempt_directory".to_owned(), json_path(directory));
                        }
                        let body = make_envelope(
                            Some("slice"),
                            payload,
                            failure.exit_code,
                            Some(ErrorObject {
                                code: failure.code,
                                message: failure.message,
                                field: None,
                                hint: failure.hint,
                            }),
                            Vec::new(),
                            &context,
                        );
                        println!("{body}");
                        std::process::exit(failure.exit_code);
                    }
                }
                return;
            }
            let job = args.job.expect("organic slice has a job");
            let (root, spec) =
                jobs::load(&job).unwrap_or_else(|error| job_refusal("slice", error, &context));
            let _lock = JobLock::acquire(&root)
                .unwrap_or_else(|error| attempt_io_refusal("slice", error, &context));
            let history =
                jobs::records(&root).unwrap_or_else(|error| job_refusal("slice", error, &context));
            let current =
                jobs::current(&root).unwrap_or_else(|error| job_refusal("slice", error, &context));
            let regions = status::latest_colours(&history, &current).unwrap_or_else(|error| {
                domain_refusal(
                    "slice",
                    error.exit_code,
                    error.code,
                    error.message,
                    &context,
                )
            });
            let parameters = serde_json::json!({"version":false,"recipe":args.recipe.as_ref().map(|path|path.display().to_string()),
                "expectations":args.expectations.as_ref().map(|path|path.display().to_string()),
                "toolpath_budget":args.toolpath_budget,"filament":args.filament,"use_colours":args.use_colours});
            let attempt = Attempt::begin(&root, "slice", parameters)
                .unwrap_or_else(|error| attempt_io_refusal("slice", error, &context));
            let attempt_directory = attempt.path.clone();
            let attempt_id = attempt
                .path
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned();
            let options = SliceOptions {
                filament: args.filament,
                use_colours: args.use_colours,
                recipe: args.recipe,
                expectations: args.expectations,
                toolpath_budget: args.toolpath_budget,
            };
            let mut operation_failure = None;
            let result = attempt.run(|directory, record| {
                record["selected_candidate"] =
                    serde_json::json!({"id":current["id"],"mesh":current["mesh"]});
                let sliced = slice::run(&spec, &current, regions.as_ref(), directory, &options)
                    .map_err(|error| {
                        let failure = AttemptFailure::new(&error.code, &error.message);
                        operation_failure = Some(error);
                        failure
                    })?;
                record["slice"] = sliced.clone();
                record["ok"] = serde_json::json!(true);
                Ok(sliced)
            });
            let sliced = match result {
                Ok(value) => value,
                Err(error) => {
                    let failure = operation_failure.unwrap_or(slice::SliceFailure {
                        code: error.code,
                        message: error.message,
                        exit_code: 2,
                        hint: None,
                    });
                    attempt_refusal(
                        "slice",
                        json_path(&attempt_directory),
                        failure.exit_code,
                        ErrorObject {
                            code: failure.code,
                            message: failure.message,
                            field: None,
                            hint: failure.hint,
                        },
                        &context,
                    )
                }
            };
            let mut payload = Map::new();
            payload.insert("job".to_owned(), json_path(&root));
            payload.insert("attempt".to_owned(), Value::String(attempt_id));
            payload.insert("slice".to_owned(), sliced);
            let body = make_envelope(Some("slice"), payload, 0, None, Vec::new(), &context);
            println!("{body}");
        }
        Command::Smooth(args) => {
            let (root, spec) = jobs::load(&args.job)
                .unwrap_or_else(|error| job_refusal("smooth", error, &context));
            let _lock = JobLock::acquire(&root)
                .unwrap_or_else(|error| attempt_io_refusal("smooth", error, &context));
            let current =
                jobs::current(&root).unwrap_or_else(|error| job_refusal("smooth", error, &context));
            let height = spec["height_mm"].as_f64().unwrap_or_else(|| {
                domain_refusal(
                    "smooth",
                    2,
                    "invalid_job",
                    "Job height_mm is missing or invalid.".to_owned(),
                    &context,
                )
            });
            let bounds: [f64; 6] = args.bounds.try_into().unwrap_or_else(|_| {
                domain_refusal(
                    "smooth",
                    2,
                    "invalid_arguments",
                    "--box needs six normalized coordinates.".to_owned(),
                    &context,
                )
            });
            let parameters = serde_json::json!({
                "version":false,
                "box":bounds,
                "iterations":args.iterations,
                "max_move_mm":args.max_move_mm,
                "bed_band_mm":args.bed_band_mm
            });
            let attempt = Attempt::begin(&root, "smooth", parameters)
                .unwrap_or_else(|error| attempt_io_refusal("smooth", error, &context));
            let attempt_directory = attempt.path.clone();
            let attempt_id = attempt
                .path
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned();
            let mut geometry_failure = None;
            let result = attempt.run(|directory, record| {
                record["selected_candidate"] = serde_json::json!({
                    "id":current["id"],"mesh":current["mesh"]
                });
                let checked = geometry::smooth(
                    &current,
                    height,
                    directory,
                    &attempt_id,
                    geometry::SmoothPolicy {
                        bounds,
                        iterations: args.iterations,
                        max_move_mm: args.max_move_mm,
                        bed_band_mm: args.bed_band_mm,
                    },
                )
                .map_err(|error| {
                    let failure = AttemptFailure::new(error.code, &error.message);
                    geometry_failure = Some(error);
                    failure
                })?;
                record["candidate"] = checked.clone();
                record["ok"] = serde_json::json!(checked["checks_passed"] == true);
                Ok(checked)
            });
            let checked = match result {
                Ok(value) => value,
                Err(error) => {
                    let (code, error_code, message) = if let Some(geometry) = geometry_failure {
                        (
                            geometry.exit_code,
                            geometry.code.to_owned(),
                            geometry.message,
                        )
                    } else {
                        (2, error.code, error.message)
                    };
                    attempt_refusal(
                        "smooth",
                        json_path(&attempt_directory),
                        code,
                        ErrorObject {
                            code: error_code,
                            message,
                            field: None,
                            hint: None,
                        },
                        &context,
                    )
                }
            };
            let code = i32::from(checked["checks_passed"] != true);
            let mut payload = Map::new();
            payload.insert("job".to_owned(), json_path(&root));
            payload.insert("attempt".to_owned(), Value::String(attempt_id));
            payload.insert("candidate".to_owned(), status::compact(&checked));
            let body = make_envelope(
                Some("smooth"),
                payload,
                code,
                if code == 0 {
                    None
                } else {
                    Some(ErrorObject {
                    code:"gate_failed".to_owned(),
                    message:"The operation ran and its evidence did not meet the gate; this envelope carries the checks that failed.".to_owned(),
                    field:None,
                    hint:Some("Read the checks in this envelope; 3dp status JOB --history lists the attempt directory holding the full evidence.".to_owned()),
                })
                },
                Vec::new(),
                &context,
            );
            println!("{body}");
            std::process::exit(code);
        }
        Command::Repair(args) => {
            if args.dilation_mm.is_none() && args.recipe.is_none() {
                domain_refusal(
                    "repair",
                    2,
                    "invalid_arguments",
                    "Supply --dilation-mm or --recipe.".to_owned(),
                    &context,
                );
            }
            let (root, spec) = jobs::load(&args.job)
                .unwrap_or_else(|error| job_refusal("repair", error, &context));
            let _lock = JobLock::acquire(&root)
                .unwrap_or_else(|error| attempt_io_refusal("repair", error, &context));
            let current =
                jobs::current(&root).unwrap_or_else(|error| job_refusal("repair", error, &context));
            let height = spec["height_mm"].as_f64().unwrap_or_else(|| {
                domain_refusal(
                    "repair",
                    2,
                    "invalid_job",
                    "Job height_mm is missing or invalid.".to_owned(),
                    &context,
                )
            });
            let policy = geometry::RepairPolicy {
                dilation_mm: args.dilation_mm.unwrap_or(0.0),
                smooth_mm: args.smooth_mm.unwrap_or(0.0),
                pitch_mm: args.pitch_mm,
                remesh_mm: args.remesh_mm,
                closing_steps: args.closing_steps,
                fill_enclosed: args.fill_enclosed,
                components: args.components.clone(),
                floor_mm: args.floor_mm.unwrap_or(0.0),
                rescale_input: args.rescale_input,
                interior: args.interior.clone(),
                offset_mm: args.offset_mm.unwrap_or(0.0),
                fit_height: args.fit_height,
            };
            let parameters = serde_json::json!({
                "version":false,
                "dilation_mm":args.dilation_mm,
                "recipe":args.recipe.as_ref().map(|path|path.display().to_string()),
                "pitch_mm":policy.pitch_mm,
                "smooth_mm":args.smooth_mm.map_or_else(|| serde_json::json!(0), |value| serde_json::json!(value)),
                "closing_steps":policy.closing_steps,
                "interior":policy.interior,
                "offset_mm":args.offset_mm.map_or_else(|| serde_json::json!(0), |value| serde_json::json!(value)),
                "fit_height":policy.fit_height,
                "fill_enclosed":policy.fill_enclosed,
                "components":policy.components,
                "floor_mm":args.floor_mm.map_or_else(|| serde_json::json!(0), |value| serde_json::json!(value)),
                "rescale_input":policy.rescale_input,
                "remesh_mm":policy.remesh_mm,
            });
            let attempt = Attempt::begin(&root, "repair", parameters)
                .unwrap_or_else(|error| attempt_io_refusal("repair", error, &context));
            let attempt_directory = attempt.path.clone();
            let attempt_id = attempt
                .path
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned();
            let mut operation_failure: Option<(i32, String, String, Option<String>)> = None;
            let result = attempt.run(|directory, record| {
                record["selected_candidate"] = serde_json::json!({
                    "id":current["id"],"mesh":current["mesh"]
                });
                let selected_policy = if let Some(path) = &args.recipe {
                    if args.smooth_mm.is_some_and(|value| value != 0.0)
                        || args.pitch_mm != 0.25
                        || args.remesh_mm.is_some()
                        || args.closing_steps != 0
                        || args.fill_enclosed
                        || args.components != "preserve"
                        || args.floor_mm.is_some_and(|value| value != 0.0)
                        || args.rescale_input
                        || args.interior != "surface"
                        || args.offset_mm.is_some_and(|value| value != 0.0)
                        || args.fit_height
                    {
                        operation_failure = Some((
                            2,
                            "recipe_overrides".to_owned(),
                            "Use recipe policies or individual repair options, not both."
                                .to_owned(),
                            None,
                        ));
                        return Err(AttemptFailure::new(
                            "recipe_overrides",
                            "Use recipe policies or individual repair options, not both.",
                        ));
                    }
                    let (intent, binding) = recipe::load(path).map_err(|error| {
                        operation_failure = Some((
                            error.exit_code,
                            error.code.to_owned(),
                            error.message.clone(),
                            error.field.clone(),
                        ));
                        AttemptFailure::new(error.code, error.message)
                    })?;
                    if (intent["size"]["height_mm"].as_f64().unwrap() - height).abs()
                        > intent["size"]["tolerance_mm"].as_f64().unwrap()
                    {
                        let message = "Repair recipe height differs from the job.";
                        operation_failure =
                            Some((2, "recipe_size".to_owned(), message.to_owned(), None));
                        return Err(AttemptFailure::new("recipe_size", message));
                    }
                    record["recipe"] = serde_json::to_value(binding).unwrap();
                    recipe::repair_arguments(&intent)
                } else {
                    policy.clone()
                };
                let checked =
                    geometry::repair(&current, height, directory, &attempt_id, &selected_policy)
                        .map_err(|error| {
                            let failure = AttemptFailure::new(error.code, &error.message);
                            operation_failure =
                                Some((error.exit_code, error.code.to_owned(), error.message, None));
                            failure
                        })?;
                record["candidate"] = checked.clone();
                record["ok"] = serde_json::json!(checked["checks_passed"] == true);
                Ok(checked)
            });
            let checked = match result {
                Ok(value) => value,
                Err(error) => {
                    let (code, error_code, message, field) =
                        if let Some(operation) = operation_failure {
                            operation
                        } else {
                            (2, error.code, error.message, None)
                        };
                    attempt_refusal(
                        "repair",
                        json_path(&attempt_directory),
                        code,
                        ErrorObject {
                            code: error_code,
                            message,
                            field,
                            hint: None,
                        },
                        &context,
                    )
                }
            };
            let code = i32::from(checked["checks_passed"] != true);
            let mut payload = Map::new();
            payload.insert("job".to_owned(), json_path(&root));
            payload.insert("attempt".to_owned(), Value::String(attempt_id));
            payload.insert("candidate".to_owned(), status::compact(&checked));
            let body = make_envelope(
                Some("repair"),
                payload,
                code,
                if code == 0 {
                    None
                } else {
                    Some(ErrorObject {
                    code:"gate_failed".to_owned(),
                    message:"The operation ran and its evidence did not meet the gate; this envelope carries the checks that failed.".to_owned(),
                    field:None,
                    hint:Some("Read the checks in this envelope; 3dp status JOB --history lists the attempt directory holding the full evidence.".to_owned()),
                })
                },
                Vec::new(),
                &context,
            );
            println!("{body}");
            std::process::exit(code);
        }
    }
}

fn json_path(path: &std::path::Path) -> Value {
    Value::String(path.display().to_string())
}
