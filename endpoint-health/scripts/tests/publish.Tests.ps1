# Pester 3.4 compatible. Run from endpoint-health/:
#   pwsh -NoProfile -c "Import-Module Pester -RequiredVersion 3.4.0; Invoke-Pester scripts/tests"
$here = Split-Path -Parent $MyInvocation.MyCommand.Path
Import-Module (Join-Path $here '..\feed.psm1') -Force

$pin = ('ab' * 32)
$now = [datetime]::new(2027, 1, 10, 12, 0, 0, [DateTimeKind]::Utc)
$pkg = @{ url = 'https://example.test/p.zip'; size = 100; sha256 = ('11' * 32) }
$helper = @{ url = 'https://example.test/h.exe'; size = 200; sha256 = ('22' * 32) }

function Release($v) {
    [ordered]@{
        version = $v; min_meshdesk = '0.1.121'; changes = @("c $v")
        package = [ordered]@{ url = "u$v"; size = 1; sha256 = ('33' * 32) }
        helper = [ordered]@{ platform = 'windows-x86_64'; version = $v; url = "h$v"; size = 2
            sha256 = ('44' * 32); signer_spki_sha256 = @($pin) }
    }
}

# Pester 3.4's `Should Throw` never fires on PowerShell 7.6, so catch by hand.
function Get-Thrown([scriptblock]$Block) {
    try { & $Block | Out-Null; return $null } catch { return $_.Exception.Message }
}

function Make($previous, $version = '1.2.0') {
    New-Feed -Previous $previous -Plugin 'com.meshdesk.endpoint-health' -Version $version `
        -MinMeshDesk '0.1.121' -Changes @('Fixes a thing') -Package $pkg -Helper $helper `
        -Pins @($pin) -Now $now
}

Describe 'New-Feed' {
    It 'starts at sequence 1 without a previous feed' {
        (Make $null).sequence | Should Be 1
    }
    It 'adds one to the previous sequence' {
        $prev = @{ feed_schema = 1; plugin = 'com.meshdesk.endpoint-health'; sequence = 7; expires = '2027-01-01T00:00:00Z'; releases = @(Release '1.0.0') }
        (Make $prev).sequence | Should Be 8
    }
    It 'expires within 30 days, in UTC second format' {
        $f = Make $null
        $f.expires | Should Match '^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\dZ$'
        $exp = [datetime]::ParseExact($f.expires, "yyyy-MM-dd'T'HH:mm:ss'Z'", $null,
            [System.Globalization.DateTimeStyles]::AssumeUniversal -bor [System.Globalization.DateTimeStyles]::AdjustToUniversal)
        ($exp -gt $now) | Should Be $true
        ($exp -le $now.AddDays(30)) | Should Be $true
    }
    It 'trims 33 releases to 32, dropping the oldest' {
        $old = 1..32 | ForEach-Object { Release "1.0.$_" }
        $prev = @{ feed_schema = 1; plugin = 'com.meshdesk.endpoint-health'; sequence = 1; expires = '2027-01-01T00:00:00Z'; releases = @($old) }
        $f = Make $prev '1.1.0'
        @($f.releases).Count | Should Be 32
        $f.releases[0].version | Should Be '1.0.2'
        $f.releases[31].version | Should Be '1.1.0'
    }
    It 'copies the helper pins and sets the platform' {
        $r = (Make $null).releases[0]
        $r.helper.platform | Should Be 'windows-x86_64'
        @($r.helper.signer_spki_sha256).Count | Should Be 1
        $r.helper.signer_spki_sha256[0] | Should Be $pin
        $r.helper.version | Should Be '1.2.0'
    }
    It 'refuses a version that is already in the feed' {
        $dup = @{ feed_schema = 1; plugin = 'com.meshdesk.endpoint-health'; sequence = 1; expires = '2027-01-01T00:00:00Z'; releases = @(Release '1.2.0') }
        (Get-Thrown { Make $dup }) | Should Match 'already in the feed'
    }
    It 'serialises exactly the UPDATES.md field set' {
        $j = (Make $null) | ConvertTo-FeedJson | ConvertFrom-Json
        (($j.PSObject.Properties.Name) -join ',') | Should Be 'feed_schema,plugin,sequence,expires,releases'
        $r = $j.releases[0]
        (($r.PSObject.Properties.Name) -join ',') | Should Be 'version,min_meshdesk,changes,package,helper'
        (($r.package.PSObject.Properties.Name) -join ',') | Should Be 'url,size,sha256'
        (($r.helper.PSObject.Properties.Name) -join ',') | Should Be 'platform,version,url,size,sha256,signer_spki_sha256'
        $j.feed_schema | Should Be 1
    }
    It 'keeps single-element arrays as arrays in the JSON' {
        $text = (Make $null) | ConvertTo-FeedJson
        $text | Should Match '"changes":\["Fixes a thing"\]'
        $text | Should Match '"signer_spki_sha256":\["ab'
    }
}

Describe 'New-ResignedFeed' {
    It 'bumps the sequence and expiry and keeps the releases' {
        $prev = @{ feed_schema = 1; plugin = 'com.meshdesk.endpoint-health'; sequence = 4; expires = '2027-01-01T00:00:00Z'; releases = @(Release '1.0.0') }
        $f = New-ResignedFeed -Previous $prev -Plugin 'com.meshdesk.endpoint-health' -Now $now
        $f.sequence | Should Be 5
        $f.expires | Should Be '2027-02-09T12:00:00Z'
        @($f.releases).Count | Should Be 1
        $f.releases[0].version | Should Be '1.0.0'
    }
}

Describe 'New-ResignedFeed plugin check' {
    It 'refuses a feed for another plugin' {
        $prev = @{ feed_schema = 1; plugin = 'com.example.other'; sequence = 4; expires = '2027-01-01T00:00:00Z'; releases = @(Release '1.0.0') }
        (Get-Thrown { New-ResignedFeed -Previous $prev -Plugin 'com.meshdesk.endpoint-health' -Now $now }) | Should Match 'com.example.other'
    }
}

Describe 'Read-Pins' {
    It 'skips comments and blank lines, and rejects a bad pin' {
        $script:pinFile = Join-Path $env:TEMP ("pins-" + [guid]::NewGuid() + ".txt")
        Set-Content -Path $script:pinFile -Value @('# c', '', $pin)
        (@(Read-Pins $script:pinFile))[0] | Should Be $pin
        Set-Content -Path $script:pinFile -Value @('nothex')
        (Get-Thrown { Read-Pins $script:pinFile }) | Should Match 'bad pin'
        Remove-Item $script:pinFile
    }
}

Describe 'Get-SourceProblem' {
    $c1 = 'a' * 40; $c2 = 'b' * 40
    It 'accepts HEAD at the tag with a clean tree' {
        (Get-SourceProblem -Tag 't' -Head $c1 -TagCommit $c1 -Porcelain @()) | Should Be $null
        (Get-SourceProblem -Tag 't' -Head $c1 -TagCommit $c1 -Porcelain @('', $null)) | Should Be $null
    }
    It 'refuses a missing tag' {
        (Get-SourceProblem -Tag 't' -Head $c1 -TagCommit '' -Porcelain @()) | Should Match 'does not exist'
    }
    It 'refuses HEAD away from the tag' {
        (Get-SourceProblem -Tag 't' -Head $c1 -TagCommit $c2 -Porcelain @()) | Should Match 'not the commit of t'
    }
    It 'refuses uncommitted changes' {
        (Get-SourceProblem -Tag 't' -Head $c1 -TagCommit $c1 -Porcelain @(' M helper/src/main.rs')) | Should Match 'uncommitted changes:  M helper'
    }
}

Describe 'MeshDesk floor' {
    It 'raises every release below 0.1.126 to 0.1.126 when re-signing' {
        $prev = @{ feed_schema = 1; plugin = 'com.meshdesk.endpoint-health'; sequence = 1; expires = '2027-01-01T00:00:00Z'; releases = @(Release '1.0.0') }
        (New-ResignedFeed -Previous $prev -Plugin 'com.meshdesk.endpoint-health' -Now $now).releases[0].min_meshdesk | Should Be '0.1.126'
    }
    It 'raises old and new releases below the floor when publishing' {
        $prev = @{ feed_schema = 1; plugin = 'com.meshdesk.endpoint-health'; sequence = 1; expires = '2027-01-01T00:00:00Z'; releases = @(Release '1.0.0') }
        $f = Make $prev
        $f.releases[0].min_meshdesk | Should Be '0.1.126'
        $f.releases[1].min_meshdesk | Should Be '0.1.126'
    }
    It 'keeps a higher minimum and compares numerically' {
        $r = Release '1.0.0'; $r.min_meshdesk = '0.1.1000'
        $prev = @{ feed_schema = 1; plugin = 'com.meshdesk.endpoint-health'; sequence = 1; expires = '2027-01-01T00:00:00Z'; releases = @($r) }
        (New-ResignedFeed -Previous $prev -Plugin 'com.meshdesk.endpoint-health' -Now $now).releases[0].min_meshdesk | Should Be '0.1.1000'
    }
    It 'treats a pre-release of the floor as below it and keeps a later pre-release' {
        $a = Release '1.0.0'; $a.min_meshdesk = '0.1.126-rc.1'
        $b = Release '1.1.0'; $b.min_meshdesk = '0.1.130-rc.1'
        $prev = @{ feed_schema = 1; plugin = 'com.meshdesk.endpoint-health'; sequence = 1; expires = '2027-01-01T00:00:00Z'; releases = @($a, $b) }
        $f = New-ResignedFeed -Previous $prev -Plugin 'com.meshdesk.endpoint-health' -Now $now
        $f.releases[0].min_meshdesk | Should Be '0.1.126'
        $f.releases[1].min_meshdesk | Should Be '0.1.130-rc.1'
    }
    It 'refuses a minimum that is not a version' {
        $r = Release '1.0.0'; $r.min_meshdesk = 'soon'
        $prev = @{ feed_schema = 1; plugin = 'com.meshdesk.endpoint-health'; sequence = 1; expires = '2027-01-01T00:00:00Z'; releases = @($r) }
        (Get-Thrown { New-ResignedFeed -Previous $prev -Plugin 'com.meshdesk.endpoint-health' -Now $now }) | Should Match 'not a MeshDesk version'
        $r.min_meshdesk = '0.2'
        (Get-Thrown { New-ResignedFeed -Previous $prev -Plugin 'com.meshdesk.endpoint-health' -Now $now }) | Should Match 'not a MeshDesk version'
    }
}

Describe 'Get-PreviousFeedProblem' {
    It 'accepts a feed that checks' {
        (Get-PreviousFeedProblem -ExitCode 0 -Output '{"ok":true}') | Should Be $null
    }
    It 'accepts a validly signed feed that has only expired' {
        $stale = '{"check_schema":1,"ok":false,"reasons":[{"code":"stale","path":"/expires","detail":"the feed has expired"}]}'
        (Get-PreviousFeedProblem -ExitCode 2 -Output $stale) | Should Be $null
    }
    It 'refuses a bad signature' {
        $bad = '{"check_schema":1,"ok":false,"reasons":[{"code":"bad-signature","path":"feed.json.sig","detail":"the feed signature does not verify"}]}'
        (Get-PreviousFeedProblem -ExitCode 2 -Output $bad) | Should Match 'bad-signature'
    }
    It 'refuses stale with another reason, and missing or empty reasons' {
        $two = '{"ok":false,"reasons":[{"code":"stale"},{"code":"bad-signature"}]}'
        (Get-PreviousFeedProblem -ExitCode 2 -Output $two) | Should Not Be $null
        (Get-PreviousFeedProblem -ExitCode 2 -Output '{"ok":false}') | Should Not Be $null
        (Get-PreviousFeedProblem -ExitCode 2 -Output '{"ok":false,"reasons":[]}') | Should Not Be $null
    }
    It 'refuses a tool failure and unreadable output' {
        (Get-PreviousFeedProblem -ExitCode 1 -Output 'cannot read feed') | Should Match 'cannot read feed'
        (Get-PreviousFeedProblem -ExitCode 2 -Output 'not json') | Should Match 'not json'
    }
}

Describe 'Get-FeedStartProblem' {
    It 'needs -FirstFeed to start a feed on an empty release' {
        (Get-FeedStartProblem -HasFeed $false -HasAssets $false -Recorded $false -OtherReleases $false -FirstFeed $false) | Should Match '-FirstFeed'
        (Get-FeedStartProblem -HasFeed $false -HasAssets $false -Recorded $false -OtherReleases $false -FirstFeed $true) | Should Be $null
    }
    It 'refuses -FirstFeed when a feed exists' {
        (Get-FeedStartProblem -HasFeed $true -HasAssets $true -Recorded $false -OtherReleases $false -FirstFeed $true) | Should Match 'already has feed.json'
        (Get-FeedStartProblem -HasFeed $true -HasAssets $true -Recorded $false -OtherReleases $false -FirstFeed $false) | Should Be $null
    }
    It 'refuses to restart a feed whose upload failed, even with -FirstFeed' {
        $m = Get-FeedStartProblem -HasFeed $false -HasAssets $true -Recorded $false -OtherReleases $false -FirstFeed $true
        $m | Should Match 'upload'
        $m | Should Not Match 'rerun with -FirstFeed'
        (Get-FeedStartProblem -HasFeed $false -HasAssets $true -Recorded $false -OtherReleases $false -FirstFeed $false) | Should Not Match 'rerun with -FirstFeed'
    }
    It 'refuses -FirstFeed when another version release is already published' {
        (Get-FeedStartProblem -HasFeed $false -HasAssets $false -Recorded $false -OtherReleases $true -FirstFeed $true) | Should Match 'already published'
    }
    It 'refuses -FirstFeed once this machine has published a feed' {
        (Get-FeedStartProblem -HasFeed $false -HasAssets $false -Recorded $true -OtherReleases $false -FirstFeed $true) | Should Match 'published'
    }
}

Describe 'Get-ReplayProblem' {
    $h1 = '11' * 32; $h2 = '22' * 32
    It 'accepts any feed when nothing is recorded yet' {
        (Get-ReplayProblem -Sequence 2 -Sha256 $h1 -Recorded $null) | Should Be $null
    }
    It 'accepts the feed this machine last published' {
        (Get-ReplayProblem -Sequence 3 -Sha256 $h1 -Recorded @{ sequence = 3; sha256 = $h1 }) | Should Be $null
    }
    It 'refuses an older feed put back on the release' {
        (Get-ReplayProblem -Sequence 2 -Sha256 $h2 -Recorded @{ sequence = 3; sha256 = $h1 }) | Should Match 'older'
    }
    It 'refuses a different feed with the same sequence' {
        (Get-ReplayProblem -Sequence 3 -Sha256 $h2 -Recorded @{ sequence = 3; sha256 = $h1 }) | Should Match 'differs'
    }
    It 'accepts the pending feed of a run whose upload was finished by hand' {
        $rec = @{ sequence = 3; sha256 = $h1; pending = @{ sequence = 4; sha256 = $h2 } }
        (Get-ReplayProblem -Sequence 4 -Sha256 $h2 -Recorded $rec) | Should Be $null
        (Get-ReplayProblem -Sequence 3 -Sha256 $h1 -Recorded $rec) | Should Be $null
        (Get-ReplayProblem -Sequence 4 -Sha256 $h1 -Recorded $rec) | Should Not Be $null
    }
    It 'refuses a newer feed this machine did not publish' {
        (Get-ReplayProblem -Sequence 4 -Sha256 $h2 -Recorded @{ sequence = 3; sha256 = $h1 }) | Should Match 'newer'
    }
}

Describe 'Test-HasFeedAsset' {
    It 'treats a feed release without feed.json as having no feed' {
        (Test-HasFeedAsset @()) | Should Be $false
        (Test-HasFeedAsset @('feed.json.sig')) | Should Be $false
        (Test-HasFeedAsset @('feed.json.sig', 'feed.json')) | Should Be $true
    }
    It 'gives sequence 1 when the previous feed is empty' {
        (Make $null).sequence | Should Be 1
    }
}

Describe 'Package asset name' {
    It 'names new packages .meshdesk-plugin' {
        (Get-PackageAssetName '1.0.1') | Should Be 'endpoint-health-1.0.1.meshdesk-plugin'
    }
    It 'recognises published packages with either suffix, and nothing else' {
        (Test-IsPackageAssetName 'endpoint-health-1.0.0.zip') | Should Be $true
        (Test-IsPackageAssetName 'endpoint-health-1.0.1.meshdesk-plugin') | Should Be $true
        (Test-IsPackageAssetName 'endpoint-health-1.0.1-broken.1.meshdesk-plugin') | Should Be $true
        (Test-IsPackageAssetName 'endpoint-health.exe') | Should Be $false
        (Test-IsPackageAssetName 'feed.json') | Should Be $false
        (Test-IsPackageAssetName 'endpoint-health-1.0.1.meshdesk-plugin.sig') | Should Be $false
    }
    It 'keeps an old release''s .zip URL when a new .meshdesk-plugin release is added' {
        $old = Release '1.0.0'
        $old.package.url = 'https://github.com/chrism544/Meshdesk-Plugins/releases/download/endpoint-health-v1.0.0/endpoint-health-1.0.0.zip'
        $prev = @{ feed_schema = 1; plugin = 'com.meshdesk.endpoint-health'; sequence = 2; expires = '2027-01-01T00:00:00Z'; releases = @($old) }
        $newPkg = @{ url = 'https://example.test/' + (Get-PackageAssetName '1.0.1'); size = 100; sha256 = ('11' * 32) }
        $f = New-Feed -Previous $prev -Plugin 'com.meshdesk.endpoint-health' -Version '1.0.1' -MinMeshDesk '0.1.126' `
            -Changes @('c') -Package $newPkg -Helper $helper -Pins @($pin) -Now $now
        $f.releases[0].package.url | Should Be $old.package.url
        $f.releases[1].package.url | Should Match '/endpoint-health-1\.0\.1\.meshdesk-plugin$'
        (New-ResignedFeed -Previous $prev -Plugin 'com.meshdesk.endpoint-health' -Now $now).releases[0].package.url | Should Be $old.package.url
    }
}
