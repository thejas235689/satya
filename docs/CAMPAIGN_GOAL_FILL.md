# Fill selected model coverage goals with checked native cases

A generated Satya POSIX campaign contains solved model coverpoint and cross
samples for each case. The existing generated `coverage.py --fill` replays
every missing case. The goal filler instead selects witnesses to satisfy a
specified model-sample hit target, allowing a small directed regression
before exhaustive case execution.

It never treats a planned case as an executed case: the native runner must
finish successfully, and its complete trace must pass the existing
manifest-based checker, before its solved samples count toward a target.
This is **checked-case model-sample coverage**, not a live RTL covergroup
collector or a claim of DUT functional coverage. Read the
[campaign guide](CAMPAIGNS.md) for the supported language and runtime scope.

## Generate and execute a focused target

Use Python 3.9+, Rust and a POSIX C compiler. From the repository root
with a fresh directory:

```sh
cargo build --locked --release
D=target/goal-dma
target/release/satya campaign examples/campaign/dma.psf \
  --axis move_dma.beats=bins --axis move_dma.write_en=edges \
  --skew-us -2,0,2 -o "$D"
cc -std=c11 -Wall -Wextra -Werror -pthread -I"$D" \
  "$D/campaign.c" examples/campaign/dma_host.c -o "$D/run"

python3 tools/campaign_goal_fill.py goals "$D/manifest.json" \
  --point 'transfers.cross(beats,write_en)' --min-hits 1 -o "$D/goals.json"

python3 tools/campaign_goal_fill.py fill "$D/manifest.json" "$D/run" \
  --target dma-ref-build-1 --goals "$D/goals.json" -o "$D/focused"
```

The two-channel example has 24 generated cases crossing four selected
beat counts (1, 2, 15, 16), two directions and three skews. The target has
eight cross-bin goals (one hit each), and the deterministic greedy
selection checks eight actual cases, each producing two model samples for
its bin. The other 16 cases remain unexecuted. This is a smaller smoke
portfolio, not closure of the skew dimension or the full 24-case suite.
Use the original generated verifier and exhaustive execution for full
case-set coverage.

`goals` derives known positive bin samples from the specified points in
the generated manifest. Repeat `--point` to include multiple points.
This enumeration does not infer coverpoints or legal bins that had no
generated witness. Specify all required bin identifiers explicitly in an
edited JSON file when you need an external coverage contract, for example:

```json
{
  "schema": "satya-model-goals-1",
  "goals": [
    {"point": "transfers.cross(beats,write_en)", "bin": "1,0", "min_hits": 2},
    {"point": "transfers.cross(beats,write_en)", "bin": "16,1", "min_hits": 2}
  ]
}
```

An explicit bin missing from the generated witness set remains pending;
no target is credited merely because it is absent from the manifest.
Unknown feasibility is not a solver UNSAT proof. To create new witnesses,
use the Satya campaign solver with the corresponding declared field goals,
then generate a new suite rather than mixing manifests.

## Control the budget, replan around failed cases, and resume

```sh
python3 tools/campaign_goal_fill.py fill "$D/manifest.json" "$D/run" \
  --target dma-ref-build-1 --goals "$D/goals.json" \
  --max-cases 3 -o "$D/partial"
# This first invocation returns nonzero: five of eight goals remain pending.
python3 tools/campaign_goal_fill.py fill "$D/manifest.json" "$D/run" \
  --target dma-ref-build-1 --goals "$D/goals.json" \
  --resume "$D/partial" -o "$D/resumed"
```

Each iteration chooses the case reducing the most distinct outstanding
bin deficits, then the greatest outstanding hit count, breaking ties by
ascending case ID. This is deterministic greedy selection, not a globally
minimal set-cover proof. Cases execute as separate native processes,
with a per-case timeout (default 30 seconds, set via `--timeout`).
Failures and timeouts get no credit; selection continues with alternative
unattempted witnesses if available. An actual recorded failure keeps the
command nonzero even if an alternative witness fills the bin. Each case
counts at most once; the filler does not repeatedly run one favorable case
to inflate its hit count.

`--max-cases` limits new attempts, including failures. `--resume` takes
a completed prior output directory, revalidates its traces and recorded
exit statuses, and copies its evidence into a fresh destination before
trying additional distinct cases. A budget of zero supports a readback
verification or a no-execution progress report. Resume requires the same
exact manifest, executable, target label, goal file and tool versions.
Evidence hashes protect against accidental mixing or modification; these
are not signatures and do not attest hardware identity or protect against
a malicious worker capable of fabricating a matching trace and receipt.
The operator must trust the target executable and evidence source. Do not
combine results from distinct DUT builds. A retry of a failed case requires
a fresh run; resume does not silently replace failure history.

## Interpret the results

The new directory contains one NDJSON and stderr file per attempted case,
and `report.json` includes:

- each requested bin's minimum, checked model hits, total planned witness
  hits, unused witness hits and pending deficit;
- target-goal completion, checked, failed and unexecuted case lists;
- unfilled campaign tuples and whether **all** planned cases were checked;
- new/reused attempts and SHA-256 identity/evidence records.

A zero exit proves only that the requested bin targets were met, no
execution failed, and the source manifest has no unfilled tuples.
It does not imply full case coverage unless `full_campaign_checked` is
also true. A nonzero exit keeps unresolved or failed work visible. A
witness-limited bin goal can remain pending even if every planned case has
passed. Recovered hit targets do not erase failed executions.
Actual DUT functional coverage requires independent monitors and
scoreboards; no claim of full PSS 3.1 conformance is made.

## Regression

```sh
python3 tests/campaign/goal_fill.py
```

The regression runs actual generated C campaigns, verifies that eight
checked cases satisfy the selected eight-bin target rather than executing
all 24, compares credited samples with the original serial trace
checker, demonstrates simultaneous deficit reduction across three coverpoints/crosses, tests a bounded 3+5 resume, exercises alternative witnesses after
real driver failure and timeout, checks an absent explicit bin and a
hit threshold exceeding the supplied witnesses, rejects corrupt evidence
and mixed run identities, and ensures unfilled source goals keep a
nonzero exit.
