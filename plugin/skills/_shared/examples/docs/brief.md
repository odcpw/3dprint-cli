# Brief: pi5-shelf-case

A wall-shelf case for the Raspberry Pi 5 that keeps the fan clear and lets the USB-C and HDMI cables come out of the left edge.

## What it touches

| id | mates with | kind | contact | fit class | who measures | fails if |
|---|---|---|---|---|---|---|
| `pi_pcb` | Raspberry Pi 5 PCB | pcb | locates | component | vendor-drawing | the board rocks or the ports miss their cut-outs |
| `lid_screw` | M3x8 socket cap screw | screw | clamps | (catalogue) | vendor-drawing | the screw binds in the lid instead of pulling it down |

Every number below carries where it came from. The machine copy is the single
fenced block; prose and tables above it are for arguing with, not for parsing.

```json
{
  "schema": "3dp/brief/1",
  "name": "pi5-shelf-case",
  "intent": "A wall-shelf case for the Raspberry Pi 5 that keeps the fan clear and lets the USB-C and HDMI cables come out of the left edge.",
  "use": {
    "who": "the operator",
    "where": "indoors, on a shelf",
    "frequency": "permanent",
    "consequence_of_failure": "the Pi falls off the shelf"
  },
  "references": [
    {
      "name": "front",
      "direction": "-Y",
      "kind": "photo",
      "image": {
        "path": "assets/front.png",
        "sha256": "cf001b2a0ac8c528846eb48aa6d2f90da559637cbcb379a729647f328a1bc72f"
      }
    }
  ],
  "requirements": [
    {
      "id": "airflow",
      "text": "The fan intake must not be covered.",
      "kind": "functional",
      "verify": "look through the vent after assembly"
    }
  ],
  "interfaces": [
    {
      "id": "pi_pcb",
      "mates_with": "Raspberry Pi 5 PCB",
      "kind": "pcb",
      "contact": "locates",
      "datum": "inner floor, front-left corner",
      "fit_class": "component",
      "who_measures": "vendor-drawing",
      "fails_if": "the board rocks or the ports do not line up with their cut-outs",
      "dims": {
        "board_x": {
          "value": 85.0,
          "unit": "mm",
          "confidence": "measured",
          "derivation": "raspberrypi.com RP-008347-DS-1 board length",
          "tolerance_mm": 0.3
        },
        "board_y": {
          "value": 56.0,
          "unit": "mm",
          "confidence": "measured",
          "derivation": "raspberrypi.com RP-008347-DS-1 board width",
          "tolerance_mm": 0.3
        }
      }
    },
    {
      "id": "lid_screw",
      "mates_with": "M3x8 socket cap screw",
      "kind": "screw",
      "contact": "clamps",
      "fit_class": null,
      "who_measures": "vendor-drawing",
      "fails_if": "the screw binds in the lid instead of pulling it down",
      "dims": {
        "clearance_d": {
          "value": 3.2,
          "unit": "mm",
          "confidence": "measured",
          "derivation": "bd_warehouse SocketHeadCapScrew M3-0.5 iso4762 clearance_hole_diameters Close",
          "tolerance_mm": 0.1
        }
      }
    }
  ],
  "envelope": {
    "x_mm": {
      "value": 100.0,
      "unit": "mm",
      "confidence": "derived",
      "derivation": "85 board + 2x 4 wall + 2x 3.5 clearance",
      "tolerance_mm": 0.5
    },
    "y_mm": {
      "value": 70.0,
      "unit": "mm",
      "confidence": "derived",
      "derivation": "56 board + 2x 4 wall + 2x 3 clearance",
      "tolerance_mm": 0.5
    },
    "z_mm": {
      "value": 30.0,
      "unit": "mm",
      "confidence": "assumed",
      "derivation": "tall enough for the active cooler",
      "tolerance_mm": 1.0
    },
    "hard": false
  },
  "tolerances": {
    "default_class": "component",
    "per_interface": {
      "pi_pcb": "component"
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
    "rationale": "Every interface is measured and the shape is prismatic.",
    "fallback": "buy"
  },
  "acceptance": [
    {
      "id": "board_seats",
      "interface": "pi_pcb",
      "check": "the board drops onto all four standoffs without force",
      "instrument": "hand",
      "pass": "seats flat, no rock"
    },
    {
      "id": "screw_passes",
      "interface": "lid_screw",
      "check": "M3x8 passes through the lid hole without cutting a thread",
      "instrument": "M3x8 screw",
      "pass": "free to spin in the clearance hole"
    }
  ],
  "assumptions": [
    {
      "field": "$.envelope.z_mm",
      "value": "30 mm",
      "why": "the active cooler height was not measured",
      "how_to_kill": "caliper the cooler from PCB top face to fan top"
    }
  ],
  "open_questions": [
    "Which ports do you actually use on the left edge?"
  ],
  "budgets": {
    "max_iterations": 8,
    "timeout_s": 1800
  }
}
```

## Assumptions

- `$.envelope.z_mm` = 30 mm. The active cooler height was never measured. Kill it
  with one caliper reading from the PCB top face to the top of the fan.

## Acceptance

- `board_seats` - the board drops onto all four standoffs without force.
- `screw_passes` - an M3x8 spins freely in the lid clearance hole.

## Open questions

- Which ports do you actually use on the left edge?
