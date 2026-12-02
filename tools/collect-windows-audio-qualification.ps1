# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
[CmdletBinding()]
param(
    [string] $ReportPath = (Join-Path (Get-Location) 'windows-audio-qualification.json')
)

$ErrorActionPreference = 'Stop'

if ($env:OS -ne 'Windows_NT') {
    throw 'This collector must run on Windows.'
}

$coreAudioSource = @'
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;

namespace Ozma.WindowsAudioQualification {
    [Flags]
    public enum DeviceState : uint { Active = 1, Disabled = 2, NotPresent = 4, Unplugged = 8 }
    public enum DataFlow { Render = 0, Capture = 1, All = 2 }
    public enum Role { Console = 0, Multimedia = 1, Communications = 2 }

    [ComImport, Guid("BCDE0395-E52F-467C-8E3D-C4579291692E")]
    public class MMDeviceEnumeratorComObject { }

    [ComImport, Guid("A95664D2-9614-4F35-A746-DE8DB63617E6"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    public interface IMMDeviceEnumerator {
        int EnumAudioEndpoints(DataFlow flow, DeviceState mask, out IMMDeviceCollection devices);
        int GetDefaultAudioEndpoint(DataFlow flow, Role role, out IMMDevice device);
        int GetDevice([MarshalAs(UnmanagedType.LPWStr)] string id, out IMMDevice device);
        int RegisterEndpointNotificationCallback(IntPtr callback);
        int UnregisterEndpointNotificationCallback(IntPtr callback);
    }

    [ComImport, Guid("0BD7A1BE-7A1A-44DB-8397-CC5392387B5E"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    public interface IMMDeviceCollection {
        int GetCount(out uint count);
        int Item(uint index, out IMMDevice device);
    }

    [ComImport, Guid("D666063F-1587-4E43-81F1-B948E807363F"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    public interface IMMDevice {
        int Activate(ref Guid iid, uint context, IntPtr activationParams, [MarshalAs(UnmanagedType.IUnknown)] out object instance);
        int OpenPropertyStore(uint access, out IPropertyStore store);
        int GetId(out IntPtr id);
        int GetState(out DeviceState state);
    }

    [StructLayout(LayoutKind.Sequential)]
    public struct PropertyKey { public Guid format; public uint id; }

    [StructLayout(LayoutKind.Explicit)]
    public struct PropVariant {
        [FieldOffset(0)] public ushort type;
        [FieldOffset(8)] public IntPtr pointer;
    }

    [ComImport, Guid("886D8EEB-8CF2-4446-8D02-CDBA1DBDCf99"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    public interface IPropertyStore {
        int GetCount(out uint count);
        int GetAt(uint index, out PropertyKey key);
        int GetValue(ref PropertyKey key, out PropVariant value);
        int SetValue(ref PropertyKey key, ref PropVariant value);
        int Commit();
    }

    [StructLayout(LayoutKind.Sequential)]
    public struct WaveFormatEx {
        public ushort formatTag;
        public ushort channels;
        public uint samplesPerSec;
        public uint avgBytesPerSec;
        public ushort blockAlign;
        public ushort bitsPerSample;
        public ushort extraSize;
    }

    [ComImport, Guid("1CB9AD4C-DBFA-4c32-B178-C2F568A703B2"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    public interface IAudioClient {
        int Initialize(int shareMode, int streamFlags, long bufferDuration, long periodicity, IntPtr format, IntPtr sessionGuid);
        int GetBufferSize(out uint frames);
        int GetStreamLatency(out long latency);
        int GetCurrentPadding(out uint padding);
        int IsFormatSupported(int shareMode, IntPtr format, out IntPtr closestMatch);
        int GetMixFormat(out IntPtr format);
        int GetDevicePeriod(out long defaultPeriod, out long minimumPeriod);
        int Start(); int Stop(); int Reset(); int SetEventHandle(IntPtr handle);
        int GetService(ref Guid iid, [MarshalAs(UnmanagedType.IUnknown)] out object service);
    }

    public sealed class EndpointInfo {
        public string Id;
        public string Name;
        public string State;
        public ushort? Channels;
        public uint? SampleRate;
        public ushort? BitsPerSample;
        public ushort? FormatTag;
        public string QueryError;
        public string FormatError;
    }

    public static class Enumerator {
        static string StateName(DeviceState state) {
            if (state == DeviceState.Active) return "active";
            if (state == DeviceState.Disabled) return "disabled";
            if (state == DeviceState.NotPresent) return "not_present";
            if (state == DeviceState.Unplugged) return "unplugged";
            return state.ToString();
        }

        static string FriendlyName(IMMDevice device) {
            IPropertyStore store = null;
            try {
                Marshal.ThrowExceptionForHR(device.OpenPropertyStore(0, out store));
                PropertyKey key = new PropertyKey { format = new Guid("A45C254E-DF1C-4EFD-8020-67D146A850E0"), id = 14 };
                PropVariant value;
                Marshal.ThrowExceptionForHR(store.GetValue(ref key, out value));
                if (value.type == 31 && value.pointer != IntPtr.Zero) return Marshal.PtrToStringUni(value.pointer);
                return "";
            } finally {
                if (store != null) Marshal.ReleaseComObject(store);
            }
        }

        static EndpointInfo ReadEndpoint(IMMDevice device) {
            EndpointInfo info = new EndpointInfo();
            IntPtr nativeId = IntPtr.Zero;
            IAudioClient client = null;
            IntPtr format = IntPtr.Zero;
            try {
                Marshal.ThrowExceptionForHR(device.GetId(out nativeId));
                info.Id = Marshal.PtrToStringUni(nativeId);
                DeviceState state;
                Marshal.ThrowExceptionForHR(device.GetState(out state));
                info.State = StateName(state);
                info.Name = FriendlyName(device);
                object instance;
                Guid iid = new Guid("1CB9AD4C-DBFA-4c32-B178-C2F568A703B2");
                Marshal.ThrowExceptionForHR(device.Activate(ref iid, 23, IntPtr.Zero, out instance));
                client = (IAudioClient)instance;
                Marshal.ThrowExceptionForHR(client.GetMixFormat(out format));
                WaveFormatEx mix = (WaveFormatEx)Marshal.PtrToStructure(format, typeof(WaveFormatEx));
                info.Channels = mix.channels;
                info.SampleRate = mix.samplesPerSec;
                info.BitsPerSample = mix.bitsPerSample;
                info.FormatTag = mix.formatTag;
            } catch (Exception ex) {
                info.QueryError = ex.GetType().Name + ": " + ex.Message;
                if (info.Id != null && info.Name != null) info.FormatError = info.QueryError;
            } finally {
                if (format != IntPtr.Zero) Marshal.FreeCoTaskMem(format);
                if (client != null) Marshal.ReleaseComObject(client);
                if (nativeId != IntPtr.Zero) Marshal.FreeCoTaskMem(nativeId);
            }
            return info;
        }

        public static EndpointInfo[] GetEndpoints(DataFlow flow) {
            IMMDeviceEnumerator enumerator = null;
            IMMDeviceCollection collection = null;
            List<EndpointInfo> result = new List<EndpointInfo>();
            try {
                enumerator = (IMMDeviceEnumerator)new MMDeviceEnumeratorComObject();
                Marshal.ThrowExceptionForHR(enumerator.EnumAudioEndpoints(flow, (DeviceState)15, out collection));
                uint count;
                Marshal.ThrowExceptionForHR(collection.GetCount(out count));
                for (uint i = 0; i < count; i++) {
                    IMMDevice device = null;
                    try {
                        Marshal.ThrowExceptionForHR(collection.Item(i, out device));
                        result.Add(ReadEndpoint(device));
                    } finally {
                        if (device != null) Marshal.ReleaseComObject(device);
                    }
                }
                return result.ToArray();
            } finally {
                if (collection != null) Marshal.ReleaseComObject(collection);
                if (enumerator != null) Marshal.ReleaseComObject(enumerator);
            }
        }

        public static string GetDefaultEndpointId(DataFlow flow, Role role) {
            IMMDeviceEnumerator enumerator = null;
            IMMDevice device = null;
            IntPtr id = IntPtr.Zero;
            try {
                enumerator = (IMMDeviceEnumerator)new MMDeviceEnumeratorComObject();
                Marshal.ThrowExceptionForHR(enumerator.GetDefaultAudioEndpoint(flow, role, out device));
                Marshal.ThrowExceptionForHR(device.GetId(out id));
                return Marshal.PtrToStringUni(id);
            } finally {
                if (id != IntPtr.Zero) Marshal.FreeCoTaskMem(id);
                if (device != null) Marshal.ReleaseComObject(device);
                if (enumerator != null) Marshal.ReleaseComObject(enumerator);
            }
        }
    }
}
'@

$report = [ordered]@{
    schema_version = 1
    collected_at_utc = [DateTime]::UtcNow.ToString('o')
    host = $null
    capabilities = [ordered]@{}
    endpoints = [ordered]@{ render = @(); capture = @() }
    defaults = [ordered]@{ render = [ordered]@{}; capture = [ordered]@{} }
    audio_drivers = @()
    scope = 'Read-only inventory snapshot. This does not test acoustic output, hot-plug recovery, routing, latency, drift, sleep/resume, driver installation lifecycle, or application compatibility.'
}

try {
    $os = Get-CimInstance -ClassName Win32_OperatingSystem
    $report.host = [ordered]@{
        computer_name = $env:COMPUTERNAME
        os_caption = $os.Caption
        os_version = $os.Version
        os_build = $os.BuildNumber
        os_architecture = $os.OSArchitecture
        process_architecture = $env:PROCESSOR_ARCHITECTURE
        is_64_bit_process = [Environment]::Is64BitProcess
    }
    $report.capabilities.host = @{ status = 'collected' }
} catch {
    $report.capabilities.host = @{ status = 'failed'; error = $_.Exception.Message }
}

try {
    Add-Type -TypeDefinition $coreAudioSource -Language CSharp
    foreach ($direction in @(@{ name = 'render'; flow = [Ozma.WindowsAudioQualification.DataFlow]::Render }, @{ name = 'capture'; flow = [Ozma.WindowsAudioQualification.DataFlow]::Capture })) {
        try {
            $report.endpoints[$direction.name] = @([Ozma.WindowsAudioQualification.Enumerator]::GetEndpoints($direction.flow) | ForEach-Object {
                [ordered]@{
                    id = $_.Id
                    name = $_.Name
                    state = $_.State
                    mix_format = if ($null -ne $_.Channels) { [ordered]@{ channels = $_.Channels; sample_rate_hz = $_.SampleRate; bits_per_sample = $_.BitsPerSample; format_tag = $_.FormatTag } } else { $null }
                    query_error = $_.QueryError
                    format_error = $_.FormatError
                }
            })
            $report.capabilities["$($direction.name)_endpoints"] = @{ status = 'collected'; count = $report.endpoints[$direction.name].Count }
            $formatFailures = @($report.endpoints[$direction.name] | Where-Object { $_.format_error })
            if ($formatFailures.Count -eq 0) {
                $report.capabilities["$($direction.name)_mix_format"] = @{ status = 'collected'; count = $report.endpoints[$direction.name].Count }
            } else {
                $report.capabilities["$($direction.name)_mix_format"] = @{
                    status = 'partial'
                    count = $report.endpoints[$direction.name].Count - $formatFailures.Count
                    failures = @($formatFailures | ForEach-Object { @{ endpoint_id = $_.id; error = $_.format_error } })
                }
            }
        } catch {
            $report.capabilities["$($direction.name)_endpoints"] = @{ status = 'failed'; error = $_.Exception.Message }
            $report.capabilities["$($direction.name)_mix_format"] = @{ status = 'unavailable'; reason = 'endpoint enumeration failed' }
        }
        foreach ($role in [Enum]::GetNames([Ozma.WindowsAudioQualification.Role])) {
            try {
                $roleValue = [Enum]::Parse([Ozma.WindowsAudioQualification.Role], $role)
                $report.defaults[$direction.name][$role.ToLowerInvariant()] = [Ozma.WindowsAudioQualification.Enumerator]::GetDefaultEndpointId($direction.flow, $roleValue)
                $report.capabilities["default_$($direction.name)_$($role.ToLowerInvariant())"] = @{ status = 'collected' }
            } catch {
                $report.defaults[$direction.name][$role.ToLowerInvariant()] = $null
                $report.capabilities["default_$($direction.name)_$($role.ToLowerInvariant())"] = @{ status = 'failed'; error = $_.Exception.Message }
            }
        }
    }
    $endpointStatuses = @(
        $report.capabilities.render_endpoints.status,
        $report.capabilities.capture_endpoints.status
    )
    if ($endpointStatuses | Where-Object { $_ -notin @('collected', 'partial') }) {
        $report.capabilities.core_audio = @{
            status = 'failed'
            reason = 'one or more endpoint inventories could not be enumerated'
        }
    } else {
        $supportingStatuses = @(
            $report.capabilities.render_mix_format.status,
            $report.capabilities.capture_mix_format.status
        )
        foreach ($role in @('console', 'multimedia', 'communications')) {
            $supportingStatuses += $report.capabilities["default_render_$role"].status
            $supportingStatuses += $report.capabilities["default_capture_$role"].status
        }
        if ($supportingStatuses | Where-Object { $_ -ne 'collected' }) {
            $report.capabilities.core_audio = @{ status = 'partial' }
        } else {
            $report.capabilities.core_audio = @{ status = 'collected' }
        }
    }
} catch {
    $report.capabilities.core_audio = @{ status = 'failed'; error = $_.Exception.Message }
}

try {
    $report.audio_drivers = @(Get-CimInstance -ClassName Win32_PnPSignedDriver | Where-Object {
        $_.DeviceClass -in @('MEDIA', 'AudioEndpoint') -or $_.DeviceName -match '(?i)audio|sound|speaker|microphone|headset'
    } | ForEach-Object {
        [ordered]@{
            device_name = $_.DeviceName
            device_class = $_.DeviceClass
            device_id = $_.DeviceID
            driver_provider = $_.DriverProviderName
            driver_version = $_.DriverVersion
            inf_name = $_.InfName
            is_signed = $_.IsSigned
            signer = $_.Signer
        }
    })
    $report.capabilities.audio_driver_inventory = @{ status = 'collected'; count = $report.audio_drivers.Count; signature_fields = 'Win32_PnPSignedDriver IsSigned and Signer metadata; no independent package or kernel-policy verification was performed.' }
} catch {
    $report.capabilities.audio_driver_inventory = @{ status = 'failed'; error = $_.Exception.Message }
}

$fullPath = [IO.Path]::GetFullPath($ReportPath)
$parent = Split-Path -Parent $fullPath
if ($parent -and -not (Test-Path -LiteralPath $parent)) { New-Item -ItemType Directory -Path $parent -Force | Out-Null }
$json = $report | ConvertTo-Json -Depth 12
Set-Content -LiteralPath $fullPath -Value $json -Encoding utf8
$json
