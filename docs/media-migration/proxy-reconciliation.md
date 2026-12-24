# INT-1 proxy reconciliation

The provisional replay's original INT-1 verdict remains **GATE FAIL**.
Run this supplementary check from the integration checkout root:

```sh
ozma-controller/gate/int1/reconcile_proxy.py --gate /tmp/opencode/provisional-glolbovh/core-all-evu15Qex/gate
```

The command reads the saved gate and repository inputs and emits JSON on stdout.
It runs no controller or replay target. For another capture, supply its complete
gate directory (`edge/`, `direct/`, `extra/`, `report.md`). Keep the capture
unchanged during the check.

1. For all 16 scenarios on each side, check record and step identities and
   reproduce `comparison.json` with the original C0 `compare_records` and
   repository baseline. Run `judge.cmd_judge` with the original C1, C2/C3 and
   INT-1 inputs, no output file, and require the saved report to match.
2. Require `check_proxy_differences.check(..., all_c0=True)` to succeed.
   Its D3, D4 and event checks remain separate from the 17 proxy steps.
   Each `proxy_steps` row gives the exact rejection, scenario, index, name,
   step-relative paths, node IDs and observed URL pairs. Restoring only the
   listed URLs in a copy must recover the entire baseline step, including JSON
   value types.
3. Compare every raw failure line with the expected body errors as multisets.
   Duplicates count. `residual_rejections` lists unmatched raw failures;
   `missing_rejections` lists expected errors absent from the raw failures.
   Other differences already classified by INT-1 retain their original status.

For the capture above, exit **0**, `reconciled: true`, `raw_gate: "FAIL"`:
17 raw rejections, 17 matched steps, 21 validated fields, both unmatched
lists empty. Step 11 of `01-register-profiles` accounts for four fields and
step 28 of `11-restart-recovery` for two; each other step has one.
Exit **1** indicates a mismatch or invalid evidence. When verification fails
before matching, inspect `errors`; no correspondence is certified. This checks
the saved evidence under the original comparator's tolerances. It does not
establish capture provenance or authorize a change to gate acceptance.

```sh
python3 -B -m unittest discover -s ozma-controller/gate/int1 -p 'test_*proxy*.py'
```

The reconciliation tests use temporary synthetic records and substitute the
judge's printed output. The capture command above exercises the original judge.
