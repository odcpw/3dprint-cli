# Opening intent

```json
{
  "schema": "3dp/brief/1",
  "name": "opening-fit-example",
  "intent": "A declared sliding-fit opening; software example only.",
  "use": {
    "who": "the operator",
    "where": "indoors, on a shelf",
    "frequency": "permanent",
    "consequence_of_failure": "the Pi falls off the shelf"
  },
  "references": [],
  "requirements": [
    {
      "id": "clear-opening",
      "text": "The declared centre opening remains clear.",
      "kind": "functional",
      "verify": "geometric clearance followed by physical fit observation"
    }
  ],
  "interfaces": [
    {
      "id": "opening",
      "mates_with": "declared 3.8 mm square test peg",
      "kind": "port",
      "contact": "passes-through",
      "datum": "bottom face",
      "fit_class": "sliding",
      "who_measures": "file-derived",
      "fails_if": "the opening closes or the peg cannot pass",
      "dims": {
        "clearance": {
          "value": 4.0,
          "unit": "mm",
          "confidence": "assumed",
          "derivation": "Nominal example target, not measured.",
          "tolerance_mm": 0.2
        }
      }
    }
  ],
  "envelope": {
    "x_mm": {
      "value": 10,
      "unit": "mm",
      "confidence": "assumed",
      "derivation": "Declared example dimensions.",
      "tolerance_mm": 0.5
    },
    "y_mm": {
      "value": 10,
      "unit": "mm",
      "confidence": "assumed",
      "derivation": "Declared example dimensions.",
      "tolerance_mm": 0.5
    },
    "z_mm": {
      "value": 2,
      "unit": "mm",
      "confidence": "assumed",
      "derivation": "Declared example dimensions.",
      "tolerance_mm": 1.0
    },
    "hard": false
  },
  "tolerances": {
    "default_class": "component",
    "per_interface": {
      "opening": "sliding"
    }
  },
  "material": {
    "family": "PLA",
    "colour": "black",
    "finish": "matte"
  },
  "print": {
    "orientation": "open face up, floor on the plate",
    "supports": "none",
    "min_wall_mm": 2.0,
    "nozzle_mm": 0.4,
    "seam": "rear right corner",
    "construction": "hollow"
  },
  "electronics": {
    "required": false
  },
  "route": {
    "choice": "parametric",
    "rationale": "Prismatic software example; no CAD qualification or physical evidence is claimed.",
    "fallback": "buy"
  },
  "acceptance": [
    {
      "id": "opening_clear",
      "interface": "opening",
      "check": "the declared peg passes through",
      "instrument": "mating peg",
      "pass": "passes without force"
    }
  ],
  "assumptions": [],
  "open_questions": [],
  "budgets": {
    "max_iterations": 8,
    "timeout_s": 1800
  }
}
```
