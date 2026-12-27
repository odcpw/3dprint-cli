# Assessment mode

Load for this task only. Shared design reasoning lives in the product and engineering references; commands below preserve the existing CLI contracts. Dated observations retain their original scope.

For a physical product, review intended experience, overall composition and practical construction alongside shape, materials and manufacturing. Use assembled views and retained requirements. Aesthetic judgment or nominal checks do not establish physical success.
# 3D model assessment for printing

Assess an exact candidate at an exact physical size and print recipe. A closed mesh,
successful slice, valid package, high triangle count or recognisable subject does not
establish likeness, colour fidelity, support removability or physical strength.

Use two distinct passes:

1. **Early triage** decides whether this candidate deserves repair work.
2. **Final acceptance** binds the exact geometry, colours and recipe and decides the
   `shape`, `materials` and `manufacturing` scopes.

Do not average failures into an overall score. Use only `accepted`, `rejected` or
`unchecked`.

## Bind the evidence

For early triage, identify at least:

- the original artwork and intended object;
- which candidate stage is shown;
- intended physical dimensions;
- visible views and obvious camera, framing, lighting or colour confounders;
- the few features whose loss would make the object wrong.

For final acceptance, additionally bind the candidate, recipe, units, dimensions,
references, cameras where known, colour-region artifact and exact slice to immutable
paths, hashes or the workbench's existing artifact records.

Reuse still-valid checks bound to the same candidate and recipe; do not repeat completed
inspection merely because a new reviewer arrived. Distinguish supplied reports from
checks you actually reran.

State exactly which images were inspected and which expected views are absent. Do not
infer hidden topology, physical strength or a missing back view from a front render.

Keep these separate:

- **design palette:** the intended editable colours;
- **delivery mapping:** the filaments and tool changes used for this print;
- **appearance evidence:** what the current candidate actually assigns and slices.

A monochrome first delivery does not erase the design palette.

## Declare protected features before judging or repairing

Name concrete features, not broad categories. Examples include:

- outer silhouette and major proportions;
- face, expression, eyes, hands or characteristic object;
- exact text and stroke attachment;
- controlled openings, rim, cavity and junction layout;
- round versus flat strands;
- fold crests, relief and deliberate surface texture;
- colour boundaries and small regions;
- bed interface, functional opening or assembly contact.

Record the priority views and whether the requirement is faithful reconstruction or an
explicitly permitted design adaptation.

## Early triage

Compare the artwork with the earliest retained raw geometry using neutral geometry
renders. Route the candidate before running broad repair:

| Observation | Route |
|---|---|
| Raw geometry already satisfies the defining shape features | Inspect raw geometry, reusing current checks; slice when input requirements permit. Repair only diagnosed defects. |
| Shape is good and the manufacturing defect is local and identified | Use a bounded local topology repair. |
| One exact or round feature is wrong but the surrounding design is good | Use editable curves, primitives or a local solid patch. |
| Main silhouette, expression, opening layout or surface organization is wrong | Inspect earlier generation stages, then regenerate or change representation/reference/engine. |
| Evidence is missing or views conflict | Mark the affected scope unchecked and obtain resolving evidence. |

An obvious visual failure may be rejected immediately. Missing final bindings do not
justify spending repair effort on it.

## Locate the earliest observed loss

Use the available sequence:

`artwork -> conditioned references -> decoded surface/checkpoint -> normalized export
-> repair/construction -> colour regions -> sliced project`

Render adjacent stages with the same transform, camera, framing, material and lighting
where possible. A normalized export is not automatically the decoded checkpoint.

Report the earliest stage at which the defect is visible. When an intermediate stage is
missing, say “at or before” the earliest observed stage. Do not attribute a loss to the
generator when export or normalization has not been excluded.

Mesh-to-mesh distance is a change measure, not artwork likeness.

## Assess shape

Judge shape independently of colours and manufacturing.

Inspect, as applicable:

1. silhouette and proportions;
2. negative spaces, openings and their ordered layout;
3. semantic features such as expression, hands, held objects and literal spelling;
4. major junctions and attachment;
5. surface character: smooth membrane, sharp crease, relief, fold or intentional texture;
6. local detail at the final physical scale.

Use matched cameras for overlays or measurements. When artwork cameras are uncalibrated,
compare identifiable features qualitatively and record the confounder; do not invent
pixel distances.

A single view cannot establish depth or topology. Smooth shading cannot excuse angular
geometry, and glossy materials cannot prove surface quality.

Uniform enlargement may make a feature printable, but it does not restore missing
geometry or alter relative faceting.

## Choose the lowest-effort correction that can preserve the design

Prioritise visual fidelity first, then active agent effort. A cheap operation that cannot
recover the missing design is not efficient.

### Preserve good raw geometry

Read current independent geometry checks before changing it; run missing or stale checks.
Repair only the diagnosed defect. A visually promising raw mesh may already have failed
geometry gates: locate those defects rather than treating raw appearance as slice readiness.

Suitable local operations include:

- welding or border stitching for duplicated coincident seams;
- filling one unintended boundary loop;
- resolving one selected self-intersection;
- constrained local remeshing or fairing;
- a local boolean patch.

Use a hash-bound face or vertex selection, pin its boundary and protect named feature
edges and vertices. Declare:

- the permitted operation;
- maximum local displacement in millimetres;
- protected loops and openings;
- allowed added or removed volume when the input bounds a valid solid; otherwise use
  explicit surface-removal and displacement limits, not a spurious signed-volume budget;
- active effort and operation budget.

After repair, verify that geometry outside the selected patch is unchanged, the named
defect is resolved, protected features remain, and no new intersections or thin spots
were introduced.

Whole-object reconstruction, dilation, offsetting or smoothing is not default preparation.
If diffuse defects justify it, test the smallest effective parameters against protected
features, all-axis dimensions and displacement limits. Reject unacceptable collateral
change; a global method that demonstrably stays within the brief needs no special exception.
A normalized selection box does not itself protect a crease, eye or opening: verify what
the chosen tool actually pins. For topology-changing edits, compare the retained exterior
surface and boundary geometry; renumbered vertices alone are not movement.

For implicit reconstruction, test whether the source supports the chosen inside/outside
estimator. An open raw surface can create scan-line shelves or internal slabs despite
retaining useful visual detail. Preserve it as evidence; do not assume it is the better
solid reconstruction input.

Report topology loss alongside smoothing benefit: boundary edges, edges incident to more
than two faces, components and Euler characteristic. Interpret genus only for verified
closed orientable components. A net loss of handles does not identify which artwork
openings were lost; inspect their location and shape. Volume retention does not protect
openings, and a globally smoother surface can have a thinner local minimum.

Compare a costly correction with one cheap existing method when the choice matters.
Measure kernel time separately from inspection, rendering and agent effort; one successful
case does not establish a general speed or quality advantage. Keep candidates that fail
likeness as explicit negative evidence even when geometry checks pass.

### Reconstruct exact local features deterministically

Prefer a source vector, suitable font, editable curve or fitted primitive for:

- exact lettering;
- circular or elliptical eyes and pupils;
- regular rims, holes and bands;
- a small number of explicit round strands.

Retain editable sources. Verify attachment, clearance, minimum diameter and sliced
survival. Use the smallest clearance volume that removes the defective source feature;
a broad box or plate is a design adaptation unless the artwork contains it.

Do not describe manually authored control points as automatic image-to-curve extraction.
Do not assume automatic spline extraction will work. If no matching vector/font exists,
record the manual effort or request vector artwork.

### Route globally wrong raw geometry away from repair

When the defining geometry is absent, compare at most one well-formed next hypothesis at
a time:

- corrected or more consistent reference views;
- a different conditioning representation;
- a different generation engine;
- an explicit curve, primitive or implicit-surface representation.

Evaluate raw outputs before repair. A one-object paired A/B is sufficient when it resolves
the decision. Expand a benchmark only when the additional cases distinguish two
plausible routes rather than merely accumulating examples.

### Stop on an infeasible scale conflict

Measure protected strands, gaps, relief, attachment sections and colour features at the
final size against the active process profile.

If minimum printable size and the required opening, silhouette or expression cannot both
be retained, stop. Report a justified enlargement or the proposed adaptation. Sampled inward ray chords
are not a proof of wall thickness everywhere; inspect a failing measurement and its
coverage before choosing a correction. Track every dimension, not only the fitted height. Never
lower a gate solely to keep a candidate alive.

### Stop on poor quality-to-effort return

Use qualitative cost classes:

- **S:** existing artifact, parameter or local operation;
- **M:** bounded kernel/selection change or one alternate generation workflow;
- **L:** new representation, optimizer or substantial bespoke modelling.

Stop when the declared budget is spent, a protected feature is damaged, or the next edit
cannot produce a decisive improvement. Preserve the original candidate and all branches.

Record active agent work, GPU generations, geometry operations and manual paths/regions
separately from review and packaging attempts.

## Assess materials

Use unlit or flat-colour renders in addition to geometry renders. Check:

- named editable regions;
- intended palette values;
- geometry-to-region correspondence;
- exact eye, text and small-detail boundaries;
- cross-view consistency;
- unresolved or unseen faces;
- delivery mapping and available tool capacity.

A desired boundary finer than the existing triangle layout may require local subdivision
or an explicit part/region boundary. Recolouring whole faces cannot draw an arbitrary
sub-triangle edge.

Nearest-surface colour transfer is evidence, not proof of visible correspondence.
Prefer calibrated visibility-aware projection or explicit selections. If cameras cannot
be registered or views disagree, leave those regions unresolved rather than guessing.

Confirm that required regions cause extrusion in the model toolpaths. Purge-tower tool
use does not prove that the object contains the colour.

A faithful shape with one bleeding colour boundary retains shape acceptance and rejects
materials; it does not require regeneration.

## Assess manufacturing

Use the exact candidate and recipe. Reopen exported files independently and check:

- units, orientation and final dimensions;
- connected components, boundaries, degeneracies and intersections;
- local wall, strand, relief, gap and attachment sizes;
- intended cavities and openings;
- bed contact and assembly clearances;
- sliced feature survival and actual model extrusion;
- bridges, islands and orientation;
- supports, contact surfaces, accessibility and removal path;
- likely support scars on protected visible surfaces.

For openwork or cavities, a generated support is not acceptable when it cannot be reached
and removed. Print time is secondary to feature survival and support access.

Check base stability and relevant functional openings when the object's intended use
requires them; a closed mesh alone is not evidence that a vessel holds water.

An offline manufacturing acceptance is valid without a physical print when the exact
export and recipe-specific slice pass the applicable checks. State separately that
physical surface quality, dimensional accuracy, support removal and functional behaviour
remain unverified.

## Structural analysis is conditional

Do not add simulation merely because a model will be printed.

Use structural analysis only when a stated load, support condition, deformation or
failure concern can change a design decision. Bind units, material/process data, print
orientation, perimeter/infill representation and the applicable constitutive regime.

Separate:

- numerical verification of the solver;
- assumptions about printed material and process;
- empirical validation on specimens or parts.

A small-strain elastic result alone does not validate layer fracture, yielding, creep,
buckling, large deflection or printing-induced warping.

## Issue scoped verdicts

Use only:

- `shape`
- `materials`
- `manufacturing`

Each receives `accepted`, `rejected` or `unchecked`, plus decisive evidence and the
smallest resolving action.

Reject a scope when a required feature fails. Use unchecked when decisive evidence is
absent or confounded. Do not accept with an unresolved required feature.

A human may explicitly accept a design adaptation. Record it as an adaptation, update
the intended design or recipe, and review that exact adapted candidate. Do not describe
it as faithful reconstruction of the original artwork.

## Report format

Lead with the blocker or successful raw candidate, not a boilerplate checklist. Include:

- candidate identity, stage, size and recipe;
- exactly visible and missing evidence;
- protected features and priority views;
- raw-versus-artwork finding;
- repair-versus-raw finding;
- shape, materials and manufacturing verdicts;
- earliest observed loss stage;
- proposed experiment, inputs and cost class;
- measurable benefit, countermetric and falsifier;
- remaining physical or hidden-geometry limitations.

No automatic aesthetic score is required or implied.

## Using the workbench

Read `3dp capabilities --workflow artwork` and `3dp guide JOB`, then follow the [artwork route](artwork.md).
Use the exact candidate's existing review evidence, mapping decisions to `shape`,
`materials` and `manufacturing` as `accepted`, `rejected` or `unchecked`. A review
page is evidence, not acceptance; `package-validate` establishes binding and integrity,
not likeness. Mesh-to-mesh comparison measures change, not artwork fidelity. Preserve
editable sources, references and the original candidate.

For a native model document, inspect `3dp help model` and the document's status before
choosing operations. Preserve named features and explicit constraints, inspect the changed
region and the whole result, and check exact exported files. Consult the current operation
inventory and report unsupported operations or unverified manufacturing requirements.
Use Blender or other configured tools when the native operation is unavailable; edited
meshes need fresh import, feature declarations and checks before manufacturing.
