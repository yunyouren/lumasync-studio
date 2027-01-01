# Exercise the real setup without registering a second copy or touching user shortcuts.
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Installer,
    [Parameter(Mandatory)][string]$Reference
)
$ErrorActionPreference = "Stop"
$project = Split-Path -Parent $PSScriptRoot
. (Join-Path $project "build_release.ps1")
$base = (Resolve-Path -LiteralPath ([IO.Path]::GetTempPath())).ProviderPath.TrimEnd('\')
$job = Join-Path $base ("Lumasync-Setup-test-" + [guid]::NewGuid().ToString("N"))
$dest = Join-Path $job ("Studio " + [char]0x6D4B + [char]0x8BD5)
$setup = Join-Path $job "LumasyncStudio-Setup.exe"
$app = Join-Path $dest $ExeName
$remove = Join-Path $dest "unins000.exe"
$report = Join-Path $dest "studio_selftest.json"
$expected = (Get-FileHash -LiteralPath $Reference -Algorithm SHA256).Hash
$registration = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\yunyouren.LumasyncStudio_is1'
$logs = [Collections.Generic.List[string]]::new()

function Get-IntegrationSnapshot {
    $registered = Get-ItemProperty -LiteralPath $registration -ErrorAction SilentlyContinue
    $state = @($registered.InstallLocation, $registered.UninstallString, $registered.DisplayVersion)
    foreach ($place in 'DesktopDirectory','Programs') {
        $path = Join-Path ([Environment]::GetFolderPath($place)) 'Lumasync Studio.lnk'
        $state += if ([IO.File]::Exists($path)) { (Get-FileHash -LiteralPath $path).Hash } else { 'absent' }
    }
    return $state -join '|'
}

function Invoke-SetupTest([string]$Name, [switch]$Uninstall, [switch]$ExpectFailure, [string]$Folder=$dest) {
    $log = Join-Path $job "$Name.log"
    $logs.Add($log)
    $exe = if ($Uninstall) { $remove } else { $setup }
    $options = @('/VERYSILENT','/SUPPRESSMSGBOXES','/NORESTART',('/LOG="'+$log+'"'))
    if (-not $Uninstall) {
        $options += @('/NOREGISTER=1','/SP-',('/DIR="'+$Folder+'"'))
        $options += if ($Name -eq 'first') { '/LANG=zh' } else { '/LANG=en' }
    }
    $proc = Start-Process -FilePath $exe -WorkingDirectory $job -ArgumentList $options -PassThru -WindowStyle Hidden
    if (-not $proc.WaitForExit(60000)) { throw "$Name timed out" }
    # The uninstaller delegates file removal to its second process.
    if ($Uninstall -and -not $ExpectFailure -and $proc.ExitCode -eq 0) {
        $watch = [Diagnostics.Stopwatch]::StartNew()
        while ($watch.Elapsed.TotalSeconds -lt 15 -and
               ([IO.File]::Exists($remove) -or -not (Select-String -LiteralPath $log -SimpleMatch 'Uninstallation process succeeded' -Quiet))) {
            Start-Sleep -Milliseconds 100
        }
    }
    if (($proc.ExitCode -ne 0) -ne $ExpectFailure.IsPresent -or -not [IO.File]::Exists($log)) {
        $detail = Get-Content -LiteralPath $log -Encoding UTF8 -Tail 9 -ErrorAction SilentlyContinue
        throw "$Name returned $($proc.ExitCode). $detail"
    }
}

function Assert-UserData {
    foreach ($path in $userData.Keys) {
        if (-not [IO.File]::Exists($path) -or (Get-FileHash -LiteralPath $path).Hash -ne $userData[$path]) {
            throw "Changed personal data in $path"
        }
    }
    if (Test-Path -LiteralPath (Join-Path $dest 'profiles\showcase.json')) { throw "Deleted sample restored" }
}

$before = Get-IntegrationSnapshot
[void][IO.Directory]::CreateDirectory($job)
Write-Host "Installer test directory: $job"
[IO.File]::Copy((Resolve-Path -LiteralPath $Installer).ProviderPath, $setup, $false)
if ((Get-FileHash -LiteralPath $setup).Hash -ne (Get-FileHash -LiteralPath $Installer).Hash) { throw "Installer copy mismatch" }
Invoke-SetupTest first
if ((Get-IntegrationSnapshot) -ne $before) { throw "Unexpected shell integration during isolated verification" }
$manifest = @($ExeName, "unins000.exe", "unins000.dat") + $Assets
$actual = @([IO.Directory]::GetFiles($dest, '*', 'AllDirectories') | ForEach-Object { $_.Substring($dest.Length + 1).Replace('\','/') })
if (Compare-Object $manifest $actual) { throw "Unexpected installed files: $actual" }
if ((Get-FileHash -LiteralPath $app).Hash -ne $expected) { throw "Wrong application in setup" }
Invoke-StudioCommand $app "--selftest"
$check = Get-Content -LiteralPath $report -Raw -Encoding UTF8 | ConvertFrom-Json
if (-not $check.ok -or $check.root -ne $dest -or $check.portable -or $check.program_count -ne 10 -or
    $check.version -ne (Get-Item -LiteralPath $setup).VersionInfo.ProductVersion.Trim()) {
    throw "Installed app did not pass the standalone selftest"
}
Write-Host "PASS Windows x64 setup v$($check.version) #$($check.build), manifest and application hash"

$portable = Join-Path $job 'portable'
[void][IO.Directory]::CreateDirectory((Join-Path $portable 'data'))
Invoke-SetupTest portable -Folder $portable -ExpectFailure
if (Test-Path -LiteralPath (Join-Path $portable $ExeName)) { throw "Setup entered a portable directory" }

$userData = @{}
foreach ($name in 'profiles/default.json','profiles/custom.json','studio_settings.json','studio_window.json',
                 'todos.json','editor_drafts.json','my_plugins/test.py','media/photo.png') {
    $path = Join-Path $dest $name
    [void][IO.Directory]::CreateDirectory((Split-Path -Parent $path))
    [IO.File]::WriteAllText($path, "test-$name")
    $userData[$path] = (Get-FileHash -LiteralPath $path).Hash
}
Remove-Item -LiteralPath (Join-Path $dest 'profiles\showcase.json')
# Simulate a running application without interrupting an active display.
$locked = [IO.File]::Open($app, 'Open', 'Read', 'Read')
try {
    Invoke-SetupTest running -ExpectFailure
    Invoke-SetupTest busy -Uninstall -ExpectFailure
} finally { $locked.Dispose() }
Assert-UserData
if ((Get-FileHash -LiteralPath $app).Hash -ne $expected) { throw "Busy executable modified" }
[IO.File]::WriteAllText($app, 'old test binary')
Invoke-SetupTest upgrade
if ((Get-FileHash -LiteralPath $app).Hash -ne $expected) { throw "Upgrade did not replace the old executable" }
Assert-UserData
Invoke-SetupTest uninstall -Uninstall
if ([IO.File]::Exists($app) -or [IO.File]::Exists($remove)) { throw "Uninstall left executable files" }
Assert-UserData
if ((Get-IntegrationSnapshot) -ne $before) { throw "Existing installation changed" }
Write-Host "PASS upgrade, uninstall, in-use and portable guards, retained all personal files"

# Clean only the test files and empty directories after a successful uninstall.
# Keep failed runs intact for diagnosis.
$known = @($logs) + @($setup, $report, (Join-Path $dest 'my_plugins\README.md')) + @($userData.Keys)
foreach ($path in $known) {
    if (-not $path.StartsWith($job + '\', [StringComparison]::OrdinalIgnoreCase)) { throw "Unexpected test file path" }
    if ([IO.File]::Exists($path)) { Remove-Item -LiteralPath $path }
}
foreach ($path in @((Join-Path $dest 'my_plugins'),(Join-Path $dest 'profiles'),(Join-Path $dest 'media'),
                    (Join-Path $dest 'cache'),$dest,(Join-Path $portable 'data'),$portable,$job)) {
    if ([IO.Directory]::Exists($path) -and -not [IO.Directory]::GetFileSystemEntries($path).Length) {
        [IO.Directory]::Delete($path, $false)
    }
}
