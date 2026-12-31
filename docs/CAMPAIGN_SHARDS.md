# Splitting a portable stimulus campaign across workers

This is a **local/offline batch handoff and collection protocol** for the
existing POSIX Satya campaign runner. It partitions an exact generated suite,
runs each assigned case separately, and independently checks the recorded
host trace and exit status at collection. It does not deploy jobs to remote
hosts, schedule hardware resources or replace independent DUT monitors.
See [the campaign guide](CAMPAIGNS.md) for the supported model scope and
the distinction between planned coverage, host acknowledgements and observed
DUT behavior.

## Coordinator: generate a suite and a deterministic shard plan

Run from the Satya repository root using Python 3.9+, Rust and a POSIX C
compiler. Start in a fresh directory.

```sh
cargo build --locked --release
D=target/sharded-dma
target/release/satya campaign examples/campaign/dma.psf \
  --axis move_dma.beats=bins --axis move_dma.write_en=edges \
  --skew-us -2,0,2 -o "$D"
cc -std=c11 -Wall -Wextra -Werror -pthread -I"$D" \
  "$D/campaign.c" examples/campaign/dma_host.c -o "$D/run"

python3 tools/campaign_shards.py plan "$D/manifest.json" "$D/run" \
  --target dma-ref-build-1 --shards 3 -o "$D/plan.json"
```

The plan binds the exact bytes of the manifest, compiled executable,
sharder and trace validator by SHA-256, and includes a target identity
label supplied by the operator. Case IDs are sorted and assigned round-robin.
For this example, the 24 generated cases are distributed as 8 each to
shards 0, 1 and 2. Plan generation is deterministic and refuses to overwrite
an existing output file. Plans cannot silently omit an unfilled goal.

## Workers: run the designated shard

Manually transfer the exact compiled executable, manifest, plan and both
Python tools (`tools/campaign_shards.py` and `tools/campaign_coverage.py`,
kept alongside one another) to each compatible worker. Use the same
target identity; do not combine builds, target configurations, or adapter
versions. Run only the assigned ID on each worker, using a fresh output
directory. For example, to exercise three independent worker processes
on a single POSIX host:

```sh
for i in 0 1 2; do
  python3 tools/campaign_shards.py run "$D/manifest.json" "$D/plan.json" \
    "$D/run" --target dma-ref-build-1 --shard "$i" -o "$D/shard-$i" &
done
wait
```

The executable receives the single decimal case ID for each assigned case.
Each case has its own stdout NDJSON trace, stderr log and recorded exit or
timeout (default 30 seconds, configurable with `--timeout`). A timeout,
nonzero exit, invalid trace, or missing trace fails the shard command, but
a receipt with all attempted cases is still written when the shard
completes. A malformed plan or changed executable fails without issuing a
receipt. The example adapter uses an independent local software memory
model. Do not run different shards simultaneously against a shared
physical DUT unless you implement suitable isolation.

## Coordinator: collect and verify

Transfer the shard directories intact, then collect:

```sh
python3 tools/campaign_shards.py merge "$D/manifest.json" "$D/plan.json" \
  "$D/shard-0" "$D/shard-1" "$D/shard-2" -o "$D/collected"
```

Expect 24/24 checked cases and a zero exit. The report
`collected/coverage.json` includes the received/missing shard IDs,
completed/pending case IDs, unfilled goals and model samples associated
only with verified traces.

Collection does not trust a worker's claimed completion. It rechecks every
trace with the existing Satya checker and rejects duplicate shard receipts,
wrong membership, a different plan, unexpected build/target labels, a
changed trace digest or inconsistent recorded status. A missing shard or
failed case remains pending and causes a nonzero exit. For example,
collecting only shards 0 and 1 gives 16 checked and 8 pending. Rerun a
failed shard into a new directory and collect only that shard's new receipt
alongside the other good receipts; never pass two receipts for the same
shard. Each collection has a fresh output directory. For detailed replay
of individual cases, the original generated `coverage.py` remains available.

The hashes protect consistency and catch accidental mixing, not hostile
workers. They are not digital signatures, do not prove that a hardware
target actually matches its label, and cannot prevent someone fabricating
both a receipt and a matching trace. Treat worker code and the collection
environment as trusted. Only independent execution evidence and specific
DUT monitors can establish DUT functional coverage. This protocol does not
claim full PSS 3.1 support, multi-host network orchestration, calibrated
hardware timing, or measured distributed performance.

## Regression

```sh
python3 tests/campaign/shards.py
```

The regression compiles the real 24-case two-channel C campaign, runs three
independent worker processes, compares the collected model samples with
the serial checker, exercises missing and duplicate receipts, identity and
membership errors, deliberate trace corruption (including a recomputed
digest), actual target failure and timeout, a valid marker paired with a failing exit, and an incomplete generated goal set. The
separate existing SystemVerilog/UVM and observed DUT regression retain
their respective evidence scopes.
