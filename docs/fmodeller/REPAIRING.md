# Repairing an imported mesh

Run `3dp model check --document DOC`. Distinguish located defects from checks
that stopped before finishing. Review the exact affected region, protected
details and intentional openings. Use `3dp help model repair` for the local repair
strategy. Use `--propose` to evaluate a candidate before publishing geometry.

## Choosing max_deviation_mm

Inspect both distance directions between the removed surface and its replacement
as well as nearby delicate geometry. The larger distance explains the minimum
tolerance that would admit this particular patch. A measured deviation does
not grant permission to change a tolerance. Review the visible result and keep
the existing bound unless a change is justified and agreed.

When a patch reaches protected detail, try a smaller local operation or retain
the original. Follow [feature revision review](EDITING.md) before narrowing any
protection. For a failed [preparation run](PREPARE.md), review the last good
revision and restart at the first changed step using fresh output paths.
