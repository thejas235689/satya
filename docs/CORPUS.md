# The shared PSS corpus, and the rest of the psstools org

Satya is checked against [`psstools/pss-corpus`](https://github.com/psstools/pss-corpus),
a corpus of PSS source shared by several independent projects. It matters
because its expectations are **set outside this repository**: `manifest.toml`
records, per bucket, whether that bucket is expected to parse. Seven buckets
must parse; `pathological/` must not. That is a harder test than any we could
write for ourselves.

Reproduce with:

```bash
git clone --depth 1 https://github.com/psstools/pss-corpus
python3 tools/pss_corpus_check.py pss-corpus ./target/release/satya
```

At the pinned revision below the parser accepts all 97 positive files and
198 compliance source files and rejects all 7 pathological inputs. CI checks
these exact counts. Parsing alone establishes no runtime behavior.

## Native runtime gate

The **External PSS runtime checks** CI job requires 236 passing executions
across 26 unmodified upstream models. The original 20 cases exercise traces,
scalars, arithmetic, conditionals and loops. Six additional models use 216
seeds to exercise related action handles, activity constraints, ordering,
loop traversals and actions without a body. The checker compares the
original tool output against the upstream model. The gate checks the exact
model and seed pairs, including duplicates and omissions. CI archives the
logs, JSON verdicts and HTML report.

Reproduce that gate with Python 3.12 in a virtual environment and a built Satya
binary:

```sh
git clone https://github.com/psstools/pss-corpus.git upstream-pss-corpus
git -C upstream-pss-corpus checkout c8d5f37400fa77fde22a1a52455936f990c142a1
python -m pip install 'z3-solver==4.15.4.0'
python -m pip install --no-deps ./upstream-pss-corpus/checker
cargo build --locked --release
python tools/pss_corpus_runtime_gate.py upstream-pss-corpus \
  target/release/satya satya-runtime-results
```

To explore the entire executable tier instead of the required subset:

```sh
SATYA_BIN="$PWD/target/release/satya" \
  pss-corpus --root upstream-pss-corpus/compliance run \
  --adapter "python tools/pss_corpus_runtime_adapter.py" \
  --out satya-runtime-full
```

A green job is evidence for the selected external cases only. The pinned
upstream models are unchanged. This is not a full L0 trust result or a PSS 3.1
conformance result. Native runtime and adapter gaps include unsupported
procedural constructs and source-located compile-error classification for
negative cases. The native interpreter runs only sequential scenarios with
supported scalar statements and bounded loops; it does not execute target-
language code, host calls, or parallel synchronization. In particular, the
checker results do not establish integer-width propagation or full PSS
procedure semantics. A failed invocation is never treated as `ok`.

See the [full runtime matrix](RUNTIME_MATRIX.md) for all 1,279 seeded runs,
including failures and unsupported constructs outside the CI selection.

## Historical parser baseline for v0.75.0

```
  example2        39 file(s)   39 parsed   0 failed   [ok]
  stdlib           5 file(s)    5 parsed   0 failed   [ok]
  peakrdl         25 file(s)   25 parsed   0 failed   [ok]
  language-ref     9 file(s)    9 parsed   0 failed   [ok]
  pss31            3 file(s)    3 parsed   0 failed   [ok]
  lrm31           12 file(s)   12 parsed   0 failed   [ok]
  lexical          4 file(s)    4 parsed   0 failed   [ok]
--------------------------------------------------------------
  buckets that must parse: 97 passed, 0 failed
  pathological     7 file(s)    7 correctly rejected   0 wrongly accepted
```

**97/97** of the buckets that must parse, and 7 of 7 pathological files
correctly rejected. These are **acceptance** counts: `tools/pss_corpus_check.py`
runs `satya parse` on each file and compares the exit status against
`manifest.toml`. Nothing below in this document measures what an accepted model
*does* — reproduced on the v0.75.0 source build, and the same run reports
`compliance 114 file(s) 114 parsed` (see *The executable (compliance) tier*
below, which is **not** a pass).

### What a green corpus does and does not prove

A parsed file is not an implemented construct. Every bucket here is judged on
whether Satya *accepts* the source, so a construct can parse cleanly, pass a
corpus model, and still do nothing when it is solved. The behavioural audit of
v0.46.0 ([`FEATURE-AUDIT.md`](FEATURE-AUDIT.md)) found exactly that: `import`
has no effect on name resolution (row 82), `bind p *` is parsed and ignored
(row 52), a `covergroup` instance binds nothing and never samples (row 64), and
`bins all[4] = {A,B,C,D}` declares a single bin (row 66) — all of which parse,
and all of which pass models of this kind. The corpus proves that the front end
accepts the shared language; it does not prove that the constructs mean what
the standard says. Conformance is measured separately, construct by construct,
by `tests/feature_proof/run_all.sh`, which on the v0.75.0 build reports **128
pass / 34 fail over 162 checks**.

The compliance tier is the sharpest case of the same distinction, and it is
worth stating in one line: its 114 files parse, and **none of its 113 runtime tests
could be checked on that baseline**, because the tier is judged on a run and the trace it needs is
emitted from `exec body` blocks Satya never executes. A parse figure that reads
as conformance is exactly the failure mode this document exists to avoid.

## What the corpus found

The first run passed 85/97 and accepted 3 of the 7 files that must be rejected.
Nine distinct defects came out of it. They are listed here because the *kinds*
of bug are more instructive than the count.

### A silent correctness bug, not just a parse gap

`sized literals` (`4'b1010`, `8'hFF`, `64'd2`) lexed as **two tokens** — the
size and then the value — and the parser silently discarded the value. So:

| written | evaluated to | should be |
|---|---|---|
| `4'b1010` | 4 | 10 |
| `8'hFF` | 8 | 255 |
| `64'd2` | 64 | 2 |

Every sized literal in every model was silently wrong, and it *parsed*, so no
error was ever raised. The release notes for 0.3.0 had claimed this was fixed
("sized literals `4'b1010` never lexed"); that was wrong — they lexed, and the
value was lost. This is the single most valuable thing the corpus surfaced.

### Lexer gaps

- **Floating-point literals** (`20.14`, `2e6`, `1_0.2_5`) were not lexed at all
  (Syntax 1). A float's value in the engine is its IEEE-754 bit pattern.
- **Signed based literals** (`4'sd12`, `16'sH_FF`) — the `s` sign marker was
  not handled, so these failed once the quote rule was tightened.
- **Escaped identifiers** (`\top-level_c`, `\do-write`) were not lexed
  (Syntax 4).
- **The power operator** `**` was not in the operator table, so `2**3` was
  neither lexed nor evaluated — and the constraint it appeared in was silently
  dropped rather than reported.
- **A lone `'` or `\`** was silently accepted. Both are malformed; they are now
  errors. `pathological/lone_quote.pss` and `lone_backslash.pss` are the corpus
  files that caught this.

### Parser gaps

- **`open_range_list`** — the right-hand side of `in` may mix values and ranges
  (`[1, 3, 5..9]`, PSS 8.5.9). Only a single range or a list of plain values
  was handled. The parser accepted the mixed form after the fix but the
  *solver* then ignored the ranges, so `[1, 3, 5..9]` yielded only {1, 3}.
- **Qualified constants as extents** — `ch_csr[pkg::N]`, `pool [pkg::N] ...`.
  A plain identifier in an expression did not consume a following `::`.
- **Imported function declarations** — `import target C function ...`,
  including the `static` qualifier (PSS 22.2).
- **Nested package names** — `package pkg1::a::b::c { ... }`.
- **`repeat { ... } while (cond);`** in an activity (Syntax 37), which has no
  repeat count.
- **Monitor statements without braces** — `eventually r;` as well as
  `eventually { r; }`.
- **A declaration's inline range** spanning many lines, as in the `addr_reg_pkg`
  claim types.

### A usability defect found on the way

Parse errors carried no line or column: the position was dropped when the file
path was prepended. Every message in this exercise read
`expected ']', found '::'` with no indication of where. Now they say
`(line 86, col 44)`.

## Historical baseline for the executable (compliance) tier

`compliance/` is the corpus's second tier: instrumented PSS plus legality
models, written against **PSS 3.1**, with a checker that judges a tool's **run**.
It has no manifest entry.

```
  compliance     114 file(s)  114 parsed   0 failed
```

**That 114/114 is a parse count and must not be read as conformance.** The tier
is executable by design, but the v0.75.0 baseline could not run it:

* Each test is instrumented PSS whose scenario reports itself as
  `message(NONE, "@@PSS-TRACE …")` lines — written **inside `exec body`** — plus
  a `test.json` legality oracle. The checker pulls those trace records out of the
  tool's log and decides whether they describe a legal execution.
* **That baseline did not execute `exec body`.** It ran `pre_solve`, `post_solve`,
  `pre_body`, `init_up` and `init_down`, but an `exec body { … }` block is only
  translated into the C and UVM realizations, never run. So it emits **no
  `@@PSS-TRACE` lines at all**: solving all 113 oracle-bearing tests on the
  v0.75.0 build produced zero such lines.
* **108 of the 113 `test.json` oracles cannot be checked at all.** Their
  `expect` block carries only `outcome: ok`, which the checker can only
  establish from the trace records — the records that are never printed.
* The remaining **5** expect `compile_error` with a file/line diagnostic
  (`neg/call_undeclared`, `neg/ref_before_decl`, `neg/ref_undeclared`,
  `neg/type_undeclared`, `L0-protocol/diag_location`). Satya accepts **all five**
  — `satya check` reports `OK: … parsed and lowered successfully`, exit 0 — so
  none of the five is passed either. An undeclared type or call inside `exec` is
  not diagnosed at all.

So the honest figure for this tier is **0 of 113 tests checked, 0 passed** — not
114/114. It is the largest single block of externally-authored PSS Satya has been
run against, and it exercises 3.1 surface beyond the 3.1 standard this
implementation targets, but only its **parsing** has been exercised. Behavioural
conformance is measured construct by construct instead, and it is materially
lower: `tests/feature_proof/run_all.sh` reports **128 pass / 34 fail over 162
checks** on the v0.75.0 build.

## The rest of the organization

The same check was run against every other `psstools` repository that contains
`.pss` files:

Every `Parse` column below is an **acceptance** count (`satya parse` exit
status), not a conformance count.

| Repository | Files | Parse | What it is |
|---|---|---|---|
| `pss-corpus` (`curated/`) | 97 | **97** | the manifest-governed buckets |
| `pss-corpus` (`compliance/`) | 114 | **114** | the executable tier — parses, but see above: 0 of its 113 tests can be checked |
| `peakrdl-pss` (`tests/golden/expect/`) | 26 | **26** | PSS generated by a register-description tool |
| `peakrdl-pss` (templates) | 7 | 3 | Jinja2 templates, *not* PSS |
| `pssc` | 46 | **46** | a full DMA operation model, plus a bug repro |
| `pssfmt` | 22 | **22** | formatter golden files |
| `sphinx-pss` | 14 | **14** | activity fixtures |
| `agent-skills-pss` | 9 | **9** | prompt rules |
| `pygments-pss` | 14 | 10 | syntax-highlighter snippets |
| `pssutil_lib` | 0 | — | **empty**: a README and a licence, no PSS |

**341 of 356** parse. Of the 15 that do not: 6 are the pathological files that
must fail, 7 are Jinja2 generator templates (`{{ row.name }}`, `{% elif %}`)
rather than PSS, and 4 are syntax-highlighter snippets (`package p;` with no
body) that are deliberately minimal rather than valid.

The 26 `peakrdl-pss` golden files — real third-party-generated register packages
using `packed_s<LITTLE_ENDIAN>` and `addr_reg_pkg` — were also run through every
backend: **156/156 generations succeeded**.

## What running against the rest of the org found

Three more defects, none of which the corpus alone exposed:

- **64-bit literals overflowed.** `0xFFFF_FFFF_FFFF_FFFF` and its decimal form
  `18446744073709551615` are valid 64-bit values that do not fit a signed 64-bit
  integer. Both failed to lex. Found by `pssc`'s
  `repro/instance-array-offsets` — a bug-repro directory whose README notes that
  other tools accept the input. Fixed by parsing literals unsigned and keeping
  the bit pattern.
- **Nested template arguments.** `nested_s<packed_s<bit, 8>>` failed: the
  constant argument was parsed with a precedence that still admitted `>>` as a
  *shift*, so the closing token was swallowed. Found by `pssfmt`. Fixed, and
  three-level nesting works too.
- **Scheduling constraints swallowed a brace.** `constraint parallel { a, b };`
  (PSS 16.2, Syntax 62) was not parsed, and the parser consumed the enclosing
  `}` with it. Found by `sphinx-pss`'s activity fixtures. Now parsed and
  recorded.

## Every parse expectation is now met

```
  buckets that must parse: 97 passed, 0 failed
  pathological             7 file(s)    7 correctly rejected   0 wrongly accepted
  compliance             114 file(s)  114 parsed   0 failed
```

**97/97, 7/7, 114/114 parse — and nothing more is claimed.** Every file here is
judged on whether it parses (or, for `pathological/`, is correctly rejected), not
on what the accepted constructs then do. The compliance tier's own expectation is
a run, and it is not met: 108 of its 113 tests have no checkable expectation and
the 5 that do are all accepted rather than rejected — see the historical baseline above. For behaviour, the figure is
`tests/feature_proof/run_all.sh`: **128 pass / 34 fail over 162 checks** on the
v0.75.0 build. The last pathological file,
`unclosed_mustache.pss`, contains an unclosed `{{` template expression in
target code; a triple-quoted block is now checked for an opening `{{` with no
matching `}}`. Only the *open* side is checked — ordinary code may legitimately
contain `}}` closing two nested braces, so counting both ways would reject
valid target code.

## A repository that is not PSS at all

`kariannekk/Portable-Stimulus` is the online appendix to a master's thesis that
built a proof of concept with **Questa inFact**. It contains no `.pss` files:
53 `.sv` UVM testbench files, 6 `.c` and 6 `.h` firmware files, and 14 InFact
`.rules` / `.rseg` files.

InFact's notation is PSS-*like* but is not the Accellera standard:

```
rule_graph g {
  attributes g { call_pre_post_randomize = true; }
  import "uart_transaction.rseg";
  action init;
  g = init repeat { do_item(x) checkcov };
}
```

and in a `.rseg`, `struct A extends B` where PSS writes `struct A : B`.

Running Satya against those 14 files exposed a real defect. They all
**"parsed successfully"** — into a model with 0 packages, 0 types, 0 components
and 0 actions. The top-level parser skipped any construct it did not recognize
up to the next `;`, so a file of entirely foreign syntax produced a clean
success and an empty model.

That is worse than an error. A user who mistypes a top-level keyword would get
"success" and a model with nothing in it. Now an unrecognized construct at the
**file** level is an error:

```
error: unexpected `rule_graph` at top level; expected a package, component,
       action, struct, enum, import or extend declaration
```

Inside a package or component body the older lenient skip is kept, because a
construct this parser does not yet handle there should not make a whole model
unloadable. Scoping the strictness to the file level is what keeps the corpora
above green: making it global dropped the curated buckets from 97 to 91 and the
LRM strict count from 129 to 90, because `enum`, `monitor`, `covergroup`,
`stream` and `annotation` bodies were being reached through the same fallback.

So the honest result for this repository is that there was nothing to check —
but checking it anyway found a bug worth more than the check itself.

## The pssparser error-suite

[`psstools/pssparser`](https://github.com/psstools/pssparser) — the reference
ANTLR-based PSS parser — ships `error-suite/`, a corpus of deliberately-broken
**and** deliberately-valid PSS, with a `//!` header on every case stating what a
tool should do with it. That is the most useful kind of check: 190 graded cases
whose expectations are set outside this repository.

Reproduce with:

```bash
python3 tools/pssparser_errsuite_check.py <pssparser>/error-suite ./target/release/satya
```

The suite's own harness could not be used directly — its `pss_errsuite/cli.py`
imports a `compare` module that is not present in the published snapshot — so
the tool here honours the same documented conventions instead (`NAME.pss` graded
on its header, `NAME.ok.pss` is the repaired source, `_NAME.pss` companions
skipped), taken from the suite's own `case.py`.

### Result

```
  accept    expect=accept      2 correct    0 wrong
  syntax    expect=error      64 correct  101 wrong
  semantic  expect=error       0 correct   19 wrong
  semantic  expect=warning     1 correct    3 wrong
  TOTAL                       67 correct  123 wrong   (35%)
  controls (repaired source, must parse): 112/113
```

Read in the two directions this means very different things.

**Satya accepts valid PSS.** 112 of 113 repaired controls parse, and both
`accept/` cases pass. The one control that does not is
`enum_invalid_base_type_keyword.ok.pss`, whose "repaired" source still contains
the defect (`enum E : int`), so failing it is right.

**Satya is too lenient on malformed syntax.** It rejects only **64 of 165**
deliberately-broken cases. This is the real finding, and it is a bigger gap than
anything the shared corpus exposed: `x + ;`, `== x;`, `x == 5 &&;` and `x = ;`
inside an `exec` body are all accepted.

**It does no semantic analysis.** 0 of 19 `semantic/` error cases are caught,
because `satya parse` is a syntax pass; those cases need a checker phase
(register widths, template arity, instance qualifiers). That is a scope boundary
rather than a defect, but it is a boundary worth stating plainly.

### What was fixed

`extra_close_brace_component` and `extra_close_brace_after_struct`: a stray `}`
at the end of a file was silently ignored, because the item loop simply stopped
at it. It is now an error. That is 2 of the 165.

### What was tried and reverted

Making the `exec` statement parser strict looked like the biggest win — many
failing cases are malformed `exec` bodies. It was reverted: it rejected two
valid compliance files (`|=` compound assignment, and `break` inside a nested
block) and still did not catch `x = ;`, because that parser consumes tokens
before giving up. A parser cannot be made strict before it can parse the valid
language; the procedural grammar needs `|=` and nested blocks first.

## andestech/pss-gen

[`andestech/pss-gen`](https://github.com/andestech/pss-gen) is a PSS generator
(Java, ANTLR) from Andes, with 145 `.pss` sample inputs and 137 `.golden`
expected outputs.

```
  samples 145 file(s) 145 parsed  0 failed
```

**145/145.** It also found a crash.

### The crash

`samples/7_2_Integer_types` declares integer domains with open-ended ranges
inside a comma list — valid PSS 8.5.9:

```
rand int [64] in [..1 , 8..16 , 4294967296..] long_5;
```

Two defects. The parser handled a *lone* open range but not one inside a list,
so this failed to parse at all. Worse, once parsing was fixed the solver
**panicked** with `capacity overflow`: the span of `[..1]` is
`1 - i64::MIN`, which overflows `i64`, and the guard that was supposed to keep
the expansion small computed exactly that difference.

Set membership is now handled with intervals rather than materialised value
lists — the span is computed in `i128`, the membership test is an interval test,
and propagation narrows to a satisfying interval instead of enumerating a union
that may be unbounded. `[..1, 8..16, 4294967296..]` now yields values in `[0, 1]`
for an `int` whose domain is `[0, 1023]`, which is correct.

### A limitation this exposed

`x == -1` yields `0`: the engine has no negative values for `int` at all — the
domain is `[0, 1023]` and clamps at zero. So `[..-1]` cannot produce `-1`. That
is pre-existing and independent of the fix above; it is recorded here because
this repository is what surfaced it.

## A note on the `dist` spelling

`lexical/operators.pss` writes a distribution as `<expr> dist { item := w, ... }`
— the SystemVerilog spelling. The standard's form is
`dist <expr> in [ dist_list ]` (16.1.9). Satya accepts both; the alternate
spelling is recorded as an extension in `docs/SEMANTICS.md` §3, since a
conforming PSS model will not contain it.
