# Reproducible pbocraft benchmark script (post-fix).
# Idempotent. No external deps. Uses Stopwatch + $LASTEXITCODE.
# Run from anywhere: powershell -ExecutionPolicy Bypass -File D:\Soft\pboCraft\scripts\bench.ps1

param(
    [string]$PboCraft = "D:\Soft\pboCraft\target\release\pbocraft.exe",
    [string]$Pboc = "C:\Program Files\PBO Manager\pboc.exe",
    [string]$SourcePbo = "D:\SteamLibrary\steamapps\common\Arma 3\@Contact\addons\sounds_f_contact.pbo",
    [string]$Work = "C:\Users\Andrey\AppData\Local\Temp\opencode\pbocraft-bench"
)

$ErrorActionPreference = "Stop"
Set-StrictMode -Version Latest





$InDir = Join-Path $Work "in"
$OutDir = Join-Path $Work "out"
$RawFile = Join-Path $Work "raw-times.txt"
$SummaryFile = Join-Path $Work "summary.txt"

$Warmup = 1
$Runs = 5

function Ensure-EmptyDir([string]$Path) {
    if (Test-Path -LiteralPath $Path) {
        Remove-Item -LiteralPath $Path -Recurse -Force
    }
    New-Item -ItemType Directory -Force -Path $Path | Out-Null
}

function Require-Path([string]$Path, [string]$Label) {
    if (-not (Test-Path -LiteralPath $Path)) {
        throw "$Label not found: $Path"
    }
}

function Invoke-Timed([string]$Label, [scriptblock]$Command) {
    $sw = [Diagnostics.Stopwatch]::StartNew()
    & $Command *> $null
    $code = $LASTEXITCODE
    $sw.Stop()
    if ($code -ne 0) {
        throw "$Label failed with exit code $code"
    }
    return [double]$sw.Elapsed.TotalMilliseconds
}

function Get-Stats([double[]]$Values) {
    $sorted = @($Values | Sort-Object)
    $count = $sorted.Count
    $sum = 0.0
    foreach ($v in $sorted) { $sum += $v }
    $avg = $sum / $count
    if ($count % 2 -eq 1) {
        $median = $sorted[[int][math]::Floor($count / 2)]
    } else {
        $median = ($sorted[$count / 2 - 1] + $sorted[$count / 2]) / 2.0
    }
    return [pscustomobject]@{
        Avg = [math]::Round($avg, 2)
        Median = [math]::Round($median, 2)
        Min = [math]::Round($sorted[0], 2)
        Max = [math]::Round($sorted[$count - 1], 2)
        Values = $sorted
    }
}

function Measure-Variant([string]$Name, [scriptblock]$Command, [string]$OutputPath) {
    Write-Host "== $Name =="
    for ($i = 1; $i -le $Warmup; $i++) {
        if (Test-Path -LiteralPath $OutputPath) {
            if (Test-Path -LiteralPath $OutputPath -PathType Container) {
                Remove-Item -LiteralPath $OutputPath -Recurse -Force
            } else {
                Remove-Item -LiteralPath $OutputPath -Force
            }
        }
        $ms = Invoke-Timed "$Name warmup $i" $Command
        Write-Host ("  warmup {0}: {1:N2} ms" -f $i, $ms)
    }

    $times = New-Object System.Collections.Generic.List[double]
    $size = $null
    for ($i = 1; $i -le $Runs; $i++) {
        if (Test-Path -LiteralPath $OutputPath) {
            if (Test-Path -LiteralPath $OutputPath -PathType Container) {
                Remove-Item -LiteralPath $OutputPath -Recurse -Force
            } else {
                Remove-Item -LiteralPath $OutputPath -Force
            }
        }
        $ms = Invoke-Timed "$Name run $i" $Command
        $times.Add($ms)
        if (Test-Path -LiteralPath $OutputPath -PathType Leaf) {
            $size = (Get-Item -LiteralPath $OutputPath).Length
        } elseif (Test-Path -LiteralPath $OutputPath -PathType Container) {
            $size = (Get-ChildItem -LiteralPath $OutputPath -Recurse -File | Measure-Object -Property Length -Sum).Sum
        }
        Write-Host ("  run {0}: {1:N2} ms" -f $i, $ms)
    }

    $stats = Get-Stats ([double[]]$times.ToArray())
    $line = "{0}: avg={1} median={2} min={3} max={4} size={5} times=[{6}]" -f `
        $Name, $stats.Avg, $stats.Median, $stats.Min, $stats.Max, $size, (($stats.Values | ForEach-Object { "{0:N2}" -f $_ }) -join ",")
    Add-Content -LiteralPath $RawFile -Value $line
    Add-Content -LiteralPath $SummaryFile -Value $line
    Write-Host "  $line"
    return [pscustomobject]@{
        Name = $Name
        Avg = $stats.Avg
        Median = $stats.Median
        Min = $stats.Min
        Max = $stats.Max
        Size = $size
        Times = $stats.Values
    }
}

Require-Path $PboCraft "pbocraft binary"
Require-Path $SourcePbo "source PBO"

New-Item -ItemType Directory -Force -Path $Work | Out-Null
Set-Content -LiteralPath $RawFile -Value "pbocraft benchmark raw times"
Set-Content -LiteralPath $SummaryFile -Value "pbocraft benchmark summary"
Add-Content -LiteralPath $RawFile -Value ("date={0}" -f (Get-Date -Format "yyyy-MM-dd HH:mm:ss K"))
Add-Content -LiteralPath $RawFile -Value ("source={0}" -f $SourcePbo)
Add-Content -LiteralPath $RawFile -Value ("pbocraft={0}" -f $PboCraft)
$rustc = (& rustc --version 2>$null)
if ($LASTEXITCODE -ne 0) { $rustc = "rustc not found" }
$cpu = (Get-CimInstance Win32_Processor | Select-Object -First 1 -ExpandProperty Name)
Add-Content -LiteralPath $RawFile -Value ("rustc={0}" -f $rustc)
Add-Content -LiteralPath $RawFile -Value ("cpu={0}" -f $cpu)
Add-Content -LiteralPath $SummaryFile -Value ("date={0}" -f (Get-Date -Format "yyyy-MM-dd HH:mm:ss K"))
Add-Content -LiteralPath $SummaryFile -Value ("source={0}" -f $SourcePbo)
Add-Content -LiteralPath $SummaryFile -Value ("rustc={0}" -f $rustc)
Add-Content -LiteralPath $SummaryFile -Value ("cpu={0}" -f $cpu)
Add-Content -LiteralPath $SummaryFile -Value "note=release build is portable (no target-cpu=native); not directly comparable to old native-CPU D: runs"

Write-Host "Work dir: $Work"
Write-Host "Rustc: $rustc"
Write-Host "CPU: $cpu"

# Unpack source once (default options) so pack reads round-trip metadata (pbo.json) and exercises filter parsing.
Ensure-EmptyDir $InDir
Write-Host "== prepare input =="
$prepMs = Invoke-Timed "prepare unpack source" { & $PboCraft unpack $SourcePbo -o $InDir }
Write-Host ("  unpacked source in {0:N2} ms" -f $prepMs)
Add-Content -LiteralPath $RawFile -Value ("prepare_unpack_ms={0:N2}" -f $prepMs)
$inPboJson = Join-Path $InDir "pbo.json"
if (-not (Test-Path -LiteralPath $inPboJson)) {
    throw "expected pbo.json after unpack: $inPboJson"
}

$results = @()

$packDefaultOut = Join-Path $OutDir "pack-default.pbo"
$results += Measure-Variant "pbocraft pack default" {
    Ensure-EmptyDir $OutDir
    & $PboCraft pack $InDir -o $packDefaultOut
} $packDefaultOut

$packNoCompressOut = Join-Path $OutDir "pack-no-compress.pbo"
$results += Measure-Variant "pbocraft pack --no-compress" {
    Ensure-EmptyDir $OutDir
    & $PboCraft pack $InDir -o $packNoCompressOut --no-compress
} $packNoCompressOut

$unpackOut = Join-Path $OutDir "unpack-source"
$results += Measure-Variant "pbocraft unpack original" {
    Ensure-EmptyDir $OutDir
    & $PboCraft unpack $SourcePbo -o $unpackOut
} $unpackOut

# Optional pboc comparison.
$pbocCanRun = $false
if (Test-Path -LiteralPath $Pboc) {
    & $Pboc --help *> $null
    if ($LASTEXITCODE -eq 0) { $pbocCanRun = $true }
}
if ($pbocCanRun) {
    $pbocOutDir = Join-Path $OutDir "pboc-pack"
    $pbocPacked = Join-Path $pbocOutDir "in.pbo" # pboc names output after source folder
    $results += Measure-Variant "pboc pack -o default" {
        Ensure-EmptyDir $pbocOutDir
        & $Pboc pack $InDir -o $pbocOutDir
    } $pbocPacked
} else {
    $msg = "pboc skipped: C:\Program Files\PBO Manager\pboc.exe --help not available"
    Write-Host $msg
    Add-Content -LiteralPath $RawFile -Value $msg
    Add-Content -LiteralPath $SummaryFile -Value $msg
}

Write-Host ""
Write-Host "Summary:"
foreach ($r in $results) {
    Write-Host ("{0}: avg={1} median={2} min={3} max={4} ms size={5}" -f $r.Name, $r.Avg, $r.Median, $r.Min, $r.Max, $r.Size)
}
Write-Host "Raw: $RawFile"
Write-Host "Summary: $SummaryFile"
