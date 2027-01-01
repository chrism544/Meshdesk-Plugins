# Pester 3.4 compatible. Run from endpoint-health/:
#   pwsh -NoProfile -c "Import-Module Pester -RequiredVersion 3.4.0; Invoke-Pester scripts/tests"
$here = Split-Path -Parent $MyInvocation.MyCommand.Path
Import-Module (Join-Path $here '..\feed-expiry.psm1') -Force

$now = [datetime]::new(2027, 1, 10, 12, 0, 0, [DateTimeKind]::Utc)

function FeedText([string]$Expires, $Sequence = 3) {
    '{"feed_schema":1,"plugin":"com.meshdesk.endpoint-health","sequence":' + $Sequence + ',"expires":"' + $Expires + '","releases":[]}'
}

Describe 'Get-FeedExpiryStatus' {
    It 'is healthy with more than 7 days left' {
        $s = Get-FeedExpiryStatus -FeedText (FeedText '2027-01-31T22:37:13Z') -Now $now
        $s.Healthy | Should Be $true
        $s.Reason | Should Be 'healthy'
        $s.Sequence | Should Be 3
        $s.Expires | Should Be '2027-01-31T22:37:13Z'
        $s.Title | Should Be $null
    }
    It 'keeps the exact expires text whatever the local time zone' {
        (Get-FeedExpiryStatus -FeedText (FeedText '2027-01-17T12:00:01Z') -Now $now).Expires | Should Be '2027-01-17T12:00:01Z'
    }
    It 'warns with fewer than 7 days left' {
        $s = Get-FeedExpiryStatus -FeedText (FeedText '2027-01-15T08:00:00Z' 9) -Now $now
        $s.Healthy | Should Be $false
        $s.Reason | Should Be 'expiring'
        $s.Title | Should Be 'endpoint-health feed expires 2027-01-15: re-sign needed'
        $s.Body | Should Match 'sequence 9'
        $s.Body | Should Match ([regex]::Escape('pwsh scripts/publish.ps1 -ResignOnly -Key <publisher.key> -PluginSign <plugin-sign.exe>'))
    }
    It 'warns at exactly 7 days and is healthy just past it' {
        (Get-FeedExpiryStatus -FeedText (FeedText '2027-01-17T12:00:00Z') -Now $now).Healthy | Should Be $false
        (Get-FeedExpiryStatus -FeedText (FeedText '2027-01-17T12:00:01Z') -Now $now).Healthy | Should Be $true
    }
    It 'reports an expired feed' {
        $s = Get-FeedExpiryStatus -FeedText (FeedText '2027-01-09T00:00:00Z') -Now $now
        $s.Healthy | Should Be $false
        $s.Reason | Should Be 'expired'
        $s.Title | Should Be 'endpoint-health feed expired 2027-01-09: re-sign needed'
        $s.Body | Should Match 'ResignOnly'
        (Get-FeedExpiryStatus -FeedText (FeedText '2027-01-10T12:00:00Z') -Now $now).Reason | Should Be 'expired'
    }
    It 'treats a failed download as unreadable' {
        $s = Get-FeedExpiryStatus -FeedText $null -FetchError '404 Not Found' -Now $now
        $s.Healthy | Should Be $false
        $s.Reason | Should Be 'unreadable'
        $s.Title | Should Match '^endpoint-health feed could not be read'
        $s.Body | Should Match '404 Not Found'
        $s.Body | Should Match 'ResignOnly'
    }
    It 'treats garbage and wrong shapes as unreadable' {
        foreach ($t in @('', '   ', 'not json', '{"expires":', '[1,2]', '"text"', 'null',
                '{"sequence":3}',
                '{"sequence":3,"expires":12}',
                '{"sequence":3,"expires":"soon"}',
                '{"sequence":3,"expires":"2027-01-31"}',
                '{"sequence":3,"expires":"2027-13-45T99:00:00Z"}',
                '{"expires":"2027-01-31T22:37:13Z"}',
                '{"sequence":"3","expires":"2027-01-31T22:37:13Z"}',
                '{"sequence":1.5,"expires":"2027-01-31T22:37:13Z"}',
                '{"sequence":0,"expires":"2027-01-31T22:37:13Z"}')) {
            $s = Get-FeedExpiryStatus -FeedText $t -Now $now
            "$t -> $($s.Reason)" | Should Be "$t -> unreadable"
        }
    }
}

Describe 'Get-FeedIssueAction' {
    $healthy = Get-FeedExpiryStatus -FeedText (FeedText '2027-01-31T22:37:13Z') -Now $now
    $expiring = Get-FeedExpiryStatus -FeedText (FeedText '2027-01-15T08:00:00Z') -Now $now
    $mine = [pscustomobject]@{ number = 12; title = 'endpoint-health feed expires 2027-01-15: re-sign needed' }
    $other = [pscustomobject]@{ number = 13; title = 'Something else with the same label' }
    It 'opens an issue when none of ours is open' {
        $a = Get-FeedIssueAction -Status $expiring -OpenIssues @()
        $a.Create | Should Be $true
        @($a.Close).Count | Should Be 0
        (Get-FeedIssueAction -Status $expiring -OpenIssues @($other)).Create | Should Be $true
    }
    It 'does not open a second issue' {
        (Get-FeedIssueAction -Status $expiring -OpenIssues @($mine, $other)).Create | Should Be $false
    }
    It 'closes only our open issues once healthy' {
        $a = Get-FeedIssueAction -Status $healthy -OpenIssues @($mine, $other)
        $a.Create | Should Be $false
        @($a.Close) -join ',' | Should Be '12'
        @((Get-FeedIssueAction -Status $healthy -OpenIssues @()).Close).Count | Should Be 0
    }
}
