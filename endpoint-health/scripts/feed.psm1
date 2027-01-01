# Feed building for the Endpoint health publisher. Pure functions: no network,
# no files except Read-Pins. Field set and limits follow docs/plugins/UPDATES.md
# (MeshDesk v0.1.121); `plugin-sign check` re-validates the result.

$script:MaxReleases = 32
$script:ExpiryDays = 30
# No release works before this MeshDesk: the endpoint picker (MeshDesk #254)
# first shipped in v0.1.126. Every release's min_meshdesk is raised to it.
$script:MeshDeskFloor = '0.1.126'

function Get-FlooredMinimum {
    # The higher of $Requested and the floor, compared as semantic versions
    # (a pre-release sorts before its release: 0.1.126-rc.1 < 0.1.126).
    param([string]$Requested)
    $semver = '^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)(-[0-9A-Za-z.-]+)?(\+[0-9A-Za-z.-]+)?$'
    if ($Requested -cnotmatch $semver) { throw "min_meshdesk '$Requested' is not a MeshDesk version" }
    $core = [version]::new([int]$Matches[1], [int]$Matches[2], [int]$Matches[3])
    $pre = [bool]$Matches[4]
    $floor = [version]$script:MeshDeskFloor
    if ($core -lt $floor -or ($core -eq $floor -and $pre)) { return $script:MeshDeskFloor }
    $Requested
}

function Get-PackageAssetName {
    # The package's file name on a version release. MeshDesk's "Choose package..."
    # picker filters on .meshdesk-plugin; update installs ignore the URL's suffix.
    # Releases up to 1.0.0 were uploaded as .zip and keep those URLs in the feed.
    param([Parameter(Mandatory)][string]$Version)
    "endpoint-health-$Version.meshdesk-plugin"
}

function Test-IsPackageAssetName {
    # $true for a published package file name, either suffix.
    param([string]$Name)
    $Name -cmatch '^endpoint-health-\d+\.\d+\.\d+(-[0-9A-Za-z.-]+)?\.(zip|meshdesk-plugin)$'
}

function Read-Pins {
    # signing/pins.txt: one 64-hex SHA-256 per line; '#' lines and blanks ignored.
    param([Parameter(Mandatory)][string]$Path)
    $pins = @(Get-Content -LiteralPath $Path | ForEach-Object { $_.Trim() } |
        Where-Object { $_ -ne '' -and -not $_.StartsWith('#') })
    if ($pins.Count -eq 0) { throw "no pins in $Path" }
    foreach ($p in $pins) {
        if ($p -cnotmatch '^[0-9a-f]{64}$') { throw "bad pin in ${Path}: $p" }
    }
    , $pins
}

function Format-Expiry {
    param([datetime]$Now)
    $Now.ToUniversalTime().AddDays($script:ExpiryDays).ToString("yyyy-MM-dd'T'HH:mm:ss'Z'")
}

function ConvertTo-OrderedRelease {
    # Rebuilds a release from a previous feed in the canonical field order, so
    # output is deterministic and unknown fields cannot slip through.
    param($R)
    $out = [ordered]@{
        version = [string]$R.version
        min_meshdesk = [string]$R.min_meshdesk
        changes = [string[]]@($R.changes)
        package = [ordered]@{
            url = [string]$R.package.url
            size = [int64]$R.package.size
            sha256 = [string]$R.package.sha256
        }
    }
    if ($null -ne $R.helper) {
        $out.helper = [ordered]@{
            platform = [string]$R.helper.platform
            version = [string]$R.helper.version
            url = [string]$R.helper.url
            size = [int64]$R.helper.size
            sha256 = [string]$R.helper.sha256
            signer_spki_sha256 = [string[]]@($R.helper.signer_spki_sha256)
        }
    }
    $out
}

function New-FeedObject {
    param($Previous, [string]$Plugin, [object[]]$Releases, [datetime]$Now)
    $seq = if ($null -eq $Previous) { 1 } else { [int64]$Previous.sequence + 1 }
    $feed = [ordered]@{
        feed_schema = 1
        plugin = $Plugin
        sequence = $seq
        expires = (Format-Expiry $Now)
    }
    if ($null -ne $Previous -and $null -ne $Previous.rotation) {
        $feed.rotation = [ordered]@{ url = [string]$Previous.rotation.url; sha256 = [string]$Previous.rotation.sha256 }
    }
    foreach ($r in $Releases) { $r.min_meshdesk = Get-FlooredMinimum $r.min_meshdesk }
    $feed.releases = @($Releases)
    $feed
}

function New-Feed {
    param(
        $Previous,
        [Parameter(Mandatory)][string]$Plugin,
        [Parameter(Mandatory)][string]$Version,
        [Parameter(Mandatory)][string]$MinMeshDesk,
        [Parameter(Mandatory)][string[]]$Changes,
        [Parameter(Mandatory)]$Package,   # url, size, sha256
        [Parameter(Mandatory)]$Helper,    # url, size, sha256
        [Parameter(Mandatory)][string[]]$Pins,
        [datetime]$Now = [datetime]::UtcNow
    )
    if ($null -ne $Previous -and $Previous.plugin -ne $Plugin) {
        throw "previous feed is for $($Previous.plugin), not $Plugin"
    }
    $old = @()
    if ($null -ne $Previous) { $old = @($Previous.releases | ForEach-Object { ConvertTo-OrderedRelease $_ }) }
    if ($old | Where-Object { $_.version -eq $Version }) { throw "version $Version is already in the feed" }
    $new = [ordered]@{
        version = $Version
        min_meshdesk = $MinMeshDesk
        changes = [string[]]$Changes
        package = [ordered]@{ url = $Package.url; size = [int64]$Package.size; sha256 = $Package.sha256 }
        helper = [ordered]@{
            platform = 'windows-x86_64'
            version = $Version
            url = $Helper.url
            size = [int64]$Helper.size
            sha256 = $Helper.sha256
            signer_spki_sha256 = [string[]]$Pins
        }
    }
    $all = @($old) + @($new)
    if ($all.Count -gt $script:MaxReleases) { $all = $all[($all.Count - $script:MaxReleases)..($all.Count - 1)] }
    New-FeedObject -Previous $Previous -Plugin $Plugin -Releases $all -Now $Now
}

function New-ResignedFeed {
    # Same releases, sequence + 1, fresh expiry: the 30-day re-sign duty.
    param([Parameter(Mandatory)]$Previous, [Parameter(Mandatory)][string]$Plugin, [datetime]$Now = [datetime]::UtcNow)
    if ($Previous.plugin -ne $Plugin) { throw "previous feed is for $($Previous.plugin), not $Plugin" }
    $rel = @($Previous.releases | ForEach-Object { ConvertTo-OrderedRelease $_ })
    New-FeedObject -Previous $Previous -Plugin ([string]$Previous.plugin) -Releases $rel -Now $Now
}

function ConvertTo-FeedJson {
    param([Parameter(Mandatory, ValueFromPipeline)]$Feed)
    process { $Feed | ConvertTo-Json -Depth 10 -Compress }
}

function Get-SourceProblem {
    # Why the working tree is not exactly the tagged commit, or $null when it is.
    # The package is built from the tree, so it must equal what CI built.
    param([string]$Tag, [string]$Head, [string]$TagCommit, [string[]]$Porcelain)
    if (-not $TagCommit) { return "tag $Tag does not exist in this clone (git fetch --tags)" }
    if ($Head -ne $TagCommit) { return "HEAD ($Head) is not the commit of $Tag ($TagCommit): check out the tag first" }
    $dirty = @($Porcelain | Where-Object { $_ })
    if ($dirty.Count -gt 0) { return "endpoint-health/ has uncommitted changes: $($dirty -join '; ')" }
    $null
}

function Test-HasFeedAsset {
    # $true when the asset names (from `gh release view --json assets`) include feed.json.
    param([string[]]$AssetNames)
    @($AssetNames) -contains 'feed.json'
}

function Get-PreviousFeedProblem {
    # Judges `plugin-sign check --feed` on the feed being built on. $null when
    # it verifies, or verifies and has only expired (the signature is checked
    # before expiry, so a lone 'stale' reason means a good signature).
    param([int]$ExitCode, [string]$Output)
    if ($ExitCode -eq 0) { return $null }
    if ($ExitCode -eq 2) {
        try { $r = $Output | ConvertFrom-Json } catch { $r = $null }
        $codes = @($r.reasons | ForEach-Object { $_.code })
        if ($codes.Count -eq 1 -and $codes[0] -eq 'stale') { return $null }
    }
    "the current feed does not verify with the publisher key (exit $ExitCode): $Output"
}

function Get-FeedStartProblem {
    # Starting from an empty feed resets the sequence and drops every earlier
    # release, so it happens only on request, only on a feed release with no
    # assets at all, and only on a machine that has never published this feed.
    # (`gh release upload --clobber` deletes before it uploads, so a failed
    # upload can leave a release with feed.json.sig but no feed.json.)
    param([bool]$HasFeed, [bool]$HasAssets, [bool]$Recorded, [bool]$OtherReleases, [bool]$FirstFeed)
    if ($HasFeed) {
        if ($FirstFeed) { return '-FirstFeed given, but the feed release already has feed.json' }
        return $null
    }
    if ($HasAssets) {
        return 'the feed release has no feed.json but has other assets: an earlier publish stopped during the feed upload. Finish it with the gh release upload command that run printed (its work folder keeps the signed feed.json and feed.json.sig). -FirstFeed is refused here.'
    }
    if ($Recorded) {
        return 'this machine has already published this feed, but the release has no feed.json: restore the last published feed.json and feed.json.sig. -FirstFeed is refused here.'
    }
    if ($OtherReleases) {
        return 'the feed release has no feed.json, but other versions are already published: the feed has been emptied. Restore the last published feed.json and feed.json.sig. -FirstFeed is refused here.'
    }
    if (-not $FirstFeed) { return 'there is no feed yet. If this is the very first publish, rerun with -FirstFeed.' }
    $null
}

function Get-ReplayProblem {
    # Compares the feed on the release with the last one this machine
    # published (sequence and SHA-256 of feed.json), or with the pending one
    # of a run whose upload failed and was finished by hand. $null when it
    # matches either, or nothing is recorded yet. A valid signature alone does
    # not prove the feed is current: every feed the key ever signed verifies.
    param([int64]$Sequence, [string]$Sha256, $Recorded)
    if ($null -eq $Recorded) { return $null }
    $p = $Recorded.pending
    if ($null -ne $p -and $Sequence -eq [int64]$p.sequence -and $Sha256 -eq [string]$p.sha256) { return $null }
    $rs = [int64]$Recorded.sequence
    if ($Sequence -lt $rs) { return "the feed on the release (sequence $Sequence) is older than the last one this machine published (sequence $rs)" }
    if ($Sequence -gt $rs) { return "the feed on the release (sequence $Sequence) is newer than the last one this machine published (sequence $rs). If you published from another machine, delete this machine's publish state file and rerun." }
    if ($Sha256 -ne [string]$Recorded.sha256) { return "the feed on the release has the recorded sequence $rs but its content differs from what this machine published" }
    $null
}

Export-ModuleMember -Function Get-PackageAssetName, Test-IsPackageAssetName, Read-Pins, New-Feed, New-ResignedFeed, ConvertTo-FeedJson, Get-SourceProblem, Test-HasFeedAsset, Get-PreviousFeedProblem, Get-FeedStartProblem, Get-ReplayProblem
