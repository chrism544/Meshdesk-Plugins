# Decides whether the live Endpoint health feed needs re-signing, for the
# endpoint-health-feed-expiry workflow. Pure functions: no network, no files.

$script:WarnDays = 7
$script:TitlePrefix = 'endpoint-health feed '
$script:ResignCommand = 'pwsh scripts/publish.ps1 -ResignOnly -Key <publisher.key> -PluginSign <plugin-sign.exe>'

function Get-FeedExpiryStatus {
    # $FeedText is feed.json as downloaded, or $null when the download failed
    # ($FetchError says why). Returns Healthy, Reason (healthy, expiring,
    # expired, unreadable), Expires, Sequence, DaysLeft, Title and Body.
    param(
        [AllowNull()][AllowEmptyString()][string]$FeedText,
        [string]$FetchError,
        [datetime]$Now = [datetime]::UtcNow,
        [int]$WarnDays = $script:WarnDays
    )
    $now = $Now.ToUniversalTime()
    $expires = $null
    $sequence = $null
    $problem = $null
    if ([string]::IsNullOrWhiteSpace($FeedText)) {
        $problem = if ($FetchError) { "the feed could not be downloaded: $($FetchError.Trim().TrimEnd('.'))" } else { 'the feed is empty' }
    }
    else {
        # System.Text.Json, not ConvertFrom-Json: that turns date-like strings
        # into local [datetime] values, which would hide the exact text.
        $doc = $null
        try { $doc = [System.Text.Json.JsonDocument]::Parse($FeedText) } catch { $doc = $null }
        try {
            $root = if ($doc) { $doc.RootElement } else { $null }
            $el = [System.Text.Json.JsonElement]::new()
            $seqValue = [long]0
            if ($null -eq $root -or $root.ValueKind -ne [System.Text.Json.JsonValueKind]::Object) {
                $problem = 'the feed is not a JSON object'
            }
            elseif (-not $root.TryGetProperty('expires', [ref]$el) -or $el.ValueKind -ne [System.Text.Json.JsonValueKind]::String -or
                $el.GetString() -cnotmatch '^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\dZ$') {
                $problem = 'the feed has no valid expires'
            }
            else {
                $expText = $el.GetString()
                if (-not $root.TryGetProperty('sequence', [ref]$el) -or $el.ValueKind -ne [System.Text.Json.JsonValueKind]::Number -or
                    -not $el.TryGetInt64([ref]$seqValue) -or $seqValue -lt 1) {
                    $problem = 'the feed has no valid sequence'
                }
                else {
                    $styles = [System.Globalization.DateTimeStyles]::AssumeUniversal -bor [System.Globalization.DateTimeStyles]::AdjustToUniversal
                    $parsed = [datetime]::MinValue
                    if ([datetime]::TryParseExact($expText, "yyyy-MM-dd'T'HH:mm:ss'Z'", [cultureinfo]::InvariantCulture, $styles, [ref]$parsed)) {
                        $expires = $parsed
                        $sequence = $seqValue
                    }
                    else { $problem = "the feed's expires '$expText' is not a date" }
                }
            }
        }
        finally { if ($doc) { $doc.Dispose() } }
    }

    $resign = @(
        'Re-sign the feed on the owner''s machine, from `endpoint-health/` with the offline publisher key (see `endpoint-health/signing/README.md`, "30-day re-sign duty"):'
        ''
        '    ' + $script:ResignCommand
        ''
        'This issue closes itself once the live feed has more than ' + $WarnDays + ' days left.'
    ) -join "`n"

    if ($problem) {
        $body = "The daily feed check could not read the live feed: $problem.`n`nCheck the ``endpoint-health-feed`` release. If the feed is intact but old, re-sign it.`n`n$resign"
        return [pscustomobject]@{
            Healthy = $false; Reason = 'unreadable'; Expires = $null; Sequence = $null; DaysLeft = $null
            Title = $script:TitlePrefix + 'could not be read: check and re-sign needed'; Body = $body
        }
    }

    $left = ($expires - $now).TotalDays
    $stamp = $expires.ToString("yyyy-MM-dd'T'HH:mm:ss'Z'")
    $date = $expires.ToString('yyyy-MM-dd')
    if ($left -gt $WarnDays) {
        return [pscustomobject]@{
            Healthy = $true; Reason = 'healthy'; Expires = $stamp; Sequence = $sequence; DaysLeft = [math]::Round($left, 1)
            Title = $null; Body = "The live feed (sequence $sequence) expires $stamp, in $([math]::Round($left, 1)) days."
        }
    }
    if ($left -le 0) {
        $reason = 'expired'
        $title = $script:TitlePrefix + "expired $($date): re-sign needed"
        $what = "The live feed (sequence $sequence) expired at $stamp. Every MeshDesk that uses it now shows ""feed stale"" and takes no updates."
    }
    else {
        $reason = 'expiring'
        $title = $script:TitlePrefix + "expires $($date): re-sign needed"
        $what = "The live feed (sequence $sequence) expires at $stamp, in $([math]::Round($left, 1)) days. After that every MeshDesk that uses it shows ""feed stale""."
    }
    [pscustomobject]@{
        Healthy = $false; Reason = $reason; Expires = $stamp; Sequence = $sequence; DaysLeft = [math]::Round($left, 1)
        Title = $title; Body = "$what`n`n$resign"
    }
}

function Get-FeedIssueAction {
    # What to do with the feed-expiry issues. $OpenIssues: objects with number
    # and title (open issues carrying the label). Only issues whose title
    # starts with the feed prefix count. Returns Create (bool) and Close
    # (issue numbers).
    param([Parameter(Mandatory)]$Status, [object[]]$OpenIssues = @())
    $mine = @($OpenIssues | Where-Object { $_ -and ([string]$_.title).StartsWith($script:TitlePrefix) })
    if ($Status.Healthy) {
        return [pscustomobject]@{ Create = $false; Close = [int[]]@($mine | ForEach-Object { [int]$_.number }) }
    }
    [pscustomobject]@{ Create = ($mine.Count -eq 0); Close = [int[]]@() }
}

Export-ModuleMember -Function Get-FeedExpiryStatus, Get-FeedIssueAction
