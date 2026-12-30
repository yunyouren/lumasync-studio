# An isolated deployment exercise. No real app, shortcut, process or serial port is touched.
$ErrorActionPreference = "Stop"
$project = Split-Path -Parent $PSScriptRoot
. (Join-Path $project "build_release.ps1")

$cacheDir = [IO.Path]::GetFullPath((Join-Path $project "cache"))
$sandbox = Join-Path $cacheDir ("update-test-" + [guid]::NewGuid().ToString("N"))
$events = [Collections.Generic.List[string]]::new()
function Stop-StudioSession($Session) { $events.Add("stop") }
function Start-StudioSession($Session, [string]$ExpectedBuild) {
    $events.Add("start:$ExpectedBuild")
    if ($ExpectedBuild -eq "failed") { throw "simulated unhealthy startup" }
}
function Assert-Text([string]$Path, [string]$Value) {
    if ([IO.File]::ReadAllText($Path) -ne $Value) { throw "Unexpected file content at $Path" }
}

try {
    [void][IO.Directory]::CreateDirectory($sandbox)
    $new = Join-Path $sandbox "new.bin"
    [IO.File]::WriteAllText($new, "version2")
    $batch = @()
    foreach ($subdir in "installed", "portable") {
        $dir = Join-Path $sandbox $subdir
        [void][IO.Directory]::CreateDirectory($dir)
        $dest = Join-Path $dir $ExeName
        [IO.File]::WriteAllText($dest, "version1")
        [IO.File]::WriteAllText((Join-Path $dir "studio_settings.json"), "my settings")
        Copy-StudioAssets $dir
        [IO.File]::WriteAllText((Join-Path $dir "profiles\default.json"), "my profile")
        [IO.File]::WriteAllText((Join-Path $dir "my_plugins\README.md"), "my plugin")
        Remove-Item -LiteralPath (Join-Path $dir "profiles\showcase.json")
        Copy-StudioAssets $dir
        if (Test-Path -LiteralPath (Join-Path $dir "profiles\showcase.json")) { throw "Deleted profile reappeared" }
        Assert-Text (Join-Path $dir "studio_settings.json") "my settings"
        Assert-Text (Join-Path $dir "profiles\default.json") "my profile"
        Assert-Text (Join-Path $dir "my_plugins\README.md") "my plugin"
        $batch += @{ source=$new; target=$dest; backup=(Join-Path $dir "cache\previous.exe") }
    }
    $zip = Join-Path $sandbox "portable.zip"
    $batch += @{source=$new; target=$zip}
    $session = [pscustomobject]@{exe=$batch[0].target}
    try {
        Publish-StudioRelease $batch $session "failed"
        throw "Failure injection did not run"
    } catch {
        if ($_.Exception.Message -notlike "*simulated unhealthy startup*") { throw }
    }
    if (($events -join ",") -ne "stop,start:failed,stop,start:") { throw "Wrong rollback order: $events" }
    foreach ($item in $batch[0..1]) { Assert-Text $item.target "version1" }
    if (Test-Path -LiteralPath $zip) { throw "Partial new archive survived rollback." }
    $events.Clear()
    Publish-StudioRelease $batch $session "good"
    if (($events -join ",") -ne "stop,start:good") { throw "Wrong restart order: $events" }
    foreach ($item in $batch) { Assert-Text $item.target "version2" }
    foreach ($item in $batch[0..1]) { Assert-Text $item.backup "version1" }
    $events.Clear()
    Publish-StudioRelease $batch $session "good"
    if ($events.Count) { throw "Unchanged release interrupted playback." }
    $old = $batch[0].backup
    foreach ($item in $batch) { $item.source = $old }
    Publish-StudioRelease $batch $null "old"
    foreach ($item in $batch) { Assert-Text $item.target "version1" }
    foreach ($item in $batch[0..1]) { Assert-Text $item.backup "version2" }
    if ($events.Count) { throw "Stopped program was unexpectedly started." }
    Write-Host "PASS update, failure recovery, rollback, preservation and no-op redeployment"
} finally {
    if ([IO.Directory]::Exists($sandbox)) {
        $actual = (Resolve-Path -LiteralPath $sandbox).ProviderPath
        if ((Split-Path -Parent $actual) -eq $cacheDir -and (Split-Path -Leaf $actual) -match '^update-test-[a-f0-9]{32}$') {
            Remove-Item -LiteralPath $actual -Recurse -Force
        }
    }
}
