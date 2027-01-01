# Default checks only simulate processes. -TestRuntime additionally launches an isolated
# copy of the installed application with HTTP off and a nonexistent serial port.
# -TestPortable runs only headless ZIP selftests and exports synthetic data.
param([switch]$TestRuntime, [switch]$TestPortable, [string]$ArchivePath)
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

function Test-StudioPortableZip([string]$Path, [string]$Work) {
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $plain = Join-Path $Work "portable original"
    $fresh = Join-Path $Work "portable moved"
    $personal = Join-Path $Work "test export.zip"
    [IO.Compression.ZipFile]::ExtractToDirectory($Path, $plain)
    $exe = Join-Path $plain $ExeName
    $data = Join-Path $plain "data"
    if ([IO.Directory]::GetFiles($data, "*", "AllDirectories").Count -ne 1) { throw "Public ZIP contained personal files" }
    Invoke-StudioCommand $exe "--selftest"
    $report = Get-Content -LiteralPath (Join-Path $data "studio_selftest.json") -Raw -Encoding UTF8 | ConvertFrom-Json
    if (-not $report.portable -or -not $report.ok -or $report.root -ne $data) { throw "Incorrect first-run root" }
    $external = Join-Path $Work "original media"
    [void][IO.Directory]::CreateDirectory($external)
    $picture = Join-Path $external "wall.png"
    Copy-Item -LiteralPath (Join-Path $plain "demo_poster.png") -Destination $picture
    $prefs = @{theme="wallpaper"; wallpaper_path=$picture; port="COM88"; last_profile="showcase"}
    [IO.File]::WriteAllText((Join-Path $data "studio_settings.json"), ($prefs | ConvertTo-Json))
    $profilePath = Join-Path $data "profiles\showcase.json"
    $profile = Get-Content -LiteralPath $profilePath -Raw -Encoding UTF8 | ConvertFrom-Json
    ($profile.pages | Where-Object program -eq "gallery").settings.path = $external
    [IO.File]::WriteAllText($profilePath, ($profile | ConvertTo-Json -Depth 9))
    [IO.File]::WriteAllText((Join-Path $data "todos.json"), '[{"id":"t","title":"sample","done":false,"pinned":false}]')
    [IO.File]::WriteAllText((Join-Path $data "editor_drafts.json"), '{"todo":{"id":"t","text":"unconfirmed"}}')
    [IO.File]::WriteAllText((Join-Path $data "my_plugins\private.py"), "test")
    Invoke-StudioCommand $exe ('--export-portable "' + $personal + '"')
    [IO.Directory]::Move($external, (Join-Path $Work "unavailable"))
    [IO.Compression.ZipFile]::ExtractToDirectory($personal, $fresh)
    $new = Join-Path $fresh "data"
    if ([IO.File]::Exists((Join-Path $new "my_plugins\private.py")) -or
        [IO.File]::Exists((Join-Path $new "studio_selftest.json")) -or [IO.Directory]::Exists((Join-Path $new "cache"))) {
        throw "Private archive included plugins, selftest or cache"
    }
    Invoke-StudioCommand (Join-Path $fresh $ExeName) "--selftest"
    $after = Get-Content -LiteralPath (Join-Path $new "studio_selftest.json") -Raw -Encoding UTF8 | ConvertFrom-Json
    $settings = Get-Content -LiteralPath (Join-Path $new "studio_settings.json") -Raw -Encoding UTF8 | ConvertFrom-Json
    $drafts = Get-Content -LiteralPath (Join-Path $new "editor_drafts.json") -Raw -Encoding UTF8 | ConvertFrom-Json
    $todos = Get-Content -LiteralPath (Join-Path $new "todos.json") -Raw -Encoding UTF8 | ConvertFrom-Json
    $copy = Get-Content -LiteralPath (Join-Path $new "profiles\showcase.json") -Raw -Encoding UTF8 | ConvertFrom-Json
    $album = ($copy.pages | Where-Object program -eq "gallery").settings.path
    if (-not $after.ok -or -not $after.portable -or $after.root -ne $new -or $report.build -ne $after.build -or
        $settings.port -or $settings.wallpaper_path -notlike "media/*" -or $album -notlike "media/*" -or
        -not [IO.File]::Exists((Join-Path $new $settings.wallpaper_path)) -or
        -not [IO.File]::Exists((Join-Path $new "$album/wall.png")) -or $drafts.todo.text -ne "unconfirmed" -or
        $todos.title -ne "sample") { throw "Moved personal archive did not restore all content" }
    Write-Host "PASS v$($after.version) #$($after.build) portable executable, export and moved ZIP with external media offline"
}

try {
    [void][IO.Directory]::CreateDirectory($sandbox)
    if ($TestPortable) {
        if (-not $ArchivePath) { $ArchivePath = $ZipPath }
        Test-StudioPortableZip (Resolve-Path -LiteralPath $ArchivePath).ProviderPath $sandbox
    }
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
    # A public ZIP is safe to extract over personal data, even if the stage
    # contains private configuration, a draft, or an edited default profile.
    $sampleExe = Join-Path $sandbox "paths.bin"
    foreach ($encoding in @([Text.Encoding]::UTF8, [Text.Encoding]::Unicode)) {
        [IO.File]::WriteAllText($sampleExe, "$project/private", $encoding)
        $caught = $false
        try { Assert-StudioPublicBinary $sampleExe } catch { $caught = $_.Exception.Message -like "*local build path*" }
        if (-not $caught) { throw "Did not reject a binary containing the build path" }
    }
    Write-Host "PASS local build path leak detection"
    $publicZip = Join-Path $sandbox "public.zip"
    New-StudioArchive $dir $publicZip
    $unpack = Join-Path $sandbox "fresh"
    [IO.Compression.ZipFile]::ExtractToDirectory($publicZip, $unpack)
    $listed = @([IO.Directory]::GetFiles($unpack, "*", "AllDirectories") |
        ForEach-Object { $_.Substring($unpack.Length+1).Replace('\','/') })
    $allowed = @($ExeName, "README.md", "LICENSE", "demo_poster.png", "data/portable.txt",
        "docs/assets/editor-wide.png", "docs/assets/ai-status.png", "docs/assets/todos.png",
        "docs/assets/system-monitor.png", "examples/hello_plugin.json", "examples/hello_plugin.py")
    if (Compare-Object $allowed $listed) { throw "Unexpected files in public portable ZIP" }
    [void][IO.Directory]::CreateDirectory((Join-Path $unpack "data\profiles"))
    $personal = @("profiles/default.json", "todos.json", "editor_drafts.json", "studio_settings.json")
    foreach ($name in $personal) { [IO.File]::WriteAllText((Join-Path $unpack "data/$name"), "my $name") }
    Copy-StudioAssets $unpack -Portable
    if (Test-Path -LiteralPath (Join-Path $unpack "profiles")) { throw "Created flat portable profiles" }
    $archive = [IO.Compression.ZipFile]::OpenRead($publicZip)
    try {
        foreach ($file in $archive.Entries) {
            [IO.Compression.ZipFileExtensions]::ExtractToFile($file, (Join-Path $unpack $file.FullName), $true)
        }
    } finally { $archive.Dispose() }
    foreach ($name in $personal) { Assert-Text (Join-Path $unpack "data/$name") "my $name" }
    if (Test-Path -LiteralPath (Join-Path $unpack "data/profiles/showcase.json")) { throw "Recreated deleted showcase" }
    Write-Host "PASS public ZIP allowlist, separate portable data and in-place upgrade"

    # Only byte-identical old showcase files can be upgraded. A concurrent
    # user edit between staging and replacement must also be preserved.
    $samplePath = Join-Path $dir "profiles\showcase.json"
    if (Get-StudioShowcaseUpdate $dir $project) { throw "Recreated a deleted sample" }
    [IO.File]::WriteAllText($samplePath, "personal copy")
    if (Get-StudioShowcaseUpdate $dir $project) { throw "Replaced a customized sample" }
    $candidate = @{source=(Join-Path $project "profiles\showcase.json"); target=$samplePath; backup=$null;
        expected=(Get-FileHash -LiteralPath $samplePath).Hash}
    [IO.File]::WriteAllText($samplePath, "late change")
    Publish-StudioRelease @($candidate) $null "sample"
    Assert-Text $samplePath "late change"
    $candidate.expected = (Get-FileHash -LiteralPath $samplePath).Hash
    Publish-StudioRelease @($candidate) $null "sample"
    if ((Get-FileHash -LiteralPath $samplePath).Hash -ne (Get-FileHash -LiteralPath $candidate.source).Hash) {
        throw "Unchanged sample was not upgraded"
    }
    Write-Host "PASS deleted, customized and concurrently edited showcase files"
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
