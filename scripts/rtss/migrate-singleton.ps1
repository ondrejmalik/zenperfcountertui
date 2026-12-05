# Create a new OverlayEditor layout with fixed zen2top counter paths.
# Preserve names, formulas, layers and non-zen2top sources byte-for-byte.
[CmdletBinding()]
param(
    [Parameter(Mandatory, Position = 0)] [string] $InputLayout,
    [Parameter(Mandatory, Position = 1)] [string] $OutputLayout
)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

$sourcePath = (Resolve-Path -LiteralPath $InputLayout).Path
$outputPath = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($OutputLayout)
if (Test-Path -LiteralPath $outputPath) { throw 'Output layout already exists; choose a new path.' }

# The layout is an ANSI INI. Latin-1 gives a reversible byte-to-character mapping
# even if the user's system code page differs; only ASCII field values change.
$encoding = [Text.Encoding]::GetEncoding(28591)
$text = $encoding.GetString([IO.File]::ReadAllBytes($sourcePath))
$nl = if ($text.Contains("`r`n")) { "`r`n" } else { "`n" }
[xml]$manifest = Get-Content -LiteralPath (Join-Path $PSScriptRoot 'zen2top-singleton.man') -Raw
$catalog = @($manifest.SelectNodes("//*[local-name()='counter']") | ForEach-Object { $_.GetAttribute('name') })
$sourceSections = [regex]::Matches($text, '(?m)^\[Source(\d+)\][^\r\n]*\r?\n(?:(?!^\[).*(?:\r?\n|\z))*')
$general = [regex]::Match($text, '(?m)^Sources=(\d+)\r?$')
if (!$general.Success) { throw 'Missing layout Sources count.' }
$count = [int]$general.Groups[1].Value
if ($sourceSections.Count -ne $count) { throw 'Source count does not match the layout.' }
for ($i = 0; $i -lt $count; $i++) {
    if ([int]$sourceSections[$i].Groups[1].Value -ne $i) { throw 'Unexpected source numbering.' }
}
if ($text -match '(?m)^Name=zen2top PDH keepalive\r?$') { throw 'Layout already contains the singleton keepalive source.' }

$converted = 0
# Work backwards to keep match offsets valid while changing section lengths.
for ($i = $sourceSections.Count - 1; $i -ge 0; $i--) {
    $section = $sourceSections[$i]
    $block = $section.Value
    if ($block -notmatch '(?m)^Provider=PerfCounter\r?$' -or
        $block -notmatch '(?m)^ObjectName=zen2top\r?$') { continue }
    $instance = [regex]::Match($block, '(?m)^InstanceName=([^\r\n]+)\r?$')
    if (!$instance.Success -or $block -notmatch '(?m)^CounterName=Value\r?$') {
        throw "Source$i does not have a supported legacy zen2top path."
    }
    $name = $instance.Groups[1].Value
    if ($catalog -cnotcontains $name) { throw "Unknown zen2top metric: $name" }
    $block = [regex]::Replace($block, '(?m)^ObjectName=zen2top(?=\r?$)', 'ObjectName=zen2topMetrics')
    $block = [regex]::Replace($block, '(?m)^CounterName=Value(?=\r?$)', "CounterName=$name")
    $block = [regex]::Replace($block, '(?m)^Instance(?:Name|Index)=[^\r\n]*\r?\n', '')
    if ($block -match '(?m)^Dynamic=') {
        $block = [regex]::Replace($block, '(?m)^Dynamic=[^\r\n]*', 'Dynamic=1')
    } else {
        $block = $block.TrimEnd("`r", "`n") + $nl + 'Dynamic=1' + $nl
    }
    $text = $text.Remove($section.Index, $section.Length).Insert($section.Index, $block)
    $converted++
}
if ($converted -eq 0) { throw 'No legacy zen2top sources found.' }
$text = [regex]::Replace($text, '(?m)^Sources=\d+(?=\r?$)', "Sources=$($count + 1)")
$text = $text.TrimEnd("`r", "`n") + $nl + $nl + (@(
    "[Source$count]", 'Provider=PerfCounter', 'Name=zen2top PDH keepalive',
    'ObjectName=Memory', 'CounterName=Available Bytes', 'Dynamic=1'
) -join $nl) + $nl
$file = [IO.File]::Open($outputPath, [IO.FileMode]::CreateNew, [IO.FileAccess]::Write)
try {
    $bytes = $encoding.GetBytes($text)
    $file.Write($bytes, 0, $bytes.Length)
} finally {
    $file.Dispose()
}
Write-Host "Converted $converted sources and added PDH keepalive: $outputPath"
if ((Split-Path -Parent $sourcePath) -ne (Split-Path -Parent $outputPath)) {
    Write-Warning 'Relative images/fonts may require copying their assets to the new layout directory.'
}
