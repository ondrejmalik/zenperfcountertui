# Build with a Windows SDK and Visual Studio C++ Build Tools. Install/Upgrade/Uninstall
# additionally require an elevated, native 64-bit PowerShell session.
[CmdletBinding()]
param(
    [Parameter(Position = 0)]
    [ValidateSet('Build', 'Install', 'Upgrade', 'Uninstall')]
    [string] $Action = 'Build'
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

$providerGuid = '{68D42D12-06D9-4B3A-8AD7-A250B219F7D3}'
$providerKey = "HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Perflib\_V2Providers\$providerGuid"
$manifest = Join-Path $PSScriptRoot 'zen2top-singleton.man'
$buildDir = Join-Path (Split-Path (Split-Path $PSScriptRoot)) 'target\rtss-singleton'
$dllName = 'zen2top-singleton.dll'

function Invoke-Checked([string] $Executable, [string[]] $Arguments) {
    & $Executable @Arguments
    if ($LASTEXITCODE -ne 0) {
        throw "$Executable failed with exit code $LASTEXITCODE."
    }
}

function Build-Resources {
    $sdkRoot = Join-Path ${env:ProgramFiles(x86)} 'Windows Kits\10\bin'
    $sdk = Get-ChildItem -LiteralPath $sdkRoot -Directory |
        Where-Object { $_.Name -match '^\d+\.\d+\.\d+\.\d+$' } |
        Sort-Object { [version]$_.Name } -Descending |
        Where-Object {
            (Test-Path -LiteralPath (Join-Path $_.FullName 'x64\ctrpp.exe')) -and
            (Test-Path -LiteralPath (Join-Path $_.FullName 'x64\rc.exe'))
        } | Select-Object -First 1
    if (-not $sdk) { throw 'Install a Windows 10/11 SDK containing x64 ctrpp.exe and rc.exe.' }

    $vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'
    if (-not (Test-Path -LiteralPath $vswhere)) { throw 'Install Visual Studio C++ Build Tools (vswhere.exe is missing).' }
    $vs = & $vswhere -latest -products '*' -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
    if ($LASTEXITCODE -ne 0 -or -not $vs) { throw 'Visual Studio x64 C++ Build Tools were not found.' }
    $msvcRoot = Join-Path $vs 'VC\Tools\MSVC'
    $msvc = Get-ChildItem -LiteralPath $msvcRoot -Directory |
        Where-Object { $_.Name -match '^\d+\.\d+\.\d+(\.\d+)?$' } |
        Sort-Object { [version]$_.Name } -Descending |
        Where-Object { Test-Path -LiteralPath (Join-Path $_.FullName 'bin\Hostx64\x64\link.exe') } |
        Select-Object -First 1
    if (-not $msvc) { throw 'MSVC x64 link.exe was not found.' }

    $sdkBin = Join-Path $sdk.FullName 'x64'
    $link = Join-Path $msvc.FullName 'bin\Hostx64\x64\link.exe'
    New-Item -ItemType Directory -Force -Path $buildDir | Out-Null
    $header = Join-Path $buildDir 'provider.h'
    $rc = Join-Path $buildDir 'provider.rc'
    $res = Join-Path $buildDir 'provider.res'
    $dll = Join-Path $buildDir $dllName
    Invoke-Checked (Join-Path $sdkBin 'ctrpp.exe') @('-o', $header, '-rc', $rc, $manifest)
    Invoke-Checked (Join-Path $sdkBin 'rc.exe') @('/nologo', '/l', '409', '/fo', $res, $rc)
    # Resource-only DLL: no executable entry point or provider code. The running
    # zen2top process supplies data via the PerfLib v2 provider APIs.
    Invoke-Checked $link @('/NOLOGO', '/DLL', '/NOENTRY', '/MACHINE:X64', "/OUT:$dll", $res)
    Write-Host "Built $dll"
}

if ($Action -eq 'Build') {
    Build-Resources
    return
}

if (-not [Environment]::Is64BitProcess) { throw 'Use native 64-bit PowerShell.' }
$principal = New-Object Security.Principal.WindowsPrincipal([Security.Principal.WindowsIdentity]::GetCurrent())
if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    throw 'Install, Upgrade and Uninstall require an elevated PowerShell session.'
}

if ($Action -eq 'Uninstall') {
    if (Test-Path -LiteralPath $providerKey) {
        Invoke-Checked (Join-Path $env:SystemRoot 'System32\unlodctr.exe') @("/g:$providerGuid")
        if (Test-Path -LiteralPath $providerKey) { throw 'zen2top counter provider is still registered.' }
    }
    Write-Host 'zen2top counter provider is unregistered. Installed resource files are retained for reuse.'
    return
}

# Keep resources in a durable location with Program Files permissions. PerfLib
# clients still need these files after the source worktree is moved or removed.
$installDir = Join-Path $env:ProgramFiles 'zen2top\rtss-singleton'
$installedManifest = Join-Path $installDir (Split-Path -Leaf $manifest)
$installedDll = Join-Path $installDir $dllName
$registered = Test-Path -LiteralPath $providerKey
if ($registered -and $Action -ne 'Upgrade') {
    throw 'zen2top counter provider is already registered. Run manage.ps1 Upgrade from elevated PowerShell.'
}
if (@(Get-Process -Name zen2top -ErrorAction SilentlyContinue).Count -gt 0) {
    throw 'Close running zen2top sessions before installing or upgrading its RTSS provider.'
}
# Build successfully before touching a working registration.
Build-Resources
$backup = $null
if ($registered) {
    $registeredIdentity = (Get-ItemProperty -LiteralPath $providerKey -Name ApplicationIdentity).ApplicationIdentity
    if ($registeredIdentity -ne $installedDll) {
        throw "Unexpected registered resource path: $registeredIdentity; refusing to replace it."
    }
    if (-not (Test-Path -LiteralPath $installedManifest) -or -not (Test-Path -LiteralPath $installedDll)) {
        throw 'Previous provider resources are missing; cannot safely back up registration.'
    }
    $backup = Join-Path $installDir ('backup-' + [guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Path $backup | Out-Null
    Copy-Item -LiteralPath $installedManifest, $installedDll -Destination $backup
    Invoke-Checked (Join-Path $env:SystemRoot 'System32\unlodctr.exe') @("/g:$providerGuid")
    if (Test-Path -LiteralPath $providerKey) { throw 'Previous provider is still registered; refusing to overwrite its files.' }
}
try {
    New-Item -ItemType Directory -Force -Path $installDir | Out-Null
    Copy-Item -LiteralPath (Join-Path $buildDir $dllName) -Destination $installDir -Force
    Copy-Item -LiteralPath $manifest -Destination $installDir -Force
    Invoke-Checked (Join-Path $env:SystemRoot 'System32\lodctr.exe') @("/m:$installedManifest")
    if (-not (Test-Path -LiteralPath $providerKey)) { throw 'zen2top counter provider registration was not found after lodctr.' }
    $registeredIdentity = (Get-ItemProperty -LiteralPath $providerKey -Name ApplicationIdentity).ApplicationIdentity
    if ($registeredIdentity -ne $installedDll) {
        throw "Unexpected registered resource path: $registeredIdentity"
    }
} catch {
    $upgradeError = $_
    if ($backup) {
        try {
            if (Test-Path -LiteralPath $providerKey) {
                Invoke-Checked (Join-Path $env:SystemRoot 'System32\unlodctr.exe') @("/g:$providerGuid")
            }
            Copy-Item -LiteralPath (Join-Path $backup $dllName), (Join-Path $backup (Split-Path -Leaf $manifest)) -Destination $installDir -Force
            Invoke-Checked (Join-Path $env:SystemRoot 'System32\lodctr.exe') @("/m:$installedManifest")
            if (-not (Test-Path -LiteralPath $providerKey)) { throw 'Rollback registration was not found.' }
            Write-Warning "Restored previous provider from $backup."
        } catch {
            throw "Provider upgrade failed: $upgradeError. Rollback failed: $_. Backup: $backup"
        }
    }
    throw $upgradeError
}
Write-Host "Registered zen2top counter provider using $installDir"
if ($backup) { Write-Host "Previous provider backed up in $backup" }
