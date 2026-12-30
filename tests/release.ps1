# Default checks only simulate processes. -TestRuntime additionally launches an isolated
# copy of the installed application with HTTP off and a nonexistent serial port.
param([switch]$TestRuntime)
$ErrorActionPreference = "Stop"
$project = Split-Path -Parent $PSScriptRoot
. (Join-Path $project "build_release.ps1")

$cacheDir = [IO.Path]::GetFullPath((Join-Path $project "cache"))
$sandbox = Join-Path $cacheDir ("update-test-" + [guid]::NewGuid().ToString("N"))
if ($TestRuntime) {
    if (Get-Process LumasyncStudio -ErrorAction SilentlyContinue) {
        throw "Close the main program before exercising the session-local events."
    }
    $base = Join-Path $InstallDir "cache"
    $root = Join-Path $base ("runtime-test-" + [guid]::NewGuid().ToString("N"))
    $path = Join-Path $root $ExeName
    $session = [pscustomobject]@{
        exe=$path; pid=0; profile="test profile"; visible=$false; api_port=$null
        status=[pscustomobject]@{running=$true; connected=$false; locked=$true; active_index=2; brightness=87}
    }
    if ("COM9999" -in [IO.Ports.SerialPort]::GetPortNames()) { throw "Test port unexpectedly exists" }
    try {
        [void][IO.Directory]::CreateDirectory((Join-Path $root "profiles"))
        Copy-Item -LiteralPath (Join-Path $InstallDir $ExeName) -Destination $path
        Copy-Item -LiteralPath (Join-Path $project "profiles\default.json") -Destination (Join-Path $root "profiles\test profile.json")
        [IO.File]::WriteAllText((Join-Path $root "studio_settings.json"), '{"local_api_enabled":false,"port":"COM9999"}')
        Start-StudioSession $session ""
        $report = Invoke-StudioCommand $path "--diagnose"
        if ($report.pid -ne $session.pid -or $report.exe -ne $path -or $report.api_enabled -or $report.api_port -or
            $report.status.connected -or -not $report.status.reconnecting -or -not $report.status.locked -or
            $report.profile -ne "test profile" -or $report.status.active_index -ne 2 -or
            $report.status.brightness -ne 87 -or $report.last_error -notlike "*COM9999*") {
            throw "Unexpected test runtime status: $($report | ConvertTo-Json -Depth 4 -Compress)"
        }
        Write-Host "PASS status and diagnostics with HTTP off, named profile and disconnected serial port"

        # Exercise the complete failed-start path against two real builds if available.
        $previous = Join-Path $InstallDir "cache\LumasyncStudio.previous.exe"
        if ([IO.File]::Exists($previous) -and (Test-StudioStatusSupport $previous) -and
            (Get-FileHash -LiteralPath $previous).Hash -ne (Get-FileHash -LiteralPath $path).Hash) {
            $initialHash = (Get-FileHash -LiteralPath $path).Hash
            $files = @(@{target=$path; source=$previous; backup=(Join-Path $root "test-previous.exe")})
            try {
                Publish-StudioRelease $files $session "intentional-mismatch"
                throw "Expected version verification to reject the candidate"
            } catch {
                if ($_.Exception.Message -notlike "*original files retained: Wrong runtime build.*") { throw }
            }
            $restored = Invoke-StudioCommand $path "--status"
            if ((Get-FileHash -LiteralPath $path).Hash -ne $initialHash -or $restored.pid -ne $session.pid -or
                $restored.build -ne $report.build -or $restored.profile -ne "test profile" -or
                -not $restored.status.locked -or $restored.status.active_index -ne 2) {
                throw "Failed to restore the original build and session"
            }
            Write-Host "PASS real failed-build rollback, process restart and page state"
        }
    } finally {
        if ($session.pid) { Stop-StudioSession $session }
        if ([IO.Directory]::Exists($root)) {
            $actual = (Resolve-Path -LiteralPath $root).ProviderPath
            if ((Split-Path -Parent $actual) -eq $base -and (Split-Path -Leaf $actual) -match '^runtime-test-[a-f0-9]{32}$') {
                Remove-Item -LiteralPath $actual -Recurse -Force
            }
        }
    }
}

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
