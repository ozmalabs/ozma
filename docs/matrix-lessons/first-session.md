# First session: control one computer from Setup

Use the controller’s browser to see one target desktop, click in a blank text
editor and type a short message. This Setup route supports video, keyboard and
mouse. Leave audio, microphone and clipboard off. No USB cables need to move.

## Before you start

- Sign in to an existing Ozma controller with permission to request sessions.
  Use HTTPS or localhost in a browser with WebTransport and H.264 WebCodecs
  support. The controller must serve the Setup viewer assets.
- Have the target operator confirm the registered node’s name and ID. Its
  desktop needs a working capture source, H.264 encoder, keyboard and absolute
  pointer input, and a WebTransport listener reachable from your browser.
- Ask the operator to open a blank text editor on the target and stay there to
  review access. Close sensitive windows before sharing the screen.

## Connect and check the result

1. Open **Setup** → **Control another computer**. Select the target node under
   **Computer**. Start from this controller. Under **Choose capabilities**, keep
   **Keyboard and mouse** enabled and **Listen to audio** off. If you loaded a
   saved setup, check **Expert** for microphone, clipboard and the starting point.
2. Select **Check if Ozma can do this**. Read the target ID and capture name.
   Look for **Browser WebTransport**, requirements `picture, input` and permission
   ceiling `view, control`. If you see **Native QUIC (separate Ozma client)**,
   stop here: that route needs a separate client. Checking creates a temporary
   plan; it grants no access.
3. Select **Accept plan and request access**. On the target, right-click the
   Ozma tray icon → **Review access on this computer**. Have the operator check
   the requester and permissions and approve only the expected request.
4. Back in Setup, select **Refresh approval status** and **Start approved
   session** before the displayed deadline. Check the granted permissions.
   Wait for **First picture drawn on this canvas.** Ask the operator to move
   the editor window and verify that you see it move. A session status alone
   cannot tell you whether frames reached the screen.
5. Click inside the editor in the remote picture, type `ozma 42`, then drag to
   select `42`. Ask the operator to confirm the text and selection locally.
   The controller may still report that the target effect is unverified:
   accepting an input event cannot establish what the application did with it.
6. Release the keys and mouse button. Select **End session**. Confirm that the
   viewer closes and the target operator can type and click normally, with no
   repeating keys or continuing drag. Discard the scratch document.

For a test record, note the time, target, route, granted permissions, live
picture change, local text/selection check and final state. **Expert session
details** shows the session reference and plan ID. Record any warnings verbatim;
keep tokens, offers and private screen contents out of reports. Image quality
limits are ceilings, not measurements of delivered frame rate or bitrate.

## Recover safely

| What happened | What to do |
| --- | --- |
| Target changed, disappeared or plan expired | Verify the registered node and its clock with the operator. End or deny any outstanding request. Select the intended node again, check a fresh plan and review the ID and route before accepting. |
| Admission reply was lost | If Setup offers a retry and the reviewed plan is still valid, repeat **Accept plan and request access** without changing choices or checking a new plan. The same admission should return the same session reference. Resolve an uncertain pending request on the target before creating another. |
| Approval pending or denied | Refresh approval status. Respect a denial. If the operator cannot identify the request, cancel it with **End session**. |
| No picture, frozen picture or no control | Stop sending input. Refresh session status and verify the target, granted control and viewer focus. Check browser support, viewer assets and reachability of the node’s WebTransport endpoint. End the session if still open. |
| Connection closed | Release local keys/buttons. Have the operator verify input release on the target. Use **Refresh session status** and end any remaining open session. If release is uncertain, stop here and have the operator resolve it locally. Otherwise check a fresh plan, request approval again and repeat the picture and input checks with a new session reference. |

## Developer regression check

From the repository root with the Rust node build prerequisites and controller
test dependencies installed in `.venv`:

```sh
PATH="$PWD/.venv/bin:$PATH" cargo test --locked -p ozma-node --test setup_recovery -- --ignored
```

This opt-in test runs the Python controller’s Setup routes against a loopback
Rust node with one session slot. It checks stale registration, duplicate
admission, consent, H.264 decode over WebTransport, release of a held key and
button on transport close, and a fresh approved connection. It uses a fresh
controller test client and app for each connection, synthetic capture, a fake
input sink and a Rust receiver. It does not exercise the browser UI, physical
hardware, real application input, audio or a network outage.
