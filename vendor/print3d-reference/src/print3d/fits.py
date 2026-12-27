"""Compare modeled fits with clearances explicitly supplied by the caller.

Clearance is the gap per side between mating surfaces. A modeled gap and a
caller-supplied target do not establish physical fit.
"""

from __future__ import annotations

from typing import Any

from print3d.printability import Advice

KINDS = ("press", "snug", "slide", "free")
# How far from the target a measured gap may sit before it is a different fit.
TIGHTER_BY_MM = 0.04
LOOSER_BY_MM = 0.10


def _declared(pair: dict[str, Any], declared: list[dict[str, Any]]) -> str | None:
    for spec in declared:
        if {spec["a"], spec["b"]} == {pair["a"], pair["b"]}:
            return spec["kind"]
    return None


def fit_verdict(pair: dict[str, Any], kind: str | None, clearance: dict[str, float]) -> str:
    """interference, fused, unmeasured, tight, loose, ok; or clear for an undeclared pair that is fine."""
    if pair["interference_mm"] > 0 or (pair.get("intersection_volume_mm3") or 0) > 1e-6:
        return "interference"
    if pair.get("overlap_status") == "unresolved":
        return "unresolved_overlap"
    gap = pair["clearance_mm"]
    if gap is None and pair["contact"]:
        gap = 0.0 if kind else None
    if kind is None:
        return "fused" if gap is not None and gap < clearance["press"] - TIGHTER_BY_MM / 2 else "clear"
    if gap is None:
        return "unmeasured"
    if gap < clearance[kind] - TIGHTER_BY_MM:
        return "tight"
    if gap > clearance[kind] + LOOSER_BY_MM:
        return "loose"
    return "ok"


def fit_advice(
    pairs: list[dict[str, Any]], declared: list[dict[str, Any]], clearance: dict[str, float]
) -> list[Advice]:
    """Interference is an error; a declared fit outside its clearance is a warning.

    Each pair gains `declared` and `verdict`.
    """
    notes: list[Advice] = []
    for pair in pairs:
        kind = pair["declared"] = _declared(pair, declared)
        verdict = pair["verdict"] = fit_verdict(pair, kind, clearance)
        names = f"{pair['a']} and {pair['b']}"
        gap = pair["clearance_mm"] or 0.0
        target = clearance[kind or "slide"]
        if verdict == "interference":
            volume = pair.get("intersection_volume_mm3") or 0
            overlap = (f"intersect by {volume:.3f} mm³" if volume > 1e-6 else
                       f"overlap by {pair['interference_mm']:.2f} mm")
            notes.append(
                Advice(
                    "interference",
                    "error",
                    f"{names} {overlap} as assembled: "
                    "they will not go together.",
                    f"Cut one back so they clear by params['fit']['{kind or 'slide'}'] "
                    f"({target:.2f} mm per side).",
                    part=pair["a"],
                )
            )
        elif verdict == "unresolved_overlap":
            notes.append(Advice("overlap_unresolved", "warn", f"{names}: Boolean overlap check failed.",
                                "Inspect the assembled parts independently before accepting the fit.", part=pair["a"]))
        elif verdict == "fused":
            notes.append(
                Advice(
                    "fused",
                    "warn",
                    f"{names} are {gap:.2f} mm apart: too close to print as separate "
                    "surfaces, too far to touch.",
                    "Make them touch, or open the gap to a fit from params['fit'] and declare it with fit().",
                    part=pair["a"],
                )
            )
        elif verdict == "unmeasured":
            notes.append(
                Advice(
                    "fit",
                    "warn",
                    f"{names} are declared a {kind} fit but no gap under 2 mm separates them.",
                    "Model the parts where they sit when assembled, so the fit can be measured.",
                    part=pair["a"],
                )
            )
        elif verdict in ("tight", "loose"):
            notes.append(
                Advice(
                    "fit",
                    "warn",
                    f"{names}: {gap:.2f} mm per side is {verdict}er than a {kind} fit "
                    f"({target:.2f} mm on this printer)"
                    + (" and will rattle." if verdict == "loose" else "."),
                    f"{'Open' if verdict == 'tight' else 'Close'} the gap to params['fit']['{kind}'].",
                    part=pair["a"],
                )
            )
    for spec in declared:
        if not any({spec["a"], spec["b"]} == {p["a"], p["b"]} for p in pairs):
            notes.append(
                Advice(
                    "fit",
                    "warn",
                    f"{spec['a']} and {spec['b']} are declared a {spec['kind']} fit but never "
                    "come within 2 mm of each other.",
                    "Model the parts where they sit when assembled, so the fit can be measured.",
                    part=spec["a"],
                )
            )
    return notes
