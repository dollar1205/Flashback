# Input: PresentMon CSV for one game process and swap chain, in milliseconds.
[CmdletBinding()]
param(
    [Parameter(Mandatory=$true)][string]$Csv,
    [int]$GameProcessId = 0,
    [string]$SwapChain = ''
)
$ErrorActionPreference='Stop'
$records = Import-Csv -LiteralPath $Csv
$series = @{}
$times = [System.Collections.Generic.List[double]]::new()
$column=$null
foreach ($row in $records) {
    if ($GameProcessId -and $row.ProcessID -ne $GameProcessId) { continue }
    if ($SwapChain -and $row.SwapChainAddress -ne $SwapChain) {continue}
    if (-not $column) {
        if ($row.PSObject.Properties['MsBetweenPresents']) {$column='MsBetweenPresents'}
        elseif ($row.PSObject.Properties['FrameTime']) {$column='FrameTime'}
        else { throw 'Expected MsBetweenPresents or FrameTime in milliseconds.' }
    }
    $ms=0.0
    if ([double]::TryParse($row.$column,[Globalization.NumberStyles]::Float,[Globalization.CultureInfo]::InvariantCulture,[ref]$ms) -and $ms -gt 0 -and -not [double]::IsInfinity($ms)) {
        $key = "$($row.ProcessID) $($row.SwapChainAddress)"
        $series[$key]=1
        $times.Add($ms)
    }
}
if ($series.Count -gt 1) { throw 'More than one stream. Filter with -GameProcessId and -SwapChain.' }
if ($times.Count -lt 100) { throw 'Need at least 100 positive frame intervals.' }
$times.Sort()
$count = $times.Count
$n = [int][Math]::Ceiling($count/100.0)
$slow = $times.GetRange($count-$n,$n)
[pscustomobject]@{
    samples=$count
    input_column=$column
    mean_fps=[Math]::Round(1000/($times | Measure-Object -Average).Average,3)
    low_1pct_fps=[Math]::Round(1000/($slow | Measure-Object -Average).Average,3)
    p99_ms=$times[[int][Math]::Ceiling(0.99*$count)-1]
    max_ms=$times[$count-1]
}
