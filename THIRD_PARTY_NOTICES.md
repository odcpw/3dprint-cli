# Third-party code

- `rust-port/vendor/clipper2-rust`: upstream Clipper2 Rust implementation and local
  adaptations. Its license is retained at `rust-port/vendor/clipper2-rust/LICENSE`.
- Offline viewer bundles include Three.js. Its license is retained in
  `viewer/LICENSE.three` and `vendor/f3dprintsim/viewer/LICENSE.three`.
- Cargo and npm dependencies retain their own upstream licenses. The lockfiles
  identify the exact dependency versions used by this source snapshot.
- The bundled first-party `f3dprintsim` source shares the project's undecided license
  status; it is included so the CLI builds without an external private checkout.
- `vendor/print3d-reference` contains printer-independent functions adapted from
  [mfranzon/print3d v0.1.0](https://github.com/mfranzon/print3d/tree/v0.1.0),
  commit `49f821366e955f3a11de72f05d39f93700c7e30c`. The upstream MIT license and
  copyright notice are retained in `vendor/print3d-reference/LICENSE`. The test
  photos have separate attribution and licenses in
  `vendor/print3d-reference/tests/fixtures/ATTRIBUTION.md`.
