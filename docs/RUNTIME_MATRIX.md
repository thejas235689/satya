# Satya native runtime results

The latest [complete pinned language rerun](runtime-audit/README.md) at exact
candidate revision `5c28c9f2` records **382 pass, 361 fail, and 536 unsupported**
across the same 1,279 seeded executions. The immediately preceding exact
`dd1930038` audit was 332 pass, 410 fail, 537 unsupported; 50 additional seeds
passed and no prior passing result regressed. The detailed table below remains
the earlier historical baseline, not the latest verdicts. See the
[per-seed comparison](runtime-audit/5c28c9f2-comparison.tsv).

The complete [pinned upstream suite](https://github.com/psstools/pss-corpus/tree/c8d5f37400fa77fde22a1a52455936f990c142a1/compliance)
ran against the Linux release build for the portable campaign change. All
197 tests were included. The upstream checker scored 1,279 seeded executions
of `satya run`. Of those, 334 passed, 376 failed and 569 were unsupported.
**46 of 197 tests passed every seed.** Tests have different numbers of seeds,
so a run count cannot be interpreted as a percentage of PSS language support.

CI enforces a subset of 26 models and 236 seeds. Those results are included
in the totals here. This report measures the native interpreter. The generated
C scheduler and UVM testbench have [separate regressions](CAMPAIGNS.md).
See [the reproduction commands](CORPUS.md#native-runtime-gate) for the full
report and per-seed diagnostics.

Large remaining gaps include cast and literal type rules, nested action
constraints, soft constraint priority, enum data in native execution, and
procedural randomization. A failure means the checker observed an outcome
outside its expectation. Unsupported means the adapter explicitly reported
an unsupported construct.

## Runs by area

| Area | Pass | Fail | Unsupported |
|---|---:|---:|---:|
| `L0-protocol` | 12 | 0 | 4 |
| `L0-tap` | 0 | 0 | 4 |
| `act` | 241 | 84 | 89 |
| `comp` | 1 | 1 | 6 |
| `constraint` | 64 | 103 | 49 |
| `cov` | 0 | 40 | 16 |
| `exec` | 0 | 0 | 20 |
| `flow` | 0 | 16 | 128 |
| `mem` | 0 | 0 | 34 |
| `neg` | 0 | 1 | 6 |
| `proc` | 16 | 3 | 72 |
| `resource` | 0 | 0 | 56 |
| `sync` | 0 | 0 | 3 |
| `types` | 0 | 128 | 82 |
| **Total** | **334** | **376** | **569** |

## Runs by upstream model

| Upstream model | Pass | Fail | Unsupported |
|---|---:|---:|---:|
| `L0.act.single.001` | 1 | 0 | 0 |
| `L0.bool.n.001` | 1 | 0 | 0 |
| `L0.dec.int32.001` | 1 | 0 | 0 |
| `L0.dec.int64.001` | 1 | 0 | 0 |
| `L0.diag.location.001` | 0 | 0 | 1 |
| `L0.enum.n.001` | 0 | 0 | 1 |
| `L0.func.message.001` | 0 | 0 | 1 |
| `L0.func.recursive.001` | 0 | 0 | 1 |
| `L0.hex.001` | 1 | 0 | 0 |
| `L0.multi.001` | 1 | 0 | 0 |
| `L0.nested.001` | 1 | 0 | 0 |
| `L0.nopad.001` | 1 | 0 | 0 |
| `L0.percent.001` | 1 | 0 | 0 |
| `L0.seq.bodies.001` | 1 | 0 | 0 |
| `L0.str.s.001` | 1 | 0 | 0 |
| `L0.udec.001` | 1 | 0 | 0 |
| `L0P.tap.rw16.001` | 0 | 0 | 1 |
| `L0P.tap.rw32.001` | 0 | 0 | 1 |
| `L0P.tap.rw64.001` | 0 | 0 | 1 |
| `L0P.tap.rw8.001` | 0 | 0 | 1 |
| `act.atomic.body.001` | 0 | 0 | 1 |
| `act.comp.random.001` | 0 | 0 | 16 |
| `act.comp.steer.001` | 0 | 0 | 16 |
| `act.compound.nested_labeled.001` | 1 | 0 | 0 |
| `act.compound.pre_post.001` | 0 | 0 | 16 |
| `act.constraint.001` | 128 | 0 | 0 |
| `act.foreach.001` | 0 | 4 | 0 |
| `act.join_branch.001` | 0 | 0 | 8 |
| `act.join_select.001` | 0 | 0 | 8 |
| `act.lookahead.001` | 32 | 0 | 0 |
| `act.lookahead.sub.001` | 2 | 30 | 0 |
| `act.multi_comp.001` | 1 | 0 | 0 |
| `act.repeat.single_stmt.001` | 1 | 0 | 0 |
| `act.repeat.while.001` | 2 | 0 | 0 |
| `act.replicate.001` | 1 | 0 | 0 |
| `act.schedule.constraint.001` | 8 | 0 | 0 |
| `act.schedule.ordered.001` | 0 | 0 | 8 |
| `act.select.guard.enum.001` | 0 | 0 | 8 |
| `act.solve.order.001` | 8 | 0 | 0 |
| `act.solve.reset.001` | 16 | 0 | 0 |
| `act.symbol.001` | 0 | 32 | 0 |
| `act.traverse.bodiless.001` | 16 | 0 | 0 |
| `act.traverse.handle.001` | 1 | 0 | 0 |
| `act.traverse.handle.index.001` | 0 | 8 | 0 |
| `act.traverse.handle_multi.001` | 1 | 0 | 0 |
| `act.traverse.qualified.001` | 1 | 0 | 0 |
| `act.uid.001` | 0 | 0 | 8 |
| `act.with.001` | 6 | 10 | 0 |
| `act.with.order.001` | 16 | 0 | 0 |
| `comp.array.001` | 0 | 0 | 1 |
| `comp.attr.struct.001` | 0 | 0 | 1 |
| `comp.func.calls.001` | 0 | 0 | 1 |
| `comp.init.order.001` | 0 | 0 | 1 |
| `comp.init.solve_fn.001` | 0 | 0 | 1 |
| `comp.instances.001` | 0 | 0 | 1 |
| `comp.override.instance.001` | 1 | 0 | 0 |
| `comp.override.type.001` | 0 | 1 | 0 |
| `constraint.dist_ranges.001` | 32 | 0 | 0 |
| `constraint.dist_weights.001` | 32 | 0 | 0 |
| `constraint.forall_actions.001` | 0 | 32 | 0 |
| `constraint.foreach_array.001` | 0 | 4 | 0 |
| `constraint.list_rand.001` | 0 | 0 | 16 |
| `constraint.soft_priority_activity.001` | 0 | 16 | 0 |
| `constraint.soft_priority_decl.001` | 0 | 16 | 0 |
| `constraint.soft_priority_extension.001` | 0 | 16 | 0 |
| `constraint.soft_priority_with.001` | 0 | 16 | 0 |
| `constraint.super_field.001` | 0 | 0 | 32 |
| `constraint.unique_array.001` | 0 | 3 | 1 |
| `cov.action_cg_post_solve.001` | 0 | 0 | 8 |
| `cov.bins_forms.001` | 0 | 8 | 0 |
| `cov.cg_type_instances.001` | 0 | 8 | 0 |
| `cov.cross.001` | 0 | 8 | 0 |
| `cov.illegal_bin_hit.001` | 0 | 8 | 0 |
| `cov.options.001` | 0 | 8 | 0 |
| `cov.struct_cg_sample.001` | 0 | 0 | 8 |
| `exec.claim.group.001` | 0 | 0 | 2 |
| `exec.claim.resource.001` | 0 | 0 | 8 |
| `exec.claim.trait.001` | 0 | 0 | 4 |
| `exec.group.hybrid.001` | 0 | 0 | 4 |
| `flow.atomic.no_infer_inside.001` | 0 | 0 | 8 |
| `flow.bind.nested.001` | 0 | 0 | 8 |
| `flow.buffer.bind.001` | 0 | 0 | 8 |
| `flow.buffer.bind.choice.001` | 0 | 0 | 8 |
| `flow.buffer.implicit.001` | 0 | 0 | 8 |
| `flow.buffer.infer.chain.001` | 0 | 0 | 8 |
| `flow.buffer.infer.data.001` | 0 | 0 | 8 |
| `flow.inherited.claims.001` | 0 | 0 | 8 |
| `flow.par.infer.enum.001` | 0 | 0 | 8 |
| `flow.pool.two_pools.001` | 0 | 0 | 8 |
| `flow.select.infer.enum.001` | 0 | 0 | 8 |
| `flow.state.basic.001` | 0 | 0 | 8 |
| `flow.state.infer_writer.001` | 0 | 8 | 0 |
| `flow.state.par_rw.001` | 0 | 0 | 8 |
| `flow.state.par_rw.002` | 0 | 0 | 8 |
| `flow.state.prev.001` | 0 | 8 | 0 |
| `flow.stream.infer.001` | 0 | 0 | 8 |
| `flow.stream.pair.001` | 0 | 0 | 8 |
| `mem.addr_abs.001` | 0 | 0 | 4 |
| `mem.claim.disjoint.001` | 0 | 0 | 4 |
| `mem.claim.region.001` | 0 | 0 | 4 |
| `mem.get_tag.001` | 0 | 0 | 4 |
| `mem.handle.contig.001` | 0 | 0 | 4 |
| `mem.handle.escape.001` | 0 | 0 | 4 |
| `mem.handle.from_claim.001` | 0 | 0 | 4 |
| `mem.packed_rw.001` | 0 | 0 | 2 |
| `mem.packed_rw.fixed.001` | 0 | 0 | 2 |
| `mem.sizeof_s.001` | 0 | 0 | 2 |
| `neg.call.undeclared.001` | 0 | 0 | 1 |
| `neg.exec.claim.no_group.001` | 0 | 0 | 1 |
| `neg.exec.claim.two.001` | 0 | 0 | 1 |
| `neg.flow.infer_limit.001` | 0 | 1 | 0 |
| `neg.lock.overcommit.001` | 0 | 0 | 1 |
| `neg.lock.share.overlap.001` | 0 | 0 | 1 |
| `neg.ref.before_decl.001` | 0 | 0 | 1 |
| `neg.ref.undeclared.001` | 0 | 0 | 1 |
| `neg.type.undeclared.001` | 0 | 0 | 1 |
| `proc.assign.basic.001` | 1 | 0 | 0 |
| `proc.assign.compound.001` | 0 | 0 | 1 |
| `proc.break.001` | 0 | 0 | 1 |
| `proc.break.nested.001` | 0 | 0 | 1 |
| `proc.break.while.001` | 0 | 0 | 1 |
| `proc.compile_if.001` | 0 | 0 | 1 |
| `proc.continue.001` | 0 | 0 | 1 |
| `proc.exp_operator.001` | 0 | 0 | 1 |
| `proc.expr.arith.001` | 1 | 0 | 0 |
| `proc.expr.bitwise.001` | 0 | 0 | 1 |
| `proc.expr.cast.precedence.001` | 0 | 0 | 1 |
| `proc.expr.cond.001` | 1 | 0 | 0 |
| `proc.expr.logic.001` | 1 | 0 | 0 |
| `proc.field.rw.001` | 1 | 0 | 0 |
| `proc.func.component.001` | 0 | 0 | 1 |
| `proc.func.nested.001` | 0 | 0 | 1 |
| `proc.func.param.byvalue.001` | 0 | 0 | 1 |
| `proc.func.param.default.001` | 0 | 0 | 1 |
| `proc.func.recursion.001` | 0 | 0 | 1 |
| `proc.func.return.001` | 0 | 0 | 1 |
| `proc.func.void.001` | 0 | 0 | 1 |
| `proc.func.void_cast.001` | 0 | 0 | 1 |
| `proc.if.else.001` | 1 | 0 | 0 |
| `proc.if.elseif.001` | 1 | 0 | 0 |
| `proc.if.unbraced.001` | 1 | 0 | 0 |
| `proc.local.decl.001` | 1 | 0 | 0 |
| `proc.local.multi.001` | 0 | 0 | 1 |
| `proc.match.ranges.001` | 0 | 0 | 1 |
| `proc.match.values.001` | 0 | 0 | 1 |
| `proc.poll.repeat_while.001` | 0 | 0 | 1 |
| `proc.poll.while_true.001` | 0 | 0 | 1 |
| `proc.rand.input.001` | 0 | 0 | 8 |
| `proc.randomize_unsat.001` | 0 | 0 | 4 |
| `proc.randomize_with.001` | 0 | 0 | 32 |
| `proc.repeat.count.001` | 1 | 0 | 0 |
| `proc.repeat.index.001` | 0 | 0 | 1 |
| `proc.repeat.zero.001` | 1 | 0 | 0 |
| `proc.repeat_while.001` | 1 | 0 | 0 |
| `proc.return.exec.001` | 0 | 0 | 1 |
| `proc.rt.div.mod.001` | 1 | 0 | 0 |
| `proc.rt.extend.assign.001` | 1 | 0 | 0 |
| `proc.rt.shift.signed.001` | 0 | 0 | 1 |
| `proc.rt.sign.compare.001` | 0 | 1 | 0 |
| `proc.rt.trunc.assign.001` | 0 | 1 | 0 |
| `proc.rt.width.propagate.001` | 0 | 1 | 0 |
| `proc.scope.block.001` | 1 | 0 | 0 |
| `proc.scope.shadow.001` | 1 | 0 | 0 |
| `proc.while.001` | 0 | 0 | 1 |
| `proc.while.zero.001` | 0 | 0 | 1 |
| `proc.yield.single.001` | 0 | 0 | 1 |
| `resource.comp.pool.001` | 0 | 0 | 8 |
| `resource.lock.array.001` | 0 | 0 | 8 |
| `resource.lock.pool.001` | 0 | 0 | 8 |
| `resource.prevents_inference.001` | 0 | 0 | 8 |
| `resource.rand_attr.001` | 0 | 0 | 8 |
| `resource.select.lock.enum.001` | 0 | 0 | 8 |
| `resource.share.pool.001` | 0 | 0 | 8 |
| `sync.channel.depth.001` | 0 | 0 | 1 |
| `sync.channel.guard.001` | 0 | 0 | 1 |
| `sync.channel.try.001` | 0 | 0 | 1 |
| `types.array.index.001` | 0 | 0 | 1 |
| `types.array.oob.001` | 0 | 0 | 1 |
| `types.bitpack.001` | 0 | 0 | 1 |
| `types.cast.constraint.001` | 0 | 64 | 0 |
| `types.const.package.001` | 0 | 0 | 1 |
| `types.enum.match.001` | 0 | 0 | 1 |
| `types.enum.rand.001` | 0 | 0 | 64 |
| `types.enum.values.001` | 0 | 0 | 1 |
| `types.float.ops.001` | 0 | 0 | 1 |
| `types.list.methods.001` | 0 | 0 | 1 |
| `types.literal.type.001` | 0 | 64 | 0 |
| `types.map_set.methods.001` | 0 | 0 | 1 |
| `types.ref.fields.001` | 0 | 0 | 1 |
| `types.return.convert.001` | 0 | 0 | 1 |
| `types.string.match.001` | 0 | 0 | 1 |
| `types.string.methods.001` | 0 | 0 | 1 |
| `types.string.triple_quoted.001` | 0 | 0 | 1 |
| `types.struct.copy.001` | 0 | 0 | 1 |
| `types.struct.fields.001` | 0 | 0 | 1 |
| `types.struct.param.001` | 0 | 0 | 1 |
| `types.struct.return.001` | 0 | 0 | 1 |
| **Total** | **334** | **376** | **569** |
