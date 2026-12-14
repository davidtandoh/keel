# Review an offline benchmark change

The synthetic Spec 14 scorecard records three baseline acceptances and one
challenger acceptance across three paired reviews. This example proposes
restoring the baseline model for review. Each attempt has a ceiling of
250,000 microdollars.

Run from the Keel crate directory with the built `keel` binary on PATH.
The example uses Bash and `jq`. Keep the project fixtures intact by copying
the canonical config into a new scratch directory.

```bash
scratch=$(mktemp -d)
cp examples/proposals/config.json "$scratch/config.json"
location=(--config "$scratch/config.json" --store "$scratch/store")
inputs=(--suite examples/benchmarks/suite.json --results examples/benchmarks/results.json
        --evidence examples/proposals/evidence.json --active-epoch 1
        --change examples/proposals/change.json)

keel proposals plan "${location[@]}" "${inputs[@]}" --json
keel proposals propose "${location[@]}" "${inputs[@]}" --apply > "$scratch/proposal.json"
id=$(jq -er .id "$scratch/proposal.json")
keel proposals status "${location[@]}" --id "$id" --json

keel proposals reject "${location[@]}" --id "$id" --owner reviewer --decision 1 --apply
keel proposals approve "${location[@]}" --id "$id" --owner reviewer --decision 2 --apply > "$scratch/grant.json"

keel proposals apply "${location[@]}" --grant "$scratch/grant.json" --json
keel proposals apply "${location[@]}" --grant "$scratch/grant.json" --apply
keel rollback "${location[@]}" --grant "$scratch/grant.json" --json
keel rollback "${location[@]}" --grant "$scratch/grant.json" --apply
keel proposals status "${location[@]}" --id "$id" --json
```

For a new comparison, freeze the active epoch, case ID, accepted/planned
counts for each arm and SHA-256 of the compact, sorted Spec 14 scorecard in
the evidence file. Keel recomputes that score from the suite and results.
The default criterion requires fewer challenger acceptances in the selected
case. Use `--criterion improvement` for more challenger acceptances. Use
`--cap` to set the operator ceiling in integer microdollars.

The change declares the case ID, the full replacement JSON object and
`max_microdollars_per_attempt`. The initial scratch config uses compact JSON
with sorted keys and no trailing newline, so its canonical hash also identifies
the exact bytes rollback will restore.

Keep the store and grant receipt with the scratch config. The proposal ID
is the hash of the three-field key. The approval receipt binds the exact
stored proposal bytes. The apply event in `store/audit.jsonl` consumes that
grant. Rollback preserves this event and both owner decisions. Each command
defaults to preview. An explicit `--apply` records an attempted transition,
including a refusal. Run one operation at a time in an operator-owned scratch
directory as specified in [Spec 19](../../docs/specs/19-benchmark-change-proposals.md).
