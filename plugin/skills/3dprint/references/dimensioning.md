# Dimensions from drawings, measurements and images

Use the source that answers the fit question most directly. Record each value as
measured, derived, assumed or unknown, together with its units, source and uncertainty.
A nominal vendor drawing describes the specified part; it does not prove the dimensions
of the particular part in hand. A caliper reading can establish a local dimension when
the accessible surfaces and measurement method are appropriate. Ask for the smallest
additional measurement that would change a mating or manufacturing decision.

For a vendor drawing, confirm the exact part and revision, units, view, datum and stated
tolerances. Inspect the drawing visually if extracted text omits dimension callouts or
the PDF is an image. Preserve the original drawing and its reference-only limitations.

For a photo, identify a measured reference in the same plane as the feature. A ruler
placed next to the feature in a square-on view is generally more useful than an object
at a different depth. Record both measured pixel spans and the reference dimension:

```text
scale = reference_dimension_mm / reference_span_pixels
feature_estimate_mm = feature_span_pixels * scale
```

This arithmetic alone is not a dimensional tolerance. Account for uncertainty in the
reference, endpoint selection, image resolution, lens distortion, perspective, depth and
occlusion; state when a useful bound cannot be justified. Rectification from known
coplanar points can help with perspective, but an exact fit to those points does not
establish the accuracy of unknown depths or features outside their plane. Do not infer
scale from EXIF focal length alone or invent a hidden dimension from a single view.

For derived dimensions, retain the arithmetic and the uncertainty of every contributing
measurement and design allowance. When using worst-case bounds, add the contributing
absolute bounds with their multiplicities. A dimension whose usable range is unknown
remains unknown rather than being assigned a confident-looking tolerance. Explicitly
carry unresolved mating, load, clearance and assembly questions to the CAD handoff.

Imported outlines can have different units, page origins and scaling conventions.
Scale from a known dimension, reopen the exported geometry and measure its actual
bounding dimensions and relevant features. A valid import or smooth render does not
prove the intended scale or physical fit.
