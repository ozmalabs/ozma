# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [string] $PackageDirectory,

    [string] $SignToolPath = 'signtool.exe',

    [string] $ReportPath
)

$ErrorActionPreference = 'Stop'

function Invoke-SignToolVerify {
    param(
        [Parameter(Mandatory = $true)] [string[]] $Arguments,
        [Parameter(Mandatory = $true)] [string] $Label
    )

    $output = & $SignToolPath @Arguments 2>&1
    $exitCode = $LASTEXITCODE
    $text = ($output | ForEach-Object { $_.ToString() }) -join [Environment]::NewLine
    if ($exitCode -ne 0) {
        throw "SignTool verification failed for ${Label} (exit $exitCode):`n$text"
    }
    return $text
}

$root = (Resolve-Path -LiteralPath $PackageDirectory).Path
$signTool = (Get-Command $SignToolPath -ErrorAction Stop).Source

function Get-PackageRelativePath {
    param([Parameter(Mandatory = $true)] [string] $Path)
    $fullPath = [IO.Path]::GetFullPath($Path)
    $prefix = $root.TrimEnd([IO.Path]::DirectorySeparatorChar, [IO.Path]::AltDirectorySeparatorChar) + [IO.Path]::DirectorySeparatorChar
    if (-not $fullPath.StartsWith($prefix, [StringComparison]::OrdinalIgnoreCase)) {
        throw "Path '$fullPath' is outside package root '$root'."
    }
    return $fullPath.Substring($prefix.Length)
}

$infs = @(Get-ChildItem -LiteralPath $root -Filter '*.inf' -File -Recurse)
if ($infs.Count -ne 1) {
    throw "Expected exactly one INF in '$root'; found $($infs.Count). Verify one architecture/package at a time."
}
$inf = $infs[0]
$infText = Get-Content -LiteralPath $inf.FullName -Raw
$catalogNames = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::OrdinalIgnoreCase)
foreach ($match in [regex]::Matches($infText, '(?im)^\s*CatalogFile(?:\.[^=\r\n]+)?\s*=\s*([^;\r\n]+)')) {
    $name = ($match.Groups[1].Value -replace '\s*;.*$', '').Trim().Trim('"')
    if ($name) { [void] $catalogNames.Add($name) }
}
if ($catalogNames.Count -ne 1) {
    throw "Expected exactly one catalog filename in '$($inf.Name)'; found $($catalogNames.Count). Resolve decorated catalogs explicitly before verification."
}
$catalogName = @($catalogNames)[0]
$catalog = Join-Path $inf.DirectoryName $catalogName
if (-not (Test-Path -LiteralPath $catalog -PathType Leaf)) {
    throw "INF catalog '$catalogName' was not found beside '$($inf.Name)'."
}

$driverFiles = @(Get-ChildItem -LiteralPath $inf.DirectoryName -Filter '*.sys' -File -Recurse)
if ($driverFiles.Count -eq 0) {
    throw "No SYS driver binaries found beside '$($inf.Name)'."
}

$verification = [System.Collections.Generic.List[object]]::new()
$catalogSignature = Invoke-SignToolVerify -Arguments @('verify', '/kp', '/v', $catalog) -Label $catalogName
$verification.Add([pscustomobject]@{
    file = Get-PackageRelativePath $catalog
    sha256 = (Get-FileHash -LiteralPath $catalog -Algorithm SHA256).Hash.ToLowerInvariant()
    verification = 'kernel_policy_catalog_signature'
    output = $catalogSignature
})

$packageFiles = @($inf) + @($driverFiles)
foreach ($file in $packageFiles) {
    $relative = Get-PackageRelativePath $file.FullName
    $result = Invoke-SignToolVerify -Arguments @('verify', '/kp', '/v', '/c', $catalog, $file.FullName) -Label $relative
    $verification.Add([pscustomobject]@{
        file = $relative
        sha256 = (Get-FileHash -LiteralPath $file.FullName -Algorithm SHA256).Hash.ToLowerInvariant()
        verification = 'kernel_policy_catalog_membership'
        output = $result
    })
}

$report = [pscustomobject]@{
    schema_version = 1
    verified_at_utc = [DateTime]::UtcNow.ToString('o')
    machine = [pscustomobject]@{
        computer_name = $env:COMPUTERNAME
        os_caption = (Get-CimInstance Win32_OperatingSystem).Caption
        os_version = [Environment]::OSVersion.Version.ToString()
        process_architecture = $env:PROCESSOR_ARCHITECTURE
    }
    signtool_path = $signTool
    package_root = $root
    inf = Get-PackageRelativePath $inf.FullName
    catalog = Get-PackageRelativePath $catalog
    drivers = @($driverFiles | ForEach-Object { Get-PackageRelativePath $_.FullName })
    checks = @($verification)
    scope = 'SignTool kernel-policy catalog signature and package membership checks; not an install, redistribution, WHQL, or cross-OS certification result.'
}

$json = $report | ConvertTo-Json -Depth 8
if ($ReportPath) {
    $reportDirectory = Split-Path -Parent $ReportPath
    if ($reportDirectory) { New-Item -ItemType Directory -Force -Path $reportDirectory | Out-Null }
    Set-Content -LiteralPath $ReportPath -Value $json -Encoding utf8
}
$json
