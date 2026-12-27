# Headless Blender adapter

The adapter uses the Blender executable in the machine profile. It launches
a factory-startup process for the operation. It needs no open GUI or add-on.
Check `availability.engines.blender` and a working user systemd manager.
See [the adapter profile](../../profiles/fmodeller/blender-adapter.toml)
for default per-run budgets and hard limits.

A local operation sends a window of faces and the boundary context. The
adapter checks the seam and preserves faces outside the window. A whole-object
operation must still retain protected faces. FModeller checks the returned
geometry before publication. Review the attempt report and named feature
mappings after a repair. If the configuration or a pinned script fails
verification, inspect the installation before retrying.
