[CmdletBinding()]
param(
    [switch]$SkipTests,
    [switch]$SkipZip,
    [switch]$SkipSetup,
    [switch]$PackagesOnly,
    [switch]$SkipInstall,
    [switch]$Rollback,
    [string]$PortableDir
)

$ErrorActionPreference = "Stop"
$WorkspaceDir = Split-Path -Parent $PSScriptRoot
if (-not $PortableDir) { $PortableDir = Join-Path $WorkspaceDir "LumasyncStudio" }
$PortableDir = [IO.Path]::GetFullPath($PortableDir).TrimEnd('\')
$InstallDir = Join-Path $env:LOCALAPPDATA "Programs\LumasyncStudio"
$PackageDir = if ($PackagesOnly) { Join-Path $PSScriptRoot "cache\packages" } else { $WorkspaceDir }
$ZipPath = Join-Path $PackageDir "LumasyncStudio-portable.zip"
$SetupPath = Join-Path $PackageDir "LumasyncStudio-Setup.exe"
$ExeName = "LumasyncStudio.exe"
$PublicAssets = @(
    "README.md", "LICENSE", "demo_poster.png",
    "docs/assets/editor-wide.png", "docs/assets/ai-status.png",
    "docs/assets/todos.png", "docs/assets/system-monitor.png",
    "examples/hello_plugin.json", "examples/hello_plugin.py"
)
$Assets = $PublicAssets + @("profiles/default.json", "profiles/showcase.json", "my_plugins/README.md")
# One read-only marker is the only data/ entry. No user or template JSON in an upgrade ZIP.
$PortableAssets = $PublicAssets + @("data/portable.txt")

function Get-StudioAssetSource([string]$Base, [string]$Asset) {
    if ($Asset -eq "data/portable.txt") { return (Join-Path $PSScriptRoot "docs/portable.txt") }
    return (Join-Path $Base $Asset)
}

function Invoke-StudioCargo([string]$Action) {
    $options = @($Action, "--manifest-path", "src-tauri/Cargo.toml", "--offline", "--locked")
    $originalFlags = $env:CARGO_ENCODED_RUSTFLAGS
    try {
        if ($Action -eq "build") {
            # The Tauri development runtime embeds the absolute project path.
            $options += @("--release", "--features", "tauri/custom-protocol")
            # Keep dependency panic locations useful without including the builder's home directory.
            # Cargo's encoded separator also handles paths containing spaces.
            $flags = @()
            if ($originalFlags) { $flags += $originalFlags }
            elseif ($env:RUSTFLAGS) { $flags += $env:RUSTFLAGS.Trim() -split '\s+' }
            if ($env:USERPROFILE) { $flags += "--remap-path-prefix=$env:USERPROFILE=/builder" }
            if ($env:CARGO_HOME) { $flags += "--remap-path-prefix=$env:CARGO_HOME=/cargo" }
            if ($env:RUSTUP_HOME) { $flags += "--remap-path-prefix=$env:RUSTUP_HOME=/rustup" }
            $flags += "--remap-path-prefix=$PSScriptRoot=/studio"
            $env:CARGO_ENCODED_RUSTFLAGS = $flags -join [char]31
        }
        cargo @options
        if ($LASTEXITCODE -ne 0) { throw "cargo $Action failed ($LASTEXITCODE)" }
    } finally {
        $env:CARGO_ENCODED_RUSTFLAGS = $originalFlags
    }
}

function Invoke-StudioCommand([string]$Exe, [string]$Action) {
    # A GUI-subsystem executable needs explicit waiting and UTF-8 stdout capture.
    $info = [Diagnostics.ProcessStartInfo]::new($Exe, $Action)
    $info.WorkingDirectory = Split-Path -Parent $Exe
    $info.CreateNoWindow = $true
    $info.UseShellExecute = $false
    $info.RedirectStandardOutput = $true
    $info.StandardOutputEncoding = [Text.Encoding]::UTF8
    $p = [Diagnostics.Process]::Start($info)
    try {
        $reader = $p.StandardOutput.ReadToEndAsync()
        if (-not $p.WaitForExit(30000)) { throw "Timed out waiting for $Exe $Action" }
        if ($p.ExitCode -ne 0) { throw "$Exe $Action failed ($($p.ExitCode))" }
        if ($Action -in "--status", "--diagnose") {
            $json = $reader.GetAwaiter().GetResult()
            if (-not $json.Trim()) { throw "No response from $Exe $Action" }
            return ($json | ConvertFrom-Json)
        }
    } finally { $p.Dispose() }
}

function Test-StudioStatusSupport([string]$Exe) {
    $ver = (Get-Item -LiteralPath $Exe).VersionInfo
    return ($ver.FileMajorPart -gt 3 -or ($ver.FileMajorPart -eq 3 -and $ver.FileMinorPart -ge 1))
}

function Get-StudioSession([string[]]$Paths) {
    $running = @(Get-Process -Name LumasyncStudio -ErrorAction SilentlyContinue |
        Where-Object { $_.SessionId -eq [Diagnostics.Process]::GetCurrentProcess().SessionId })
    if ($running.Count -eq 0) { return $null }
    if ($SkipInstall -and $running.Count -eq 1 -and $running[0].Path -eq (Join-Path $InstallDir $ExeName)) {
        return $null
    }
    if ($running.Count -ne 1 -or $running[0].Path -notin $Paths) {
        throw "Another Lumasync Studio instance is active outside the selected installation. Left it untouched."
    }
    $proc = $running[0]
    $exe = $proc.Path
    if (Test-StudioStatusSupport $exe) {
        $state = Invoke-StudioCommand $exe "--status"
        if (-not $state.running -or $state.pid -ne $proc.Id -or $state.exe -ne $exe) {
            throw "The instance responding to --status is not the selected process."
        }
        if ($state.editor_dirty) { throw "Save or discard the editor draft before upgrading. Nothing was stopped." }
        return $state
    }

    # Version 3.0 has --quit but no --status. Read its local API without opening a second window.
    $prefs = Get-Content -LiteralPath (Join-Path (Split-Path -Parent $exe) "studio_settings.json") -Raw -Encoding UTF8 | ConvertFrom-Json
    $port = [int]$prefs.local_api_port
    $status = $null
    if ($prefs.local_api_enabled -and $port -gt 0) {
        $status = (Invoke-RestMethod -Uri "http://127.0.0.1:$port/health" -TimeoutSec 3).status
    }
    if ($null -eq $status) {
        $status = [pscustomobject]@{running=$prefs.autostart_broadcast; connected=$false}
    }
    return [pscustomobject]@{
        exe=$exe; pid=$proc.Id; visible=[bool]$proc.MainWindowTitle; status=$status
        api_port=if ($prefs.local_api_enabled) {$port} else {$null}
    }
}

function Stop-StudioSession($Session) {
    if ($null -eq $Session) { return }
    $proc = Get-Process -Id $Session.pid -ErrorAction SilentlyContinue
    if ($null -eq $proc) { return }
    if ($proc.Path -ne $Session.exe) { throw "Process changed, refusing to send --quit." }
    Invoke-StudioCommand $Session.exe "--quit"
    if (-not $proc.WaitForExit(15000)) { throw "The old program did not exit. No process was killed." }
}

function Start-StudioSession($Session, [string]$ExpectedBuild) {
    if ($null -eq $Session) { return }
    $exe = $Session.exe
    $modern = Test-StudioStatusSupport $exe
    $parameters = @()
    if (-not $Session.visible -or $Session.minimized) { $parameters += "--minimized" }
    if ($Session.profile -and $Session.profile -notmatch '["\\/]') {
        # This session may have been started with --profile instead of the saved default.
        $parameters += @("--profile", ('"' + $Session.profile + '"'))
    }
    if ($Session.status.running) {
        $parameters += "--autostart-broadcast"
        if ($modern) {
            if ($Session.status.locked) { $parameters += "--resume-locked" }
            if ($null -ne $Session.status.active_index) { $parameters += "--resume-page=$([int]$Session.status.active_index)" }
            if ($null -ne $Session.status.brightness) { $parameters += "--resume-brightness=$([int]$Session.status.brightness)" }
        }
    }
    $start = @{ FilePath=$exe; WorkingDirectory=(Split-Path -Parent $exe); PassThru=$true; WindowStyle="Hidden" }
    if ($parameters.Count) { $start.ArgumentList = $parameters }
    $proc = Start-Process @start
    $Session.pid = $proc.Id
    $timer = [Diagnostics.Stopwatch]::StartNew()
    $reason = "startup incomplete"
    while ($timer.Elapsed.TotalSeconds -lt 22) {
        Start-Sleep -Milliseconds 400
        if ($proc.HasExited) { throw "New process exited early ($($proc.ExitCode))" }
        if ($modern) {
            try { $current = Invoke-StudioCommand $exe "--status" }
            catch { $reason = $_.Exception.Message; continue }
            if ($current.pid -ne $proc.Id -or $current.exe -ne $exe) { $reason="wrong process"; continue }
            if ($ExpectedBuild -and $current.build -ne $ExpectedBuild) { throw "Wrong runtime build." }
            if ($Session.profile -and $current.profile -ne $Session.profile) { throw "Active profile did not restore." }
            if (-not $current.tray_ready) { $reason="tray not registered"; continue }
            if ($Session.api_port -and $current.api_port -ne $Session.api_port) { $reason="API not restored"; continue }
            if ($Session.visible -and -not $Session.minimized -and -not $current.visible) { $reason="window not restored"; continue }
            $status = $current.status
        } elseif ($Session.api_port) {
            try { $status = (Invoke-RestMethod -Uri "http://127.0.0.1:$($Session.api_port)/health" -TimeoutSec 2).status }
            catch { $reason = $_.Exception.Message; continue }
        } else {
            if ($timer.Elapsed.TotalSeconds -gt 2) { return }
            continue
        }
        if ($status.running -ne $Session.status.running) { $reason="broadcast state"; continue }
        if ($modern -and $status.running) {
            if ($null -ne $Session.status.locked -and $status.locked -ne $Session.status.locked) { $reason="page lock"; continue }
            if ($null -ne $Session.status.brightness -and $status.brightness -ne $Session.status.brightness) { $reason="brightness"; continue }
        }
        if ($Session.status.connected -and -not $status.connected) { $reason="serial reconnect"; continue }
        if ($Session.status.connected -and -not $status.blanked -and $status.renders -lt 1) { $reason="first frame"; continue }
        if ($timer.Elapsed.TotalSeconds -ge 2) {
            Write-Host "Restored process $($proc.Id), broadcasting=$($status.running), connected=$($status.connected)"
            return
        }
    }
    throw "Startup verification failed: $reason"
}

function Copy-StudioAssets([string]$Dir, [switch]$Portable) {
    $existing = [IO.File]::Exists((Join-Path $Dir $ExeName)) -and [IO.Directory]::Exists((Join-Path $Dir "profiles"))
    $items = if ($Portable) { $PortableAssets } else { $Assets }
    foreach ($asset in $items) {
        # Do not resurrect a stock profile the user renamed or deleted.
        if ($existing -and $asset.StartsWith("profiles/")) { continue }
        $target = Join-Path $Dir $asset
        # Ship missing defaults on first installation. Never overwrite personal files.
        if ($asset -ne "README.md" -and (Test-Path -LiteralPath $target)) { continue }
        [void][IO.Directory]::CreateDirectory((Split-Path -Parent $target))
        Copy-Item -LiteralPath (Get-StudioAssetSource $PSScriptRoot $asset) -Destination $target -Force
    }
}

function Get-StudioShowcaseUpdate([string]$Dir, [string]$Stage) {
    $path = Join-Path $Dir 'profiles\showcase.json'
    if (-not [IO.File]::Exists($path)) { return }
    # Stock files from 1a241e2 and f561142 (LF and CRLF). A changed, renamed
    # or deleted personal copy must never be replaced by a packaged sample.
    $stock = @(
        'D80D44B092BAABB086B684FEA6FBB0FB4E0EC7B1EC02BD1980B0D705EF2145D6',
        'D276CF4CFD2F1B4C45327DBAAEF6B05EAB751D054700C85E2627339FF9161010',
        '65A4752F74F667678E34B4EE7DF2960EA59CCAEE780EAE8EFB6AC47A6FC40F48',
        '7E08B2FC50727F6949B68E1CA94C2A456D79FDCCC7382A3C4A367909CC6317FD'
    )
    $hash = (Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash
    if ($hash -in $stock) {
        return @{source=(Join-Path $Stage 'profiles\showcase.json'); target=$path; backup=$null; expected=$hash}
    }
}

function Assert-StudioPublicBinary([string]$Exe) {
    $bytes = [IO.File]::ReadAllBytes($Exe)
    foreach ($encoding in @([Text.Encoding]::UTF8, [Text.Encoding]::Unicode)) {
        $text = $encoding.GetString($bytes)
        foreach ($path in @($env:USERPROFILE, $PSScriptRoot)) {
            if ($path -and $text.IndexOf($path, [StringComparison]::OrdinalIgnoreCase) -ge 0) {
                throw "The executable still contains a local build path. Rebuild it before publishing."
            }
        }
    }
}

function New-StudioArchive([string]$Stage, [string]$Destination) {
    Assert-StudioPublicBinary (Join-Path $Stage $ExeName)
    $items = $PortableAssets
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $archive = [IO.Compression.ZipFile]::Open($Destination, 'Create')
    try {
        foreach ($asset in @($ExeName) + $items) {
            $source = Get-StudioAssetSource $Stage $asset
            [void][IO.Compression.ZipFileExtensions]::CreateEntryFromFile($archive, $source, $asset)
        }
    } finally { $archive.Dispose() }
    $archive = [IO.Compression.ZipFile]::OpenRead($Destination)
    try {
        $stream = $archive.GetEntry($ExeName).Open()
        try { $hash = (Get-FileHash -InputStream $stream -Algorithm SHA256).Hash }
        finally { $stream.Dispose() }
        if ((Compare-Object @($archive.Entries.FullName) (@($ExeName) + $items)) -or
            $hash -ne (Get-FileHash -LiteralPath (Join-Path $Stage $ExeName)).Hash) {
            throw "Portable archive did not match the staged build."
        }
    } finally { $archive.Dispose() }
}

function Get-StudioCompiler {
    $installed = Get-Command ISCC.exe -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
    $paths = @(
        $env:ISCC_EXE
        (Join-Path $PSScriptRoot "cache\tools\inno-7.1.1\ISCC.exe")
        $installed.Source
        "$env:LOCALAPPDATA\Programs\Inno Setup 7\ISCC.exe"
        "$env:ProgramFiles\Inno Setup 7\ISCC.exe"
        "${env:ProgramFiles(x86)}\Inno Setup 7\ISCC.exe"
    )
    foreach ($path in $paths) {
        if ($path -and [IO.File]::Exists($path)) { return $path }
    }
    throw "Install Inno Setup 7 x64 or set ISCC_EXE to ISCC.exe. Use -SkipSetup for a ZIP-only build."
}

function New-StudioInstaller([string]$Stage, [string]$Compiler) {
    $exe = Join-Path $Stage $ExeName
    Assert-StudioPublicBinary $exe
    $script = Join-Path $PSScriptRoot 'installer\LumasyncStudio.iss'
    $output = Join-Path $Stage 'LumasyncStudio-Setup.exe'
    $log = Join-Path $Stage 'compiler.log'
    $temp = $env:TEMP
    $tmp = $env:TMP
    try {
        $env:TEMP = $env:TMP = [IO.Directory]::CreateDirectory((Join-Path $Stage "compiler-temp")).FullName
        & $Compiler --no-ide-signtools "--define=Stage=$Stage" "--output-dir=$Stage" $script *> $log
        if ($LASTEXITCODE -ne 0 -or -not [IO.File]::Exists($output)) {
            throw "Installer build failed. $(Get-Content -LiteralPath $log -Tail 10 | Out-String)"
        }
    } finally {
        $env:TEMP = $temp
        $env:TMP = $tmp
    }
    Assert-StudioPublicBinary $output
    if ((Get-Item -LiteralPath $output).VersionInfo.ProductVersion.Trim() -ne (Get-Item -LiteralPath $exe).VersionInfo.ProductVersion) {
        throw "Installer version does not match the program."
    }
    & (Join-Path $PSScriptRoot 'tests\installer.ps1') -Installer $output -Reference $exe
    return $output
}

function Add-StudioPackage([array]$Files, [string]$Package, [string]$Destination) {
    $hash = (Get-FileHash -LiteralPath $Package -Algorithm SHA256).Hash.ToLowerInvariant()
    [IO.File]::WriteAllText("$Package.sha256", "$hash  $(Split-Path -Leaf $Destination)`n", [Text.Encoding]::ASCII)
    $Files + @(@{source=$Package; target=$Destination; backup=$null},
               @{source="$Package.sha256"; target="$Destination.sha256"; backup=$null})
}

function Publish-StudioRelease([array]$Files, $Session, [string]$Build) {
    $prepared = [Collections.Generic.List[object]]::new()
    $txn = [guid]::NewGuid().ToString("N")
    $stopped = $false
    $restarted = $false
    try {
        # Allocate and verify all candidates before interrupting the running program.
        foreach ($item in $Files) {
            $target = $item.target
            $sourceHash = (Get-FileHash -LiteralPath $item.source -Algorithm SHA256).Hash
            $exists = [IO.File]::Exists($target)
            if ($exists -and (Get-FileHash -LiteralPath $target -Algorithm SHA256).Hash -eq $sourceHash) { continue }
            [void][IO.Directory]::CreateDirectory((Split-Path -Parent $target))
            $entry = [pscustomobject]@{
                target=$target; next="$target.$txn.next"; saved="$target.$txn.old"
                backup=$item.backup; original=$exists; changed=$false; hash=$sourceHash; expected=$item.expected
            }
            $prepared.Add($entry)
            # Copy into the destination directory to inherit its local ACL and integrity level.
            [IO.File]::Copy($item.source, $entry.next, $false)
            if ((Get-FileHash -LiteralPath $entry.next -Algorithm SHA256).Hash -ne $sourceHash) {
                throw "Copy mismatch for $target"
            }
        }
        if ($prepared.Count -eq 0) { Write-Host "All selected files are already up to date."; return }
        if ($Session -and $Session.exe -in $prepared.target) {
            Stop-StudioSession $Session
            $stopped = $true
        }
        foreach ($entry in $prepared) {
            # The editor could have saved a last-minute change during staging.
            if ($entry.expected -and (-not [IO.File]::Exists($entry.target) -or
                (Get-FileHash -LiteralPath $entry.target -Algorithm SHA256).Hash -ne $entry.expected)) { continue }
            if ($entry.original) {
                [IO.File]::Replace($entry.next, $entry.target, $entry.saved)
            } else {
                [IO.File]::Move($entry.next, $entry.target)
            }
            $entry.changed = $true
            if ((Get-FileHash -LiteralPath $entry.target -Algorithm SHA256).Hash -ne $entry.hash) {
                throw "Verification failed for $($entry.target)"
            }
        }
        if ($stopped) {
            $restarted = $true
            Start-StudioSession $Session $Build
        }
    } catch {
        $failure = $_.Exception.Message
        if ($restarted) {
            # Only stop the process we started. Never overwrite a busy executable.
            Stop-StudioSession $Session
        }
        $problems = @()
        for ($i = $prepared.Count - 1; $i -ge 0; --$i) {
            $entry = $prepared[$i]
            if (-not $entry.changed) { continue }
            try {
                if ($entry.original) { [IO.File]::Replace($entry.saved, $entry.target, $entry.next) }
                else { [IO.File]::Move($entry.target, $entry.next) }
            } catch { $problems += "Restore $($entry.saved): $($_.Exception.Message)" }
        }
        if ($stopped -and -not $problems.Count) {
            try { Start-StudioSession $Session "" }
            catch { $problems += "Restart old program: $($_.Exception.Message)" }
        }
        if ($problems.Count) { throw "$failure. Rollback needs attention: $($problems -join ' / ')" }
        throw "Update cancelled, original files retained: $failure"
    } finally {
        foreach ($entry in $prepared) {
            if ([IO.File]::Exists($entry.next)) { Remove-Item -LiteralPath $entry.next -ErrorAction SilentlyContinue }
        }
    }
    foreach ($entry in $prepared) {
        if (-not $entry.original -or -not $entry.changed) { continue }
        if ($entry.backup) {
            # Keep exactly one previous binary per installation. Existing personal backups are unrelated.
            try {
                [void][IO.Directory]::CreateDirectory((Split-Path -Parent $entry.backup))
                Move-Item -LiteralPath $entry.saved -Destination $entry.backup -Force
            } catch { Write-Warning "Previous build retained at $($entry.saved): $_" }
        } else { Remove-Item -LiteralPath $entry.saved }
    }
}

function Set-StudioShortcut {
    $path = Join-Path ([Environment]::GetFolderPath("DesktopDirectory")) "Lumasync Studio.lnk"
    $target = Join-Path $InstallDir $ExeName
    $shortcut = (New-Object -ComObject WScript.Shell).CreateShortcut($path)
    if ([IO.File]::Exists($path)) {
        if ($shortcut.TargetPath -eq $target) { return }
        if ($shortcut.TargetPath -ne (Join-Path $PortableDir $ExeName)) {
            Write-Warning "Existing custom shortcut was left unchanged: $path"
            return
        }
    }
    $shortcut.TargetPath = $target
    $shortcut.WorkingDirectory = $InstallDir
    $shortcut.IconLocation = "$target,0"
    $shortcut.Save()
}

function Get-StudioBackup([string]$Dir) {
    $base = if ($Dir -eq $PortableDir) { Join-Path $Dir "data" } else { $Dir }
    return (Join-Path $base "cache\LumasyncStudio.previous.exe")
}

function Invoke-StudioRelease {
    if ($PortableDir -eq $InstallDir -or $PortableDir -eq $PSScriptRoot) {
        throw "Choose a separate portable directory, outside the source and installed application."
    }
    if ($PackagesOnly -and ($Rollback -or ($SkipSetup -and $SkipZip))) {
        throw "Package-only builds need at least one output and cannot roll back installed applications."
    }
    if (-not $SkipSetup -and -not $Rollback) { $compiler = Get-StudioCompiler }
    $dirs = @($PortableDir)
    if (-not $SkipInstall) { $dirs = @($InstallDir, $PortableDir) }
    if ($PackagesOnly) { $dirs = @() }
    if ($Rollback) {
        $source = Get-StudioBackup $dirs[0]
        if (-not (Test-Path -LiteralPath $source -PathType Leaf)) { throw "No previous build at $source" }
    } else {
        if (-not $SkipTests) { Invoke-StudioCargo test }
        Invoke-StudioCargo build
        $source = Join-Path $PSScriptRoot "src-tauri\target\release\lumasync-studio.exe"
    }

    $cache = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot "cache"))
    $stage = Join-Path $cache ("release-" + [guid]::NewGuid().ToString("N"))
    try {
        [void][IO.Directory]::CreateDirectory($stage)
        $exe = Join-Path $stage $ExeName
        Copy-Item -LiteralPath $source -Destination $exe
        Copy-StudioAssets $stage
        Invoke-StudioCommand $exe "--selftest"
        $report = Get-Content -LiteralPath (Join-Path $stage "studio_selftest.json") -Raw -Encoding UTF8 | ConvertFrom-Json
        if (-not $report.ok -or ($report.program_count -ne 10 -and -not ($Rollback -and $report.program_count -eq 8)) -or $report.root -ne $stage) {
            throw "Staged selftest did not pass for all expected programs."
        }
        if (-not $Rollback) {
            $sample = Get-Content -LiteralPath (Join-Path $stage 'profiles\showcase.json') -Raw -Encoding UTF8 | ConvertFrom-Json
            if (Compare-Object @($report.render_checks.type_id) @($sample.pages.program)) {
                throw "The showcase must include each built-in program exactly once."
            }
        }
        if (-not $Rollback -and (-not $report.build -or $report.version -ne (Get-Item -LiteralPath $exe).VersionInfo.ProductVersion)) {
            throw "Staged build number or version mismatch."
        }
        Write-Host "Selftest passed: $($report.version) #$($report.build), $($report.program_count) programs."
        $legacy = $Rollback -and $null -eq $report.portable
        if ($legacy) {
            if ($SkipInstall) { throw "Cannot restore a flat build over portable data/." }
            Write-Warning "Older build cannot read data/. Rolling back only the installed app, preserving portable files."
            $dirs = @($InstallDir)
        }
        $binaries = @($dirs | ForEach-Object { Join-Path $_ $ExeName })
        $files = @()
        foreach ($dir in $dirs) {
            $files += @{source=$exe; target=(Join-Path $dir $ExeName); backup=(Get-StudioBackup $dir)}
            if (-not $Rollback -and $dir -ne $PortableDir) {
                $sample = Get-StudioShowcaseUpdate $dir $stage
                if ($sample) { $files += $sample }
            }
        }
        if (-not $SkipZip -and -not $legacy) {
            $archive = Join-Path $stage "portable.zip"
            New-StudioArchive $stage $archive
            $unpacked = Join-Path $stage "portable-check"
            [IO.Compression.ZipFile]::ExtractToDirectory($archive, $unpacked)
            Invoke-StudioCommand (Join-Path $unpacked $ExeName) "--selftest"
            $check = Get-Content -LiteralPath (Join-Path $unpacked "data\studio_selftest.json") -Raw -Encoding UTF8 | ConvertFrom-Json
            if (-not $check.ok -or -not $check.portable -or $check.build -ne $report.build -or
                $check.root -ne (Join-Path $unpacked "data") -or $check.program_count -ne $report.program_count -or
                (Compare-Object @("default", "showcase") @($check.profiles))) {
                throw "Unpacked ZIP did not initialize its own portable data."
            }
            Write-Host "Portable ZIP selftest passed: isolated data and both stock profiles."
            $files = Add-StudioPackage $files $archive $ZipPath
        }
        if (-not $SkipSetup -and -not $Rollback) {
            $setup = New-StudioInstaller $stage $compiler
            $files = Add-StudioPackage $files $setup $SetupPath
        }
        $session = if (-not $PackagesOnly) { Get-StudioSession $binaries }
        foreach ($dir in $dirs) { Copy-StudioAssets $dir -Portable:($dir -eq $PortableDir) }
        Publish-StudioRelease $files $session $report.build
        if (-not $PackagesOnly -and -not $SkipInstall) { Set-StudioShortcut }
        Write-Host "Verified release $($report.version) #$($report.build) SHA256 $((Get-FileHash -LiteralPath $exe).Hash)"
        foreach ($file in $files) { Write-Host "  $($file.target)" }
    } finally {
        if ([IO.Directory]::Exists($stage)) {
            $actual = (Resolve-Path -LiteralPath $stage).ProviderPath
            if ((Split-Path -Parent $actual) -eq $cache -and (Split-Path -Leaf $actual) -match '^release-[a-f0-9]{32}$') {
                Remove-Item -LiteralPath $actual -Recurse -Force
            }
        }
    }
}

# Dot-sourcing exposes the same transaction to the isolated rollback regression test.
if ($MyInvocation.InvocationName -ne ".") {
    Push-Location -LiteralPath $PSScriptRoot
    try { Invoke-StudioRelease }
    finally { Pop-Location }
}
