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

  The current feed is always checked against the publisher key before it is
  built on, so the key never signs a feed someone else put on the release.
  -PreviousPublic (64 hex) checks it with another public key instead: for the
  first publish after a publisher-key rotation. A missing feed is refused
  unless -FirstFeed is given (the very first publish only).

  -StateFile records the sequence and SHA-256 of the last feed this machine
  published (default %LOCALAPPDATA%\MeshDesk\plugin-publish\<plugin>.json;
  <LocalDir>\publish-state.json for dry runs). A feed on the release that is
  older than, or differs from, that record is refused, since every feed the
  key ever signed still verifies.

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
    [string]$MinMeshDesk = '0.1.126',
    [switch]$ResignOnly,
    [switch]$FirstFeed,
    [string]$PreviousPublic,
    [string]$StateFile,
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
if ($ResignOnly -and $FirstFeed) { throw '-FirstFeed cannot be used with -ResignOnly' }
if ($PreviousPublic -and $PreviousPublic -cnotmatch '^[0-9a-f]{64}$') { throw '-PreviousPublic must be 64 lowercase hex characters' }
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
    # The current feed as a hashtable, after its signature checks with $Public;
    # $null only for -FirstFeed. Never builds on a feed it cannot verify.
    param([string]$Work, [string]$Public)
    $script:FeedReleaseExists = $false
    $dir = Join-Path $Work 'prev'
    New-Item -ItemType Directory -Path $dir -Force | Out-Null
    $hasFeed = $false
    $hasAssets = $false
    if ($LocalDir) {
        $src = Join-Path $LocalDir 'feed'
        $script:FeedReleaseExists = Test-Path -LiteralPath $src
        $hasFeed = Test-Path -LiteralPath (Join-Path $src 'feed.json')
        $hasAssets = $script:FeedReleaseExists -and @(Get-ChildItem -LiteralPath $src -File).Count -gt 0
        if ($hasFeed) {
            foreach ($n in 'feed.json', 'feed.json.sig') {
                $f = Join-Path $src $n
                if (Test-Path -LiteralPath $f) { Copy-Item -LiteralPath $f -Destination $dir }
            }
        }
    }
    else {
        $view = & gh release view $FeedTag -R $Repo 2>&1 | ForEach-Object { "$_" }
        if ($LASTEXITCODE -ne 0) {
            if (($view -join ' ') -notmatch 'release not found') { throw "gh release view $FeedTag failed: $($view -join ' ')" }
        }
        else {
            $script:FeedReleaseExists = $true
            $names = & gh release view $FeedTag -R $Repo --json assets -q '.assets[].name' 2>&1 | ForEach-Object { "$_" }
            if ($LASTEXITCODE -ne 0) { throw "gh release view $FeedTag assets failed: $($names -join ' ')" }
            $hasFeed = Test-HasFeedAsset $names
            $hasAssets = @($names | Where-Object { $_ }).Count -gt 0
            if ($hasFeed) {
                Invoke-Gh @('release', 'download', $FeedTag, '-R', $Repo, '-p', 'feed.json', '-p', 'feed.json.sig', '-D', $dir, '--clobber') | Out-Null
            }
        }
    }
    $others = (-not $hasFeed) -and (Test-OtherVersionPublished -ExceptTag $Tag)
    $problem = Get-FeedStartProblem -HasFeed $hasFeed -HasAssets $hasAssets -Recorded ($null -ne $script:Recorded -and $null -ne $script:Recorded.sequence) -OtherReleases $others -FirstFeed $FirstFeed
    if ($problem) { throw "refusing to publish: $problem" }
    if (-not $hasFeed) { Write-Warning 'starting a new feed at sequence 1 (-FirstFeed)'; return $null }

    $feedPath = Join-Path $dir 'feed.json'
    $sigPath = Join-Path $dir 'feed.json.sig'
    if (-not (Test-Path -LiteralPath $sigPath)) { throw 'refusing to publish: the current feed has no feed.json.sig' }
    $prev = Get-Content -LiteralPath $feedPath -Raw | ConvertFrom-Json -AsHashtable
    $newest = [string]@($prev.releases)[-1].version
    $out = & $PluginSign check --feed $feedPath --feed-sig $sigPath --key $Public --version $newest --json 2>&1 | ForEach-Object { "$_" }
    $problem = Get-PreviousFeedProblem -ExitCode $LASTEXITCODE -Output ($out -join ' ')
    if ($problem) {
        throw "refusing to publish: $problem. If an earlier publish stopped during the feed upload, finish it with the gh command that run printed; otherwise treat the feed release as tampered with."
    }
    $sha = (Get-FileHash -LiteralPath $feedPath -Algorithm SHA256).Hash.ToLowerInvariant()
    $problem = Get-ReplayProblem -Sequence ([int64]$prev.sequence) -Sha256 $sha -Recorded $script:Recorded
    if ($problem) { throw "refusing to publish: $problem" }
    if ($null -eq $script:Recorded) { Write-Warning "no publish record at $StateFile yet: trusting the feed on the release (sequence $($prev.sequence)) on first use" }
    Write-Host "current feed verified: sequence $($prev.sequence)"
    $prev
}

function Publish-VersionRelease {
    param([string]$ReleaseTag, [string]$Package)
    if ($LocalDir) {
        New-Item -ItemType Directory -Path (Join-Path $LocalDir 'published') -Force | Out-Null
        Copy-Item -LiteralPath $Package -Destination (Join-Path $LocalDir 'published') -Force
        return
    }
    Invoke-Gh @('release', 'upload', $ReleaseTag, $Package, '-R', $Repo, '--clobber') | Out-Null
    Invoke-Gh @('release', 'edit', $ReleaseTag, '-R', $Repo, '--draft=false', '--latest=false') | Out-Null
}

function Publish-Feed {
    # The two uploads are not atomic: a client fetching between them sees a
    # signature mismatch, rejects that feed and keeps its version (safe).
    # feed.json goes first: if its upload fails after --clobber deleted the old
    # one, the old .sig stays, and that leftover asset makes a rerun refuse
    # -FirstFeed instead of restarting the feed.
    param([string]$FeedPath, [string]$SigPath, [bool]$FirstTime)
    if ($LocalDir) {
        $d = Join-Path $LocalDir 'feed'
        New-Item -ItemType Directory -Path $d -Force | Out-Null
        Copy-Item -LiteralPath $FeedPath -Destination $d -Force
        Copy-Item -LiteralPath $SigPath -Destination $d -Force
        return
    }
    if ($FirstTime) {
        Invoke-Gh @('release', 'create', $FeedTag, '-R', $Repo, '--latest=false',
            '--title', 'Endpoint health feed', '--notes', 'Signed update feed. Replaced on every publish; do not edit by hand.') | Out-Null
    }
    try {
        Invoke-Gh @('release', 'upload', $FeedTag, $FeedPath, '-R', $Repo, '--clobber') | Out-Null
        Invoke-Gh @('release', 'upload', $FeedTag, $SigPath, '-R', $Repo, '--clobber') | Out-Null
    }
    catch {
        throw "feed upload failed: $($_.Exception.Message)`nThe signed, checked feed is kept. Finish by hand:`n  gh release upload $FeedTag `"$FeedPath`" `"$SigPath`" -R $Repo --clobber"
    }
}

function Save-PublishState {
    # Records a feed for Get-ReplayProblem. -Pending (before the upload) keeps
    # the last published entry and adds this one as pending, so a feed whose
    # upload failed and was finished by hand is still recognised.
    param([string]$FeedPath, [int64]$Sequence, [switch]$Pending)
    $sha = (Get-FileHash -LiteralPath $FeedPath -Algorithm SHA256).Hash.ToLowerInvariant()
    $entry = [ordered]@{ sequence = $Sequence; sha256 = $sha }
    $state = [ordered]@{ plugin = $PluginId }
    if ($Pending) {
        if ($null -ne $script:Recorded) { $state.sequence = [int64]$script:Recorded.sequence; $state.sha256 = [string]$script:Recorded.sha256 }
        $state.pending = $entry
    }
    else { $state.sequence = $Sequence; $state.sha256 = $sha }
    New-Item -ItemType Directory -Path (Split-Path -Parent $StateFile) -Force | Out-Null
    Write-Utf8 $StateFile ($state | ConvertTo-Json -Compress)
}

function Test-OtherVersionPublished {
    # $true when a published (non-draft) endpoint-health-v* release other than
    # $ExceptTag exists: then the feed cannot be new.
    param([string]$ExceptTag)
    if ($LocalDir) {
        $d = Join-Path $LocalDir 'published'
        if (-not (Test-Path -LiteralPath $d)) { return $false }
        $mine = if ($ExceptTag -match '^endpoint-health-v(.+)$') { Get-PackageAssetName $Matches[1] } else { '' }
        return @(Get-ChildItem -LiteralPath $d -File | Where-Object { (Test-IsPackageAssetName $_.Name) -and $_.Name -ne $mine }).Count -gt 0
    }
    $json = Invoke-Gh @('release', 'list', '-R', $Repo, '--limit', '1000', '--json', 'tagName,isDraft')
    @($json | ConvertFrom-Json | Where-Object { -not $_.isDraft -and $_.tagName -like 'endpoint-health-v*' -and $_.tagName -ne $ExceptTag }).Count -gt 0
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
$prevPublic = if ($PreviousPublic) { $PreviousPublic } else { $pub.Public }
if (-not $StateFile) {
    $StateFile = if ($LocalDir) { Join-Path $LocalDir 'publish-state.json' }
    else { Join-Path $env:LOCALAPPDATA "MeshDesk\plugin-publish\$PluginId.json" }
}
$script:Recorded = $null
if (Test-Path -LiteralPath $StateFile) {
    $script:Recorded = Get-Content -LiteralPath $StateFile -Raw | ConvertFrom-Json -AsHashtable
    if ($script:Recorded.plugin -ne $PluginId) { throw "$StateFile is for $($script:Recorded.plugin), not $PluginId" }
}

if ($ResignOnly) {
    $prev = Get-PreviousFeed $work $prevPublic
    $feed = New-ResignedFeed -Previous $prev -Plugin $PluginId
    # `plugin-sign check --version` names a release that must be in the feed: use the newest.
    $newest = @($feed.releases)[-1].version
    $files = Sign-AndCheckFeed -Work $work -Feed $feed -Version $newest -Public $pub.Public
    Save-PublishState -FeedPath $files.Feed -Sequence $feed.sequence -Pending
    Publish-Feed -FeedPath $files.Feed -SigPath $files.Sig -FirstTime $false
    Save-PublishState -FeedPath $files.Feed -Sequence $feed.sequence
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
$pkgName = Get-PackageAssetName $ver
$pkgFile = Join-Path $work $pkgName
$pkgJson = Invoke-Tool $PluginSign @('package', '--key', $Key, '--dir', (Join-Path $Root 'package'), '--out', $pkgFile) | ConvertFrom-Json
$pkgCheck = Invoke-Tool $PluginSign @('check', '--package', $pkgFile, '--key', $pub.Public, '--json')
Write-Host "3. package $($pkgJson.size) bytes, check: $pkgCheck"

# 4. the exe's size and hash
$exeJson = Invoke-Tool $PluginSign @('artifact', $exe) | ConvertFrom-Json
Write-Host "4. exe $($exeJson.size) bytes"

# 5-7. feed, sign, check
$base = "https://github.com/$Repo/releases/download/$Tag"
$prev = Get-PreviousFeed $work $prevPublic
$feed = New-Feed -Previous $prev -Plugin $PluginId -Version $ver -MinMeshDesk $MinMeshDesk `
    -Changes @("Endpoint health $ver") `
    -Package @{ url = "$base/$pkgName"; size = $pkgJson.size; sha256 = $pkgJson.sha256 } `
    -Helper @{ url = "$base/$ExeName"; size = $exeJson.size; sha256 = $exeJson.sha256 } `
    -Pins $pins
$files = Sign-AndCheckFeed -Work $work -Feed $feed -Version $ver -Public $pub.Public
Write-Host "5-7. feed sequence $($feed.sequence) signed and checked"

# 8. publish: version release first, then the feed
Publish-VersionRelease -ReleaseTag $Tag -Package $pkgFile
Save-PublishState -FeedPath $files.Feed -Sequence $feed.sequence -Pending
Publish-Feed -FeedPath $files.Feed -SigPath $files.Sig -FirstTime (-not $script:FeedReleaseExists)
Save-PublishState -FeedPath $files.Feed -Sequence $feed.sequence
Write-Host "8. published $Tag and feed sequence $($feed.sequence)"
Remove-Item -Recurse -Force $work
