# Bounded language type and soft-constraint improvements

This is an incremental portable-language improvement, not a claim of PSS 3.1
conformance or complete constraint optimization. The reference is the Accellera
Portable Test and Stimulus Standard 3.1, particularly §§4.6.1, 7.5.1, 7.12.1,
8.7.2 and 13.1.12.

## Reproduced behavior and bounded fixes

* Previously `(int[8])255` and `8'shFF` evaluated to 255, and `4'sd12`
  evaluated to 12 instead of -4. Explicit widths 1–64 now perform two's
  complement truncation, with sign extension for signed literals/casts.
  Signed based literals, spaces between base components, and legacy octal
  syntax have direct tests; malformed or wider-than-supported literals are
  rejected rather than silently truncated. The former Rust and feature-proof regressions expected
  +12 for `4'sd12`; their expectation is corrected to -4 in accordance with
  the explicit PSS 3.1 §4.6.1 example. The feature-proof probe now uses standard-syntax `16'sHF_F`, checking
  sign-extended -1. The historical leading separator extension `16'sH_FF`
  remains accepted, explicitly tested, and distinguished from standard syntax
  to preserve the pinned upstream curated lexical gate.
* Integer and bit casts, typedef aliases, nonzero Boolean conversion, and
  direct finite floating-point literal to integer truncation are evaluated
  in the bounded solver. The native executable subset handles integer/Boolean
  casts. Unknown cast targets do not silently return their operands.
* Enum values now retain explicit signedness and width. Exact qualified enum
  lookup distinguishes identical item names, including package-qualified names;
  direct action comparisons and membership use the expected enum type. Sparse
  enum domains are preserved, and invalid/duplicate declarations are diagnosed.
* Legal soft constraints inside a named constraint block and inline
  `with` clauses are recognized. Hard constraints remain mandatory; the
  solver tries all preferences, then retains compatible preferences in
  priority order (inline before containing action before subattribute;
  later items first within a level). Independent preferences can survive
  conflicts. Outputs expose preference counts; a bounded seeded search can
  decline a preference without proving UNSAT for it.

## Boundaries

This implementation uses an i64 scalar carrier; full contextual propagation
of expression widths/sign, arbitrary precision, full unsigned 64-bit enum
values beyond the signed carrier, general real expressions, reference and
aggregate casts, and all generated-target C/UVM cast semantics are not
implemented. Unbased enums keep the earlier 32-bit sizeof behavior. General
ambiguous enum contexts remain limited.

Soft selection is seeded bounded search, not an exact max-SAT or globally
complete optimization. At most 64 preferences are considered. Nested
conditional/iterative soft bodies and flow-object soft priorities are not
implemented; unsupported paths are rejected explicitly rather than considered
proof of closure. Preference counts do not establish an UNSAT proof.

## Reproducing the new checks

```sh
cargo build
python3 tests/language_type_soft_cli.py target/debug/satya
```

The CLI gate includes 272 independently computed integer conversions across
eight widths and two signs, actual native procedural casts, package enums,
qualified-name collision and sparse-domain checks, per-priority and mixed
hard/soft constraints, plus rejection controls. Older integration tests and
the feature-proof suite remain additional gates; an open upstream runtime
matrix is not represented as full standards conformance.
