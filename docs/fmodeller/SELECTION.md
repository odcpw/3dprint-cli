# Model selection

Use `3dp help model` and `3dp capabilities` for the current selection contract. A
selection belongs to an exact model revision. Preserve the source image and the saved
view used for picking; an annotated highlight is a review artifact, not a new source
image. Inspect actual geometry and report ambiguous, incomplete or unverified regions.

## From a view to a verified point

```sh
./3dp model observe --document figure --output views-01 > observation.json
jq -e '.views[] | select(.id=="front") | .pick_template' observation.json > pick.json
```

Review the returned original image. The template targets its centre. Set
`pixel` to the desired zero-based column and row measured from the top left.
Keep the image, dimensions, transform and manifest digest unchanged. Run
`./3dp model pick --document figure --request pick.json` and check for an
unambiguous hit. For close-ups start with `3dp help model observe` and supply
a custom camera request and fresh output directory. A fit camera's direction
points from the eye towards the model. Set `bounds_mm` in the camera for a
smaller region. Reobserve after changing the model.

The `query.kind` choices are:

| Kind | Purpose |
| --- | --- |
| `all` | Select every face. |
| `objects` | Select faces belonging to specified objects. |
| `materials` | Select faces by material assignment, including declared unassigned faces. |
| `faces` | Select explicit object, mesh and face references. |
| `bound` | Reuse a named binding. |
| `bounds` | Select by an axis-aligned box and an explicit face inclusion rule. |
| `half_space` | Select by a plane and an explicit face inclusion rule. |
| `slab` | Select within a declared distance of a plane. |
| `normal_cone` | Select by face-normal direction and angle. |
| `components` | Select connected components reached by explicit seeds. |
| `part` | Propose a protruding part from a seed and a geometric neck; inspect alternatives. |
| `grow` | Grow from explicit seeds with declared connectivity and distance limits. |
| `union` | Combine the members of nested queries. |
| `intersection` | Retain members common to nested queries. |
| `difference` | Remove one nested selection from another. |

Bindings may refer to a stored `selection`, a saved-view `view_polygon` or a named
`feature` on the applicable revision. Query frames and inclusion rules must be explicit;
check the live contract for their fields. A part query is a geometric proposal, not
semantic proof that a selected surface is the user's intended feature. Review the
whole region and neck, especially near junctions, and make an explicit choice when
multiple parts are returned. Do not weaken protected features to make an edit pass.
