# Meshy and optional fal.ai generation

The established route is to select a Meshy GLB or STL, retain the original and
import it through `3dp import --job ... --mesh ... --height-mm ...`. Compare the
selected candidate with source views before investing in repair. The scene route
can open a chosen GLB for editable Blender work; a scene export is not automatically
a manufacturing union. See `docs/FAL.md` for commands and optional fal.ai Meshy
endpoints. Request `3dp help fal` and the model's current schema before use.

For a fal model, import the downloaded `result.json` with `3dp import
--from-generation ...` to retain the verified receipt and intent in the private
job. Keep generated files outside Git worktrees or in Git-ignored directories.

Cloud submission sends the specified prompt and image data to a third party and
may incur charges. Use it for the user's intended generation and selected inputs,
check current cost and retention terms, and preserve credentials outside Git.
Create a new attempt; keep the original image, queue receipt, downloaded source
and prior candidates. If submission is ambiguous, never automatically resubmit.
For vision or segmentation outputs, `fal result --json-result` retains the provider
response locally; it can contain private text and URLs and belongs in the project,
not in the repository.

Before a reconstruction, review the selected endpoint's remeshing, polygon count,
texture, PBR, rigging and animation options rather than relying on defaults. When
the task is to compare source geometry, preserve detail and avoid unrequested
enrichment; use the endpoint's no-remesh option when appropriate. Agree a cost
limit before paid variants. Consistent additional views can help, but conflicting
views can make a reconstruction worse. Check the views and, where it matters,
compare against a single-view candidate. Count any required repeated features in
the result. Keep the selected earlier candidate available for a shape review before
replacing or broadly repairing it.

Check silhouette and internal landmarks in matched views, inferred hidden surfaces,
size, topology, fragile detail and required functional interfaces. Keep a measured
parametric mating part authoritative when combining it with generated artwork.
Do not conflate a plausible image, a closed mesh, a slicer result and a physically
accepted print. Continue through the existing review, slicing and printer gates.
