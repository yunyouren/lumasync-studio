param(
    [switch]$SkipTests,
    [switch]$SkipZip
)

$ErrorActionPreference = "Stop"
$WorkspaceDir = Split-Path -Parent $PSScriptRoot
$ReleaseDir = Join-Path $WorkspaceDir "LumasyncStudio"
$ZipPath = Join-Path $WorkspaceDir "LumasyncStudio-portable.zip"
$Exe = Join-Path $ReleaseDir "LumasyncStudio.exe"
$VcVars = "C:\Program Files (x86)\Microsoft Visual Studio\18\BuildTools\VC\Auxiliary\Build\vcvars64.bat"

# Only ship bundled assets. Never archive the live WebView cache or user settings.
$Assets = @(
    "README.md", "demo_poster.png",
    "profiles/default.json", "profiles/showcase.json",
    "my_plugins/README.md",
    "examples/hello_plugin.json", "examples/hello_plugin.py"
)

function Invoke-StudioCargo([string]$Action) {
    $options = @($Action, "--manifest-path", "src-tauri/Cargo.toml", "--offline")
    if ($Action -eq "build") { $options += "--release" }
    if ((Get-Command link.exe -ErrorAction SilentlyContinue) -or -not (Test-Path -LiteralPath $VcVars)) {
        cargo @options
    } else {
        cmd.exe /c "`"$VcVars`" >nul && cargo $options"
    }
    if ($LASTEXITCODE -ne 0) { throw "cargo $Action failed with exit code $LASTEXITCODE" }
}

function New-StudioArchive {
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $temp = "$ZipPath.$([guid]::NewGuid()).tmp"
    try {
        $zip = [IO.Compression.ZipFile]::Open($temp, 'Create')
        try {
            [void][IO.Compression.ZipFileExtensions]::CreateEntryFromFile($zip, $Exe, "LumasyncStudio.exe")
            foreach ($asset in $Assets) {
                $source = Join-Path $PSScriptRoot $asset
                [void][IO.Compression.ZipFileExtensions]::CreateEntryFromFile($zip, $source, $asset)
            }
        } finally {
            $zip.Dispose()
        }
        Move-Item -LiteralPath $temp -Destination $ZipPath -Force
    } finally {
        if (Test-Path -LiteralPath $temp) { Remove-Item -LiteralPath $temp }
    }
    Write-Host "Portable ZIP created at $ZipPath"
}

Push-Location -LiteralPath $PSScriptRoot
try {
    if (-not $SkipTests) { Invoke-StudioCargo test }
    Invoke-StudioCargo build

    [void][IO.Directory]::CreateDirectory($ReleaseDir)
    Copy-Item -LiteralPath "src-tauri/target/release/lumasync-studio.exe" -Destination $Exe -Force
    foreach ($asset in $Assets) {
        $destination = Join-Path $ReleaseDir $asset
        # Keep existing profiles, plugins and examples when upgrading.
        if ($asset.Contains('/') -and (Test-Path -LiteralPath $destination)) { continue }
        [void][IO.Directory]::CreateDirectory((Split-Path -Parent $destination))
        Copy-Item -LiteralPath $asset -Destination $destination -Force
    }

    $proc = Start-Process -FilePath $Exe -ArgumentList "--selftest" -Wait -PassThru -WindowStyle Hidden
    if ($proc.ExitCode -ne 0) { throw "Selftest failed with exit code $($proc.ExitCode)." }
    $report = Get-Content -LiteralPath (Join-Path $ReleaseDir "studio_selftest.json") -Raw -Encoding UTF8 | ConvertFrom-Json
    if (-not $report.ok) { throw "Selftest returned ok=false." }
    Write-Host "Selftest OK ($($report.program_count) programs)"

    if (-not $SkipZip) { New-StudioArchive }
} finally {
    Pop-Location
}
