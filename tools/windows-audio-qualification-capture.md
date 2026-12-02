# Windows audio qualification capture

`collect-windows-audio-qualification.ps1` records a read-only snapshot of the
Windows audio host for an Ozma qualification run. It writes versioned JSON with
the OS/build and architecture, Core Audio render/capture endpoint IDs, names,
states and mix formats, default endpoint IDs for all three Windows roles, and
the installed audio driver inventory with Windows' signed-driver metadata.

Run it from an elevated or ordinary PowerShell session; elevation is not
requested by the script:

```powershell
Set-ExecutionPolicy -Scope Process Bypass
.\tools\collect-windows-audio-qualification.ps1 -ReportPath .\artifacts\audio-host.json
```

The script does not install drivers, change defaults, open a playback or
capture stream, or alter endpoint settings. Endpoint format data comes from
`IAudioClient::GetMixFormat`; it is the endpoint's current shared-mode mix
format, not a complete list of formats accepted in exclusive mode. A format
query failure is retained on the endpoint record. Capability-level failures
are written under `capabilities` so partial reports can still be reviewed.

The driver `is_signed` and `signer` values come from
`Win32_PnPSignedDriver`. They are inventory metadata only; this collector does
not verify catalog membership, Microsoft kernel policy, Code Integrity
acceptance, redistribution rights, or driver package provenance.

This snapshot does **not** qualify acoustic output, application routing,
duplicate prevention, hot-plug recovery, endpoint notifications, latency,
clock drift, underruns, sleep/resume, Bluetooth/HDMI transitions, driver
install/update/rollback/removal, or application compatibility. Record those as
separate live-host qualification evidence. Keep the generated report with the
host's Windows version, device connections, and exact Ozma build used for each
manual test.
