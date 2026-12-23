<#
.SYNOPSIS
  The owner's offline publish step for Endpoint health. Run on the machine that
  holds the publisher key; Claude and CI never run this with the real key.

.DESCRIPTION
  Downloads the CI-built draft release's signed exe, packages and signs the
  plugin, builds and signs feed.json, checks it with `plugin-sign check`, then
  publishes the version release and replaces the feed on `endpoint-health-feed`.
  Stops at the first failure; the draft stays unpublished until the last steps.

  -ResignOnly re-signs the current feed (sequence + 1, new expiry) and builds
  nothing: the 30-day re-sign duty.

  -LocalDir is for offline dry runs: the GitHub steps read and write folders
  under it instead of calling gh (draft\endpoint-health.exe, feed\feed.json,
  published\).  -SkipSignatureCheckDryRunOnly (needs -LocalDir) skips only
  step 2, the Authenticode and pin check of the exe.
#>
[CmdletBinding()]
param(
    [string]$Tag,
    [Parameter(Mandatory)][string]$Key,
    [Parameter(Mandatory)][string]$PluginSign,
    [string]$MinMeshDesk = '0.1.121',
    [switch]$ResignOnly,
    [string]$Repo = 'chrism544/Meshdesk-Plugins',
    [string]$LocalDir,
    [switch]$SkipSignatureCheckDryRunOnly
)
$ErrorActionPreference = 'Stop'
Import-Module (Join-Path $PSScriptRoot 'feed.psm1') -Force

$Root = Split-Path -Parent $PSScriptRoot          # endpoint-health/
$PluginId = 'com.meshdesk.endpoint-health'
$FeedTag = 'endpoint-health-feed'
$ExeName = 'endpoint-health.exe'

if ($SkipSignatureCheckDryRunOnly -and -not $LocalDir) { throw '-SkipSignatureCheckDryRunOnly needs -LocalDir (dry run only)' }
if (-not $ResignOnly -and -not $Tag) { throw '-Tag is required (unless -ResignOnly)' }
foreach ($f in $Key, $PluginSign) { if (-not (Test-Path -LiteralPath $f -PathType Leaf)) { throw "not a file: $f" } }

# --- small wrappers -----------------------------------------------------------

function Invoke-Tool {
    param([string]$Exe, [string[]]$ToolArgs, [int[]]$OkCodes = @(0))
    $out = & $Exe @ToolArgs 2>&1 | ForEach-Object { "$_" }
    if ($OkCodes -notcontains $LASTEXITCODE) {
        throw "$(Split-Path -Leaf $Exe) $($ToolArgs[0]) failed (exit $LASTEXITCODE): $($out -join ' ')"
    }
    ($out -join "`n")
}

function Invoke-Gh { param([string[]]$GhArgs, [int[]]$OkCodes = @(0)) Invoke-Tool -Exe 'gh' -ToolArgs $GhArgs -OkCodes $OkCodes }

function Write-Utf8 { param([string]$Path, [string]$Text) [System.IO.File]::WriteAllText($Path, $Text, [System.Text.UTF8Encoding]::new($false)) }

# --- the GitHub steps (each has a -LocalDir twin for dry runs) -----------------

function Get-DraftExe {
    param([string]$ReleaseTag, [string]$Dest)
    if ($LocalDir) { Copy-Item -LiteralPath (Join-Path $LocalDir "draft\$ExeName") -Destination $Dest; return }
    $dir = Split-Path -Parent $Dest
    Invoke-Gh @('release', 'download', $ReleaseTag, '-R', $Repo, '-p', $ExeName, '-D', $dir, '--clobber') | Out-Null
}

function Get-PreviousFeed {
    # The current feed as a hashtable, or $null when the feed release is not there yet.
    param([string]$Work)
    $script:FeedReleaseExists = $false
    if ($LocalDir) {
        $p = Join-Path $LocalDir 'feed\feed.json'
        if (-not (Test-Path $p)) { return $null }
        $script:FeedReleaseExists = $true
        return Get-Content -LiteralPath $p -Raw | ConvertFrom-Json -AsHashtable
    }
    $view = & gh release view $FeedTag -R $Repo 2>&1 | ForEach-Object { "$_" }
    if ($LASTEXITCODE -ne 0) {
        if (($view -join ' ') -match 'release not found') { return $null }
        throw "gh release view $FeedTag failed: $($view -join ' ')"
    }
    $script:FeedReleaseExists = $true
    # A feed release with no feed.json (an earlier run stopped halfway) is an empty previous feed.
    $names = & gh release view $FeedTag -R $Repo --json assets -q '.assets[].name' 2>&1 | ForEach-Object { "$_" }
    if ($LASTEXITCODE -ne 0) { throw "gh release view $FeedTag assets failed: $($names -join ' ')" }
    if (-not (Test-HasFeedAsset $names)) { Write-Warning "$FeedTag has no feed.json: starting from an empty feed"; return $null }
    $dir = Join-Path $Work 'prev'
    New-Item -ItemType Directory -Path $dir -Force | Out-Null
    Invoke-Gh @('release', 'download', $FeedTag, '-R', $Repo, '-p', 'feed.json', '-D', $dir, '--clobber') | Out-Null
    Get-Content -LiteralPath (Join-Path $dir 'feed.json') -Raw | ConvertFrom-Json -AsHashtable
}

function Publish-VersionRelease {
    param([string]$ReleaseTag, [string]$Zip)
    if ($LocalDir) {
        New-Item -ItemType Directory -Path (Join-Path $LocalDir 'published') -Force | Out-Null
        Copy-Item -LiteralPath $Zip -Destination (Join-Path $LocalDir 'published') -Force
        return
    }
    Invoke-Gh @('release', 'upload', $ReleaseTag, $Zip, '-R', $Repo, '--clobber') | Out-Null
    Invoke-Gh @('release', 'edit', $ReleaseTag, '-R', $Repo, '--draft=false', '--latest=false') | Out-Null
}

function Publish-Feed {
    # The two uploads are not atomic: a client fetching between them sees a
    # signature mismatch, rejects that feed and keeps its version (safe).
    param([string]$FeedPath, [string]$SigPath, [bool]$FirstTime)
    if ($LocalDir) {
        $d = Join-Path $LocalDir 'feed'
        New-Item -ItemType Directory -Path $d -Force | Out-Null
        Copy-Item -LiteralPath $SigPath -Destination $d -Force
        Copy-Item -LiteralPath $FeedPath -Destination $d -Force
        return
    }
    if ($FirstTime) {
        Invoke-Gh @('release', 'create', $FeedTag, '-R', $Repo, '--latest=false',
            '--title', 'Endpoint health feed', '--notes', 'Signed update feed. Replaced on every publish; do not edit by hand.') | Out-Null
    }
    Invoke-Gh @('release', 'upload', $FeedTag, $SigPath, '-R', $Repo, '--clobber') | Out-Null
    Invoke-Gh @('release', 'upload', $FeedTag, $FeedPath, '-R', $Repo, '--clobber') | Out-Null
}

# --- shared steps -------------------------------------------------------------

function Get-PublisherPublic {
    $out = Invoke-Tool $PluginSign @('pubkey', '--key', $Key)
    $keyId = if ($out -match '(?m)^key_id (\S+)') { $Matches[1] } else { throw "unexpected pubkey output: $out" }
    $pub = if ($out -match '(?m)^public ([0-9a-f]{64})') { $Matches[1] } else { throw "unexpected pubkey output: $out" }
    @{ KeyId = $keyId; Public = $pub }
}

function Sign-AndCheckFeed {
    param([string]$Work, $Feed, [string]$Version, [string]$Public)
    $feedPath = Join-Path $Work 'feed.json'
    Write-Utf8 $feedPath ($Feed | ConvertTo-FeedJson)
    Invoke-Tool $PluginSign @('feed', '--key', $Key, '--feed', $feedPath) | Out-Null       # writes feed.json.sig
    $sigPath = "$feedPath.sig"
    $report = Invoke-Tool $PluginSign @('check', '--feed', $feedPath, '--feed-sig', $sigPath,
        '--key', $Public, '--version', $Version, '--json')                                  # exit 0 or throws
    Write-Host "feed check: $report"
    @{ Feed = $feedPath; Sig = $sigPath }
}

# --- main ---------------------------------------------------------------------

$work = Join-Path ([System.IO.Path]::GetTempPath()) ("eh-publish-" + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $work | Out-Null
Write-Host "work folder: $work"
$pub = Get-PublisherPublic
$pins = Read-Pins (Join-Path $Root 'signing\pins.txt')

if ($ResignOnly) {
    $prev = Get-PreviousFeed $work
    if ($null -eq $prev) { throw "no $FeedTag release to re-sign" }
    $feed = New-ResignedFeed -Previous $prev
    # `plugin-sign check --version` names a release that must be in the feed: use the newest.
    $newest = @($feed.releases)[-1].version
    $files = Sign-AndCheckFeed -Work $work -Feed $feed -Version $newest -Public $pub.Public
    Publish-Feed -FeedPath $files.Feed -SigPath $files.Sig -FirstTime $false
    Write-Host "re-signed feed, sequence $($feed.sequence), expires $($feed.expires)"
    Remove-Item -Recurse -Force $work
    return
}

# The tag, the package and the crate must agree.
if ($Tag -cnotmatch '^endpoint-health-v(\d+\.\d+\.\d+(?:-broken\.\d+)?)$') { throw "bad tag: $Tag" }
$ver = $Matches[1]
$manifest = Get-Content -LiteralPath (Join-Path $Root 'package\manifest.json') -Raw | ConvertFrom-Json
if ($manifest.version -ne $ver) { throw "manifest version $($manifest.version) is not $ver" }
$cargoVer = (Select-String -Path (Join-Path $Root 'helper\Cargo.toml') -Pattern '^version\s*=\s*"([^"]+)"' | Select-Object -First 1).Matches[0].Groups[1].Value
if ($cargoVer -ne $ver) { throw "helper crate version $cargoVer is not $ver" }
$manifestPins = @($manifest.local_helper.signer_spki_sha256)
if ((($manifestPins | Sort-Object) -join ',') -ne (($pins | Sort-Object) -join ',')) {
    throw 'manifest local_helper.signer_spki_sha256 differs from signing/pins.txt'
}

# 0. the package is built from this working tree, so it must be the tagged commit, clean.
# Skipped only for the -LocalDir dry run (its scratch copy is not a git clone).
if ($LocalDir) { Write-Warning '0. source checks skipped (-LocalDir dry run only)' }
else {
    $head = (& git -C $Root rev-parse HEAD 2>&1 | ForEach-Object { "$_" }) -join ''
    if ($LASTEXITCODE -ne 0) { throw "git rev-parse HEAD failed: $head" }
    $tagCommit = (& git -C $Root rev-parse --verify --quiet "$Tag^{commit}" 2>$null | ForEach-Object { "$_" }) -join ''
    if ($LASTEXITCODE -ne 0) { $tagCommit = '' }
    $porcelain = @(& git -C $Root status --porcelain -- . 2>&1 | ForEach-Object { "$_" })
    if ($LASTEXITCODE -ne 0) { throw "git status failed: $($porcelain -join ' ')" }
    $problem = Get-SourceProblem -Tag $Tag -Head $head -TagCommit $tagCommit -Porcelain $porcelain
    if ($problem) { throw "refusing to publish: $problem" }
    Write-Host "0. source is $Tag at $head, clean"
}

# 1. the draft's exe
$exe = Join-Path $work $ExeName
Get-DraftExe -ReleaseTag $Tag -Dest $exe
Write-Host "1. downloaded $ExeName"

# 2. its signature
if ($SkipSignatureCheckDryRunOnly) { Write-Warning '2. SIGNATURE CHECK SKIPPED (dry run only)' }
else {
    $sig = Get-AuthenticodeSignature -LiteralPath $exe
    if ($sig.Status -ne 'Valid') { throw "exe signature is $($sig.Status): $($sig.StatusMessage)" }
    $spki = & (Join-Path $PSScriptRoot 'spki.ps1') $exe
    if ($pins -notcontains $spki) { throw "exe signer pin $spki is not in signing/pins.txt" }
    Write-Host "2. exe signature valid, pin $spki"
}

# 3. package
$zip = Join-Path $work "endpoint-health-$ver.zip"
$pkgJson = Invoke-Tool $PluginSign @('package', '--key', $Key, '--dir', (Join-Path $Root 'package'), '--out', $zip) | ConvertFrom-Json
$pkgCheck = Invoke-Tool $PluginSign @('check', '--package', $zip, '--key', $pub.Public, '--json')
Write-Host "3. package $($pkgJson.size) bytes, check: $pkgCheck"

# 4. the exe's size and hash
$exeJson = Invoke-Tool $PluginSign @('artifact', $exe) | ConvertFrom-Json
Write-Host "4. exe $($exeJson.size) bytes"

# 5-7. feed, sign, check
$base = "https://github.com/$Repo/releases/download/$Tag"
$prev = Get-PreviousFeed $work
$feed = New-Feed -Previous $prev -Plugin $PluginId -Version $ver -MinMeshDesk $MinMeshDesk `
    -Changes @("Endpoint health $ver") `
    -Package @{ url = "$base/endpoint-health-$ver.zip"; size = $pkgJson.size; sha256 = $pkgJson.sha256 } `
    -Helper @{ url = "$base/$ExeName"; size = $exeJson.size; sha256 = $exeJson.sha256 } `
    -Pins $pins
$files = Sign-AndCheckFeed -Work $work -Feed $feed -Version $ver -Public $pub.Public
Write-Host "5-7. feed sequence $($feed.sequence) signed and checked"

# 8. publish: version release first, then the feed
Publish-VersionRelease -ReleaseTag $Tag -Zip $zip
Publish-Feed -FeedPath $files.Feed -SigPath $files.Sig -FirstTime (-not $script:FeedReleaseExists)
Write-Host "8. published $Tag and feed sequence $($feed.sequence)"
Remove-Item -Recurse -Force $work
