# Build and install the zen2top TrafficMonitor plugin DLL and optionally
# exclude TrafficMonitor.exe from RTSS hooking.
# Build requires a Windows SDK and Visual Studio x64 C++ Build Tools.
# Install/Uninstall write into Program Files and require elevation.
[CmdletBinding()]
param(
    [Parameter(Position = 0)]
    [ValidateSet('Build', 'Test', 'Install', 'Uninstall')]
    [string] $Action = 'Build',

    [string] $TrafficMonitorDir = "$env:ProgramFiles\TrafficMonitor",
    [string] $TrafficMonitorConfigDir = "$env:APPDATA\TrafficMonitor",
    [string] $RtssProfilesDir = "${env:ProgramFiles(x86)}\RivaTuner Statistics Server\Profiles",
    [switch] $SkipRtssExclude,
    [switch] $NoRestart
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

$repoRoot = Split-Path (Split-Path $PSScriptRoot)
$sourceCpp = Join-Path $PSScriptRoot 'zen2top_tm_plugin.cpp'
$buildDir = Join-Path $repoRoot 'target\traffic-monitor'
$dllName = 'zen2topTrafficMonitor.dll'
$defaultPluginItems = @('zen2top_stalls', 'zen2top_pipeline_stalls', 'zen2top_ipc', 'zen2top_l3_hit')

function Test-Elevated {
    $principal = [Security.Principal.WindowsPrincipal]::new(
        [Security.Principal.WindowsIdentity]::GetCurrent()
    )
    return $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
}

function Invoke-Checked([string] $Executable, [string[]] $Arguments) {
    $output = & $Executable @Arguments 2>&1
    if ($output) {
        $output | ForEach-Object { Write-Host $_ }
    }
    if ($LASTEXITCODE -ne 0) {
        throw "$Executable failed with exit code $LASTEXITCODE."
    }
}

function Build-Plugin {
    $sdkIncludeRoot = Join-Path ${env:ProgramFiles(x86)} 'Windows Kits\10\Include'
    $sdkLibRoot = Join-Path ${env:ProgramFiles(x86)} 'Windows Kits\10\Lib'
    $sdkVer = Get-ChildItem -LiteralPath $sdkIncludeRoot -Directory |
        Where-Object { $_.Name -match '^\d+\.\d+\.\d+\.\d+$' } |
        Sort-Object { [version]$_.Name } -Descending |
        Where-Object {
            (Test-Path -LiteralPath (Join-Path $_.FullName 'um\windows.h')) -and
            (Test-Path -LiteralPath (Join-Path $sdkLibRoot "$($_.Name)\um\x64\gdi32.lib"))
        } | Select-Object -First 1
    if (-not $sdkVer) {
        throw 'Install a Windows 10/11 SDK with x64 headers and libraries.'
    }

    $vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'
    if (-not (Test-Path -LiteralPath $vswhere)) {
        throw 'Install Visual Studio C++ Build Tools (vswhere.exe is missing).'
    }
    $vs = & $vswhere -latest -products '*' -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
    if ($LASTEXITCODE -ne 0 -or -not $vs) {
        throw 'Visual Studio x64 C++ Build Tools were not found.'
    }
    $msvcRoot = Join-Path $vs 'VC\Tools\MSVC'
    $msvc = Get-ChildItem -LiteralPath $msvcRoot -Directory |
        Where-Object { $_.Name -match '^\d+\.\d+\.\d+(\.\d+)?$' } |
        Sort-Object { [version]$_.Name } -Descending |
        Where-Object { Test-Path -LiteralPath (Join-Path $_.FullName 'bin\Hostx64\x64\cl.exe') } |
        Select-Object -First 1
    if (-not $msvc) {
        throw 'Visual Studio x64 cl.exe was not found.'
    }

    $cl = Join-Path $msvc.FullName 'bin\Hostx64\x64\cl.exe'
    $ver = $sdkVer.Name

    $oldInclude = $env:INCLUDE
    $oldLib = $env:LIB
    $oldPath = $env:PATH
    try {
        $env:INCLUDE = @(
            (Join-Path $msvc.FullName 'include'),
            (Join-Path $sdkIncludeRoot "$ver\ucrt"),
            (Join-Path $sdkIncludeRoot "$ver\um"),
            (Join-Path $sdkIncludeRoot "$ver\shared")
        ) -join ';'
        $env:LIB = @(
            (Join-Path $msvc.FullName 'lib\x64'),
            (Join-Path $sdkLibRoot "$ver\ucrt\x64"),
            (Join-Path $sdkLibRoot "$ver\um\x64")
        ) -join ';'
        $env:PATH = "$(Join-Path $msvc.FullName 'bin\Hostx64\x64');$oldPath"

        New-Item -ItemType Directory -Path $buildDir -Force | Out-Null
        $outDll = Join-Path $buildDir $dllName
        $objFile = Join-Path $buildDir 'zen2top_tm_plugin.obj'
        $libFile = Join-Path $buildDir 'zen2topTrafficMonitor.lib'
        $expFile = Join-Path $buildDir 'zen2topTrafficMonitor.exp'

        Invoke-Checked $cl @(
            '/nologo', '/std:c++17', '/O2', '/MT', '/EHsc', '/W4', '/WX',
            '/DUNICODE', '/D_UNICODE',
            "/I$PSScriptRoot",
            "/Fo$objFile",
            $sourceCpp,
            '/link', '/DLL', '/MACHINE:X64',
            "/OUT:$outDll",
            "/IMPLIB:$libFile",
            'kernel32.lib', 'user32.lib', 'gdi32.lib'
        )
        Remove-Item -LiteralPath $objFile, $libFile, $expFile -ErrorAction SilentlyContinue
        Write-Host "Built $outDll"
        if ($Action -eq 'Test') {
            $testExe = Join-Path $buildDir 'test_geometry.exe'
            $testObj = Join-Path $buildDir 'test_geometry.obj'
            Invoke-Checked $cl @(
                '/nologo', '/std:c++17', '/O2', '/MT', '/EHsc', '/W4', '/WX',
                '/DUNICODE', '/D_UNICODE', "/I$PSScriptRoot", "/Fo$testObj",
                (Join-Path $PSScriptRoot 'test_geometry.cpp'),
                '/link', '/MACHINE:X64', "/OUT:$testExe",
                'kernel32.lib', 'user32.lib', 'gdi32.lib'
            )
            Invoke-Checked $testExe @()
            Remove-Item -LiteralPath $testObj, $testExe, (Join-Path $buildDir 'test_geometry.lib'), (Join-Path $buildDir 'test_geometry.exp') -ErrorAction SilentlyContinue
        }
        return $outDll
    } finally {
        $env:INCLUDE = $oldInclude
        $env:LIB = $oldLib
        $env:PATH = $oldPath
    }
}

function Update-TrafficMonitorConfig([string] $ConfigPath, [string[]] $EnableItems, [switch] $RemoveAllZen2Top) {
    if (-not (Test-Path -LiteralPath $ConfigPath)) {
        return
    }
    $bytes = [System.IO.File]::ReadAllBytes($ConfigPath)
    $hasBom = ($bytes.Length -ge 3 -and $bytes[0] -eq 0xEF -and $bytes[1] -eq 0xBB -and $bytes[2] -eq 0xBF)
    $utf8 = [System.Text.UTF8Encoding]::new($hasBom)
    $text = $utf8.GetString($bytes)
    $newline = if ($text.Contains("`r`n")) { "`r`n" } else { "`n" }
    $lines = [System.Collections.Generic.List[string]]::new()
    foreach ($line in ($text -split "`r?`n")) {
        $lines.Add($line)
    }

    $inTaskBar = $false
    $found = $false
    for ($i = 0; $i -lt $lines.Count; $i++) {
        $trimmed = $lines[$i].Trim()
        if ($trimmed -match '^\[(.+)\]$') {
            $inTaskBar = ($Matches[1] -eq 'task_bar')
            continue
        }
        if ($inTaskBar -and $trimmed -match '^plugin_display_item\s*=\s*(.*)$') {
            $existing = [System.Collections.Generic.List[string]]::new()
            foreach ($tok in ($Matches[1] -split ',')) {
                $t = $tok.Trim()
                if (-not $t) { continue }
                if ($RemoveAllZen2Top -and $t.StartsWith('zen2top_')) { continue }
                if (-not $existing.Contains($t)) { $existing.Add($t) }
            }
            if (-not $RemoveAllZen2Top) {
                foreach ($item in $EnableItems) {
                    if (-not $existing.Contains($item)) {
                        $existing.Add($item)
                    }
                }
            }
            $lines[$i] = "plugin_display_item = $($existing -join ',')"
            $found = $true
            break
        }
    }

    if ($found) {
        $outText = $lines -join $newline
        [System.IO.File]::WriteAllText($ConfigPath, $outText, $utf8)
    }
}

function Set-RtssTrafficMonitorExclusion {
    if (-not (Test-Path -LiteralPath $RtssProfilesDir)) {
        Write-Warning "RTSS Profiles directory not found at $RtssProfilesDir; skipping RTSS exclusion."
        return
    }
    $profilePath = Join-Path $RtssProfilesDir 'TrafficMonitor.exe.cfg'
    $content = "[Hooking]`r`nEnableHooking`t`t= 0`r`n"
    [System.IO.File]::WriteAllText($profilePath, $content, [System.Text.Encoding]::ASCII)
    Write-Host "Wrote RTSS hooking exclusion profile: $profilePath"
}

switch ($Action) {
    'Build' {
        $null = Build-Plugin
    }
    'Test' {
        $null = Build-Plugin
    }
    'Install' {
        if (-not (Test-Elevated)) {
            throw 'Install requires an elevated PowerShell session.'
        }
        if (-not (Test-Path -LiteralPath (Join-Path $TrafficMonitorDir 'TrafficMonitor.exe'))) {
            throw "TrafficMonitor.exe not found in $TrafficMonitorDir."
        }
        $dllPath = Build-Plugin
        $wasRunning = @(Get-Process -Name 'TrafficMonitor' -ErrorAction SilentlyContinue).Count -gt 0
        if ($wasRunning) {
            Stop-Process -Name 'TrafficMonitor' -Force -ErrorAction SilentlyContinue
            Start-Sleep -Milliseconds 500
        }

        $pluginsDir = Join-Path $TrafficMonitorDir 'plugins'
        New-Item -ItemType Directory -Path $pluginsDir -Force | Out-Null
        $destDll = Join-Path $pluginsDir $dllName
        Copy-Item -LiteralPath $dllPath -Destination $destDll -Force
        Write-Host "Installed $destDll"

        $configPath = Join-Path $TrafficMonitorConfigDir 'config.ini'
        if (Test-Path -LiteralPath $configPath) {
            Update-TrafficMonitorConfig -ConfigPath $configPath -EnableItems $defaultPluginItems
            Write-Host "Enabled default zen2top items ($($defaultPluginItems -join ', ')) in $configPath"
        }

        if (-not $SkipRtssExclude) {
            Set-RtssTrafficMonitorExclusion
        }

        if ($wasRunning -and -not $NoRestart) {
            Start-Process -FilePath (Join-Path $TrafficMonitorDir 'TrafficMonitor.exe')
            Write-Host 'Restarted TrafficMonitor.exe'
        }
    }
    'Uninstall' {
        if (-not (Test-Elevated)) {
            throw 'Uninstall requires an elevated PowerShell session.'
        }
        $wasRunning = @(Get-Process -Name 'TrafficMonitor' -ErrorAction SilentlyContinue).Count -gt 0
        if ($wasRunning) {
            Stop-Process -Name 'TrafficMonitor' -Force -ErrorAction SilentlyContinue
            Start-Sleep -Milliseconds 500
        }

        $destDll = Join-Path $TrafficMonitorDir "plugins\$dllName"
        if (Test-Path -LiteralPath $destDll) {
            Remove-Item -LiteralPath $destDll -Force
            Write-Host "Removed $destDll"
        }

        $configPath = Join-Path $TrafficMonitorConfigDir 'config.ini'
        if (Test-Path -LiteralPath $configPath) {
            Update-TrafficMonitorConfig -ConfigPath $configPath -EnableItems @() -RemoveAllZen2Top
            Write-Host "Removed zen2top items from $configPath"
        }

        if ($wasRunning -and -not $NoRestart) {
            Start-Process -FilePath (Join-Path $TrafficMonitorDir 'TrafficMonitor.exe')
            Write-Host 'Restarted TrafficMonitor.exe'
        }
    }
}
