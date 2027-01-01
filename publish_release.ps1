# The default is a local rehearsal. Publishing requires an already pushed tag
# at the current commit and never replaces assets on an existing release.
[CmdletBinding()]
param([switch]$Publish, [string]$NotesFile)

$ErrorActionPreference = 'Stop'
Push-Location -LiteralPath $PSScriptRoot
try {
    $version = (Get-Content src-tauri/tauri.conf.json -Raw -Encoding UTF8 | ConvertFrom-Json).version
    $tag = "v$version"
    $packageDir = Join-Path $PSScriptRoot 'cache\packages'
    $setup = Join-Path $packageDir 'LumasyncStudio-Setup.exe'
    $zip = Join-Path $packageDir 'LumasyncStudio-portable.zip'
    $artifacts = @($setup, "$setup.sha256", $zip, "$zip.sha256")
    if ($Publish) {
        $commit = git rev-parse HEAD
        if ($LASTEXITCODE -or -not $commit) { throw "Not a Git checkout." }
        $pending = git status --porcelain
        if ($LASTEXITCODE -or $pending) { throw "Commit changes before publishing." }
        $remote = gh api "repos/{owner}/{repo}/commits/$tag" --jq '.sha'
        if ($LASTEXITCODE -or $remote -ne $commit) { throw "Push $tag at HEAD before publishing." }
        if ($NotesFile) { $NotesFile = (Resolve-Path -LiteralPath $NotesFile).ProviderPath }
    }

    & ./build_release.ps1 -PackagesOnly
    & ./tests/release.ps1 -TestPortable -ArchivePath $zip
    python tests/editor.py
    if ($LASTEXITCODE) { throw "Editor regression failed." }
    foreach ($file in $setup, $zip) {
        $digest = (Get-FileHash -LiteralPath $file -Algorithm SHA256).Hash.ToLowerInvariant()
        $line = [IO.File]::ReadAllText("$file.sha256").Trim()
        if ($line -cne "$digest  $(Split-Path -Leaf $file)") { throw "Wrong checksum for $file" }
    }
    if (-not $Publish) {
        Write-Host "Verified $tag locally in $packageDir. No release was published."
        return
    }

    $pending = git status --porcelain
    if ($LASTEXITCODE -or $pending -or (git rev-parse HEAD) -ne $commit) { throw "Checkout changed while building." }
    $options = if ($NotesFile) { @('--notes-file', $NotesFile) } else { @('--generate-notes') }
    gh release create $tag @artifacts --draft --verify-tag --title "Lumasync Studio $tag - Windows x64" @options
    if ($LASTEXITCODE) { throw "Release creation failed. Check GitHub for an existing release or draft." }
    $draft = gh release view $tag --json isDraft,assets | ConvertFrom-Json
    if ($LASTEXITCODE -or -not $draft.isDraft -or $draft.assets.Count -ne 4) { throw "Unexpected GitHub draft." }
    foreach ($file in $artifacts) {
        $hash = (Get-FileHash -LiteralPath $file -Algorithm SHA256).Hash
        $asset = $draft.assets | Where-Object name -eq (Split-Path -Leaf $file)
        if ($asset.state -ne 'uploaded' -or $asset.digest -ne "sha256:$hash") {
            throw "Upload not verified for $file. Release remains a draft."
        }
    }
    gh release edit $tag --draft=false --latest
    if ($LASTEXITCODE) { throw "Could not publish the verified draft." }
} finally {
    Pop-Location
}
