# Inspecting a revision in Blender

For normal review start with `3dp model observe --document DOC --output VIEWS`.
It produces the native views used for picking. For an optional, colour-coded
Blender view, get the current revision from `3dp model status --document DOC`.
Replace REVISION below and choose a fresh file outside the document.

```sh
./3dp model view-export --document DOC --revision REVISION --output review.glb
```

The result includes the sidecar and a headless load check in `next`. For an
interactive review inspect the open scene first. The optional `blender_python`
snippet verifies the loader hash before importing the viewing collection.
Preserve unrelated scene data. The GLB is for viewing only. Do not use it
as a pick source, checked mesh, editable master or slice input.
