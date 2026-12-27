# Process, orientation, support and finish

Load before choosing how to make the object. Read the relevant product/engineering and material guidance when a process choice changes function or appearance. This reference is our synthesis; quantitative limits live in the exact profile, source or scoped physical observation.

## Choose the process for the whole outcome

Inspect required size, surface/detail, loads, interfaces, material, quantities, access to tools and acceptable finishing. Ordinary planar FFF is often useful, but a bought part, machining, another AM process, a split assembly or applied finish can reduce total work. Gibson compares several distinct AM processes; Redwood's FFF chapter and its feature table describe their own assumptions. A value found in powder-bed or molded-part literature is not automatically an FFF setting.

| Choice | Applies when | Inspect before choosing | Trade and failure | Evidence that changes it |
|---|---|---|---|---|
| One FFF piece | Build envelope, load path and important surfaces permit a credible pose | Deposition continuity, layer load, hidden supports and removal | Trapped support, rough visible underside, fragile long print | Exact path inspection or a failed representative contact |
| Split and join | Parts have markedly different good poses, materials or service roles | Datum and joint, access, sorting, visible seam, tolerance accumulation | Better finish can cost alignment, adhesive/fastener work | Assembly trial shows seam/misalignment or simpler whole-piece slice is adequate |
| Change orientation | Load, finish or a bridge is currently poor | Actual mating axes, bed contact, first-layer exposure, support scars | Fixing one face can harm another or layer-load direction | Same-camera renders, slices and measured/photographed specimen |
| Local support/contact | A fragile feature needs a foundation or restraint | Reachable contact, removal force path, release gap and actual start paths | More supports can destroy detail during removal | Original-scale support test and exact G-code foundations |
| Paint, inlay or separate colour part | Filament changes are costly or finish is more important than bulk material colour | Coverage, handling, adhesion, recess/registration, production scale | Finishing work and wear; glue may impair service | Actual finished sample or comparison of total work |
| Regional/nonplanar deposition | Standard layers leave a meaningful finish/change problem | Chronological support, fitted tool envelope, trajectories and restart state | Clearance alone can produce extremely inefficient or unqualified paths | Full path replay plus a representative authorised physical trial |

## Pose and support form one decision

Inspect meaningful alternatives in the same object frame: footprint, important face normals, layer direction across the root, seams, bridges, holes, contacts and support accessibility. A `45°` CAD warning or a house slicer threshold is a screening choice; it is not a universal overhang guarantee. Material, cooling, width, layer height, speed, span and local geometry change the result.

For unsupported starts, the current slice foundation audit examines actual deposited components and prior-layer support, including the declared release gap. Read failed **and unchecked** results. Rooted branches or a watertight final mesh do not prove the model starts are founded. Tiny nominal overlap does not prove adequate restraint or a removable contact. Foundation checks also do not establish whole-tool travel clearance.

A pin beneath a petal is useful only if it reaches a real surface, has enough contact to work, stays clear and can be cut away without levering the petal. Inspect proposed points and the clearance report. Use the existing `support suggest/build` and slicing mode, not an invented global support approval. Sacrificial objects need their exact G-code object names in simulation context so they can be shown removed.

## Preserve the design master

A source-matched sculpture, exact CAD part or vector master remains editable. Make the manufacturing derivative explicit for unions, backings, hidden reinforcement, hollowing, splitting and support. Do not flatten the art or enlarge an interface to make a convenient slice pass. Measure requested dimensions again after any repair/export/pose transform.

Inspect the exact exported file and the exact deposition path. STL triangles, 3MF instances, scene objects and material volumes are different representations; validate the re-opened delivery artifact. A beautifully coloured view can conceal overlapping solids, lost details or filament regions that never appear in model extrusion.

## Compare finish, time and intervention honestly

Use `time_basis` with a slicer's time estimate, actual filament changes from the slice record and the material/purge assumptions. Compare alternatives at the same scale and scope. More swaps may be better than hundreds of lifts and restarts in a regional schedule. An extra part may save support but add fiddly sorting and glue. A manual colour change is a separate operator plan with its own pause/resume state, not the automatic Box profile.

Inspect start/end temperature commands, supports, boundaries, seams, short features and travel. Simulation ranks risks within its declared maturity and physics scope; an uncalibrated deformation number is not a physical dimension. Compare the frozen prediction with original photos and useful measurements after a real print. Retain misses, changed conditions and successful results before updating a reusable setting.
