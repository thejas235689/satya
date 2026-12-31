# Issue #1/#2: solver evidence, scalar state and target lifecycle

This change is bounded. It does not claim full PSS 3.1 conformance or general
executor-aware target lifecycle. The original issues are
[#1](https://github.com/thejas235689/satya/issues/1) and
[#2](https://github.com/thejas235689/satya/issues/2).
The baseline was Satya main `5520543a1cbd935fe3875423e1f95eaae9ebe5ef`.

## Reproduction and disposition

| Defect | Baseline observation | Change / evidence |
|---|---|---|
| D3 component-scope struct constraints | Original 5 traversals already gave 34,77,74,18,14 (within 1..100). | Retain and independently check each of 160 traversal results. This is a historical Satya compatibility construct: PSS 3.1 9.1.4.1 does not permit random component attributes. |
| D4 disjunction | Original same-variable disjunction emitted 34,77,74,18,14 despite requiring 1 or 100. | Flatten equality disjunctions of a single declared variable with constant alternatives to the existing set-domain solver. 160 independently checked values, both alternatives reached. Contradictory or different-variable disjunctions fail `--strict`; complex Boolean constraints remain outside this seeded fragment. |
| D5 qualified traversal | Original dotted-instance model already gave 200/200 concrete check_a steps. | Check every target action and exact component instance; a nonexistent dotted path is unresolved and fails strict solve. |
| D6 component cursor | The original `int unsigned` declaration was misread as a field named unsigned; arithmetic inversion then manufactured cursor values. The target-time body also attempted to mutate immutable component configuration. | Fix fixed scalar initialization, prohibit synthesizing undeclared variables during inversion, recognize the old unsigned spelling as a Satya compatibility alias, and reject direct target component writes. A conforming bounded mutable `int` example below generates addresses 1..6 in three seeds. |
| D7 coverage output | Trace already showed model coverage; JSON omitted it. | JSON adds coverpoint/cross values and hit counts, explicit bins-hit/total, and behavioral monitor hits, explicitly labeled model samples, not DUT observations. Independent JSON/trace oracle checks. |
| #2 unknown exec kinds / legacy init | Unknown kinds accepted; run_start/run_end were accepted and ignored; `exec init` silently did nothing. | Unknown exec kind is a parse error, reporting the name. Valid component initialization is `init_down`/`init_up`; test latter with observed x=7. `check` warns about target lifecycle; planning does not execute it. |
| #2 run_start/run_end | Original model printed x=0 and warnings=0. | C pre-generation implements the one-root-leaf, one implicit executor subset; phase assignment and body share real C instance state. Generated C is compiled and executed, checking x=1 at body and x=2 at end, plus exact phase ordering. Unsupported realization paths fail rather than silently dropping phases. |

The final solver evidence distinguishes evaluated false from unknown. For
example unresolved `ghost.prev.mode`, `ghost.next.mode`, and unknown
implication antecedents are not counted as satisfied. This is an evidence
correction only; it does not implement state-transition inference (#4).
Intermediate repair logic remains heuristic. The JSON step now reports both
`unsatisfied_constraints` and `unevaluated_constraints` arrays.

## Legal scalar state replacement

PSS 3.1 clauses 9.1.4.1 and 9.1.6 specify immutable component configuration
after initialization, with mutable component data eligible for solve-time
updates, not target-body updates. Clause 7.2.1 defines signed integer and
unsigned bit types; the original SV-style `int unsigned` spelling is a
compatibility alias, not standard syntax. Use a legal solve-time update:

```pss
component pss_top {
    mutable int cursor = 0;
    action next_addr {
        rand int in [1..100] addr;
        constraint addr == comp.cursor + 1;
        exec post_solve { comp.cursor = comp.cursor + 1; }
    }
    action test { activity { repeat (6) { do next_addr; } } }
}
```

`satya solve sweep.pss --action test --strict` gives addresses 1 through 6.
Per-step evidence contains the cursor value that participated in that solve;
the new value is committed for the next leaf. The state resets each scenario.
Supported mutable variables are plain scalar signed `int` in the sole root
component; only direct solve-time post_solve assignments with exact reads and
checked +/-/* are modeled. Other mutable types, nested/concurrent instances,
compound execs, pre_solve mutation, target mutation, function/collection
mutation and overflow are outside scope and fail explicitly. This is not
general multi-component mutable attribute support.

## Target lifecycle

PSS 3.1 20.1.2, 20.1.5.1 and Table 29 restrict run_start/run_end to
pre-generation and define executor/scheduling order. They are NOT simulated as
solve-time blocks or called once per traversal by the native interpreter.
For a single root action leaf, one implicit C executor, no hierarchy,
flow/resource objects or inherited action, the C renderer emits active root
component phase blocks before root action phase blocks, all start blocks
before the action body, and all end blocks after it. Both phases share the
generated action's instance storage.

Supported phase bodies: plain C templates without interpolation;
portable `message("literal")` or `message(NONE, "literal")`, direct constant
plain-int action-field writes, and one `%d` with one such field. Multiple
blocks of the same kind remain in source order. Native run, UVM/firmware/bench
generation, arbitrary procedural statements, data-type lifecycle, custom
executors, multi-step/multi-component lifecycle and template interpolation
remain unsupported. No C compilation is needed just to produce a trace.

```pss
import std_pkg::*;
component pss_top {
    action test {
        int phase_value;
        exec run_start { phase_value = 1; }
        exec body C = """printf("body=%lld\\n", (long long)self->phase_value);""";
        exec run_end {
            phase_value = 2;
            message(NONE, "end=%d", phase_value);
        }
    }
}
```

```sh
satya gen lifecycle.pss --action test --backend c --strict -o lifecycle.c
cc -std=c11 lifecycle.c -o lifecycle
./lifecycle
```

The body sees 1; the end message sees 2. The original reported action phase
assignment pattern is covered, but broader legal lifecycle support requires
a real scenario-wide executor planner. The original native `run` command is
not a pre-generation flow.

## Checked CLI

`solve --strict` preserves diagnostic traces but returns nonzero for a
warning, an unresolved/empty step sequence, an evaluated-false or unevaluated
reported constraint. `gen --strict` refuses to write output in those cases
(except documented C lifecycle planning warnings, which the C renderer
validates independently). Legacy exploratory trace behavior remains available
without `--strict`: a trace with warnings or unevaluated constraints is not
valid sign-off stimulus. This is a reported-evidence gate, not a complete PSS
language checker. Always use independently observed DUT coverage for closure.

```sh
cargo build --release --locked
python3 tests/issues_1_2_cli.py target/release/satya
sh tests/feature_proof/run_all.sh "$PWD/target/release/satya"
```

Authority: [Accellera Portable Test and Stimulus Standard 3.1, November 2026](https://www.accellera.org/images/downloads/standards/pss/Portable_Test_Stimulus_Standard_v3.1.pdf).
The checked-in examples and an authorized copy were used as reference only;
no standard text or private design files are included here.
