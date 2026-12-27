# Materials and durability: choose for the finished use

Load when selecting a material, a spring/joint, a heat-exposed object or a dimensional correction. Use the material supplier and the applicable machine profile as evidence. It does not assign a qualified material property to an unspecified spool.

## Separate material, process and environment

Inspect the exact polymer/grade and reinforcement, supplier data, spool condition, drying history, nozzle suitability, process profile, orientation, finish and use environment. “PLA”, “PETG” or “nylon” is not a full property specification. A vendor tensile specimen, injection-molded specimen and our FFF part are different structures. Identify the tested direction and method before using a number.

Distinguish stiffness, strength, toughness, fatigue resistance, creep and heat deflection. A stiff part can be brittle; a tough part can bend enough to lose its function. Glass transition, melting and a heat-deflection test are different quantities. Heat-deflection depends on load and test conditions, and a printer chamber limit is not a service temperature.

Assess a bolt preload, snap retention force or spring deflection over its service time and temperature, not solely by immediate fit. Time-dependent creep and stress relaxation depend on the material and loading. Do not apply a linear model to large deformation or an anisotropic porous print without checking applicability.

## Choose from the requirement, then inspect the trade

| Need | Inspect | Useful choices and accepted costs | Counterexample / reconsideration |
|---|---|---|---|
| Decorative indoor geometry | Detail, appearance, support release, adhesion, likely handling | A well-characterised easy-print material may beat a nominally stronger difficult material | Thin exposed limbs or hot sunlight can dominate appearance-first selection |
| Repeated flexible action | Required travel/force, strain location, relaxation, fatigue, orientation | Longer compliant geometry or a qualified spring/hinge material; a bought spring where appropriate | Soft TPU can absorb motion but provide poor dimensional location and preload |
| Sustained load or a warm enclosure | Actual peak/continuous temperature, preload, creep interval, ventilation | Qualified material/process, larger bearing area or a purchased load carrier | Short-term tensile strength alone does not establish long-term stability |
| Impact and abrasion | Contact surfaces, notches, sliding partners and expected events | Tougher qualified material, replaceable wearing part, generous root transition | More infill can increase mass without fixing a crack-initiating root |
| Precise repeatable location | Datum surfaces, shrink/warp, moisture, thermal expansion | Process-qualified fit, compliant location, finishing or standard precision elements | A flexible “easy fit” material may distort under measuring/assembly force |
| Multiple colours/materials | Actual changer exclusions, adhesion, temperature compatibility, opacity | Compatible stock with proved interface; separate inserts or finish may be cheaper | A low-change schedule with weak adhesion or inaccessible finishing is not a good result |

Check the exact machine, nozzle and material-changer limits for actionable temperatures and compatible stock. Silk, filled, flexible or support materials may be excluded by a particular changer even when they slice. Abrasive material needs the fitted nozzle's qualification; a profile file is not that evidence. For elevated temperatures, preserve the grade/load evidence or label the choice exploratory.

## Relate the defect to the mechanism

Investigate feed, melt flow, bead contact and thermal history separately. Changing only a temperature may hide one mechanism while worsening another. Too little energy can leave a weak interface; excessive energy can degrade definition.

Inspect moisture-related surface/flow symptoms against stock history and a controlled dry comparison; do not diagnose moisture from every rough surface. Inspect nozzle flow and extrusion consistency before adjusting dimensional compensation. Flow, contour offset and material shrink correction have different purposes. A captured zero shrink value for PLA/PETG is a profile starting point, not evidence that all measured error is constant.

Record the accepted trade and the test that could reverse it: retention after time at service temperature, repeatability across specimens, load/deflection, wear after travel, layer-directed fracture or real support removal. Use useful production prints where they supply the necessary features. A small test can be warranted for an otherwise unresolved consequential joint; it still needs the ordinary physical-action gate. Do not require a new calibration print for a status question or treat a computation fixture as a printed measurement.
