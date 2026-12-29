# Getting Started

Choose the smallest environment that answers your question. Run commands from
the repository root. Local use does not require an Ozma Connect account.

For **OzmaDesk**, the [Linux preview](https://ozma.sh/#install) starts a
local controller and registers a desktop node. For a development controller
alone, follow the steps below. For media, rooms or other tasks, see the
[Ozma family guide](ozma-family.md).

## Controller only

Follow [Run the controller locally](../README.md#run-the-controller-locally)
for the SDK checkout, dependencies, UI and loopback start command. Open
`http://127.0.0.1:7380/ui/`. Sign in locally if prompted. Open **Set up Ozma**
or **Help**. A controller with no registered computers cannot start a session.
Stop this foreground process with Ctrl+C when finished.

## Review a session

Follow the [Windows tray and target guide](gui-configuration-alpha.md).
Select the intended computer and capabilities. Check the plan before requesting
access. Saving the setup saves choices only. Review access on the target, then
refresh approval and start explicitly. Verify the picture and permitted effects
separately. **End session** requests termination. Check the target before leaving;
closing a tab or a stalled viewer is insufficient evidence of input release.
If a reply is lost, check for a pending request or active session on the original
target before requesting another. Use an isolated test environment for control.

## VM demonstration

Use a disposable development host with QEMU, the required guest images,
controller dependencies and a built `ozma-node`. Review the [demo launcher](../demo/run_demo.sh)
and [VM script](../demo/start_vms.sh) for host and port assumptions. Stop any
separate test controller first. Do not run these commands against an existing desk.

```sh
bash demo/run_demo.sh --help
make demo
```

Use a second terminal at the repository root to inspect or stop the demo:

```sh
bash demo/run_demo.sh status
bash demo/run_demo.sh stop
```

The default launcher combines two guests, Rust VM nodes and a Python controller.
The [RISC-V and USB/IP harness](../dev/README.md) is a separate hardware-emulation
exercise with extra host permissions. Python soft nodes are a rollback option.

## Next steps

See the [documentation index](README.md) for architecture and providers, the
[alpha checklist](alpha-integration-review.md) for evidence requirements and
[privacy design](privacy.md) for the limits of the current claims.
