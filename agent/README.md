# Legacy agent

> **Legacy rollback path:** this tree is frozen for the Rust node cutover. Accept
> security fixes and critical compatibility repairs only; new features belong
> in `ozma-node --profile desktop` or `ozma-desktop`. Keep this tree available
> for the one-release rollback until the cutover deletion gates are met.

The Python desktop agent and its platform helpers are retained temporarily for
the one-release rollback. The replacement desktop runtime is `ozma-node
--profile desktop`; the Windows notification-area shell is `ozma-desktop`.

Do not treat this legacy tree as the location for new product work. Before the
rollback window closes, follow the deletion criteria in
[`docs/phase4-cutover-audit.md`](../docs/phase4-cutover-audit.md).
