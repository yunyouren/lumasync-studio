<#
.SYNOPSIS
    Reproducible release builder for Lumasync Studio v3 (Rust + Tauri v2).
#>
param(
    [switch]$SkipTests,
    [switch]$SkipZip
)

$ErrorActionPreference = "Stop"
$RepoDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$WorkspaceDir = Split-Path -Parent $RepoDir
$CargoManifest = Join-Path $RepoDir "src-tauri\Cargo.toml"
$TargetExe = Join-Path $RepoDir "src-tauri\target\release\lumasync-studio.exe"
$ReleaseDir = Join-Path $WorkspaceDir "LumasyncStudio"
$ZipPath = Join-Path $WorkspaceDir "LumasyncStudio-portable.zip"
$VcVars = "C:\Program Files (x86)\Microsoft Visual Studio\18\BuildTools\VC\Auxiliary\Build\vcvars64.bat"

function Invoke-Cargo([string]$CargoArgs) {
    if ((Get-Command link.exe -ErrorAction SilentlyContinue) -or -not (Test-Path $VcVars)) {
        cmd.exe /c "cargo $CargoArgs"
    } else {
        cmd.exe /c "`"$VcVars`" >nul && cargo $CargoArgs"
    }
    if ($LASTEXITCODE -ne 0) { throw "cargo $CargoArgs failed with exit code $LASTEXITCODE" }
}

Push-Location $RepoDir
try {
    if (-not $SkipTests) {
        Write-Host "[1/4] Running Rust unit tests..." -ForegroundColor Cyan
        Invoke-Cargo "test --manifest-path `"$CargoManifest`" --offline"
    } else {
        Write-Host "[1/4] Skipping unit tests." -ForegroundColor Yellow
    }

    Write-Host "[2/4] Building release executable..." -ForegroundColor Cyan
    Invoke-Cargo "build --release --manifest-path `"$CargoManifest`" --offline"
    if (-not (Test-Path $TargetExe)) { throw "Built exe not found: $TargetExe" }

    Write-Host "[3/4] Staging single-EXE portable release..." -ForegroundColor Cyan
    if (-not (Test-Path $ReleaseDir)) {
        New-Item -ItemType Directory -Path $ReleaseDir | Out-Null
    }
    Copy-Item $TargetExe (Join-Path $ReleaseDir "LumasyncStudio.exe") -Force

    foreach ($dir in @("profiles", "my_plugins", "examples")) {
        $src = Join-Path $RepoDir $dir
        $dst = Join-Path $ReleaseDir $dir
        if (Test-Path $src) {
            if (-not (Test-Path $dst)) { New-Item -ItemType Directory -Path $dst | Out-Null }
            # Preserve user profiles and plugins in an existing portable installation.
            Get-ChildItem $src -Force | ForEach-Object {
                $destination = Join-Path $dst $_.Name
                if (-not (Test-Path $destination)) {
                    Copy-Item $_.FullName $destination -Recurse -Force
                }
            }
        }
    }
    foreach ($file in @("demo_poster.png", "README.md")) {
        $srcFile = Join-Path $RepoDir $file
        if (Test-Path $srcFile) {
            Copy-Item $srcFile (Join-Path $ReleaseDir $file) -Force
        }
    }

    Write-Host "[4/4] Running packaged --selftest..." -ForegroundColor Cyan
    $Exe = Join-Path $ReleaseDir "LumasyncStudio.exe"
    $proc = Start-Process -FilePath $Exe -ArgumentList "--selftest" -Wait -PassThru -NoNewWindow
    if ($proc.ExitCode -ne 0) { throw "Selftest failed with exit code $($proc.ExitCode)." }

    $ReportPath = Join-Path $ReleaseDir "studio_selftest.json"
    $Report = Get-Content $ReportPath -Raw -Encoding UTF8 | ConvertFrom-Json
    if (-not $Report.ok) { throw "Selftest returned ok=false." }

    $ExeMB = [math]::Round((Get-Item $Exe).Length / 1MB, 2)
    Write-Host "Selftest OK: engine=$($Report.engine), exe=${ExeMB}MB, programs=$($Report.program_count)" -ForegroundColor Green

    if (-not $SkipZip) {
        if (Test-Path $ZipPath) { Remove-Item $ZipPath -Force }
        Add-Type -AssemblyName System.IO.Compression.FileSystem
        [System.IO.Compression.ZipFile]::CreateFromDirectory(
            $ReleaseDir,
            $ZipPath,
            [System.IO.Compression.CompressionLevel]::Optimal,
            $false
        )
        $ZipMB = [math]::Round((Get-Item $ZipPath).Length / 1MB, 2)
        Write-Host "Portable zip created: $ZipMB MB" -ForegroundColor Green
    }
}
finally {
    Pop-Location
}
