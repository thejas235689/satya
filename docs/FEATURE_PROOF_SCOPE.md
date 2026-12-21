# What the 162-check proof suite measures

Run the suite with Rust, Bash/POSIX shell utilities, Python 3, and a C compiler
(`cc`, or set `CC` to the compiler executable):

```sh
cargo build --locked --release
sh tests/feature_proof/run_all.sh ./target/release/satya
```

A pass is evidence for the assertions in a row, not implementation of every
form of that language construct. A row can include positive execution and a
negative test that requires Satya to refuse unsupported behavior. In
particular, this suite is not PSS 3.1 conformance or commercial-tool signoff.

## Legacy results and revised assertions

The [prior identical-source corpus](https://github.com/thejas235689/satya/tree/2f35968546314810bf22376b91e85db25446929d/tests/feature_proof)
at `2f35968546314810bf22376b91e85db25446929d` ran **156 pass / 6 fail**.
The old fixtures and expectations remain reproducible at that revision.
This revision keeps 162 rows. The six changes are explicit:

| Row | What it verifies now | Not verified by this row |
| --- | --- | --- |
| 16 | A legal, explicitly bound component reference and reference parameter update one named child to 99 without changing the other child's 7. The old unbound plain-data reference did not meet PSS 3.1 §§7.10–7.10.1. | Arbitrary object, flow-object, or action-reference forms. |
| 34 | The original join fixtures plus join-all validate membership, continuation ranges, and join dependencies in generated JSON **plans**. The legacy test used fixed step indices and contradicted its own explanation of join-first versus join-none. | Runtime synchronization in C or UVM. |
| 62 | A sequence constraint changes ordering within an explicitly unordered schedule, and does not reverse a sequential activity. | Scheduling constraints outside the supported direct-branch subset. |
| 86 | A portable function under the same solve import produces 42; an unbound foreign prototype produces a named diagnostic, no value, and no concrete step instead of an invented zero. | Binding or executing an external host function. |
| 87 | A PSS 3.1 Syntax 97 imported class with a bare member prototype and typed component field parses, and its unbound method gives an explicit diagnostic. A local function with the same leaf name runs independently. | Host class construction, bindings, or inherited class-method execution. |
| 88 | A valid target-only `void` template emits C, and compiling and running that program prints 42 and 14 for the two supplied inputs. The old value-returning solve-time model remains a negative control (PSS 3.1 §20.6). | Instance templates, other target languages, and arbitrary substitution expressions. |
