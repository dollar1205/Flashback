# Windows PowerShell 5.1+. Run separately from the recorder.
[CmdletBinding()]
param(
    [int]$ProcessId = 0,
    [ValidateRange(1,604800)][int]$Seconds = 120,
    [ValidateRange(1,3600)][int]$Interval = 2,
    [string]$OutFile = ("flashback-{0}.csv" -f (Get-Date -Format "yyyyMMdd-HHmmss")),
    [switch]$NoGpu
)
$ErrorActionPreference = "Stop"
if (Test-Path -LiteralPath $OutFile) { throw "Output exists. Select another filename." }
if ($ProcessId -eq 0) {
    $matchesFound = @(Get-Process -Name Flashback)
    if ($matchesFound.Count -ne 1) { throw "Choose one instance with -ProcessId." }
    $ProcessId = $matchesFound[0].Id
}
$proc = Get-Process -Id $ProcessId
$path = $proc.Path
$size = (Get-Item -LiteralPath $path).Length
$hash = (Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash
$filter = "Name LIKE 'pid_$($ProcessId)_%'"
$pattern = "^pid_$($ProcessId)_"
$clock = [Diagnostics.Stopwatch]::StartNew()
$proc.Refresh()
$prevCpu = $proc.TotalProcessorTime.TotalMilliseconds
$prevTime = $clock.Elapsed.TotalMilliseconds
$gpu = -not $NoGpu
try {
    while ($clock.Elapsed.TotalSeconds -lt $Seconds) {
        $wait = [Math]::Min($Interval*1000, [Math]::Ceiling(1000*$Seconds-$clock.Elapsed.TotalMilliseconds))
        if ($wait -lt 1) {break}
        Start-Sleep -Milliseconds ([int]$wait)
        if ($proc.HasExited) { Write-Warning "Recorder exited."; break }
        $proc.Refresh()
        $now = $clock.Elapsed.TotalMilliseconds
        $cpu = $proc.TotalProcessorTime.TotalMilliseconds
        $usage = 100*($cpu-$prevCpu)/($now-$prevTime)/[Environment]::ProcessorCount
        $prevCpu=$cpu
        $prevTime=$now
        $work=[Math]::Round($proc.WorkingSet64/1MB,3)
        $privateMb=[Math]::Round($proc.PrivateMemorySize64/1MB,3)
        $threads=$proc.Threads.Count
        $memory=$null
        $overall=$null
        $encoder=$null
        $render=$null
        if ($gpu) {
            try {
                $rows = @(Get-CimInstance -ClassName Win32_PerfFormattedData_GPUPerformanceCounters_GPUEngine -Filter $filter -ErrorAction Stop | Where-Object { $_.Name -match $pattern })
                $vram = @(Get-CimInstance -ClassName Win32_PerfFormattedData_GPUPerformanceCounters_GPUProcessMemory -Filter $filter -ErrorAction Stop | Where-Object { $_.Name -match $pattern })
                if ($rows.Count) {
                    $overall = ($rows | Measure-Object UtilizationPercentage -Maximum).Maximum
                    $encoder = ($rows | Where-Object { $_.Name -match 'engtype_VideoEncode' } | Measure-Object UtilizationPercentage -Maximum).Maximum
                    $render = ($rows | Where-Object { $_.Name -match 'engtype_3D' } | Measure-Object UtilizationPercentage -Maximum).Maximum
                }
                if ($vram.Count) { $memory = [Math]::Round(($vram | Measure-Object DedicatedUsage -Sum).Sum/1MB,3) }
            } catch {
                Write-Warning "GPU counters unavailable. Missing counters are blank."
                $gpu = $false
            }
        }
        [pscustomobject]@{
            utc=[DateTime]::UtcNow.ToString("o")
            seconds=[Math]::Round($now/1000,3)
            process_id=$ProcessId
            cpu_pct=[Math]::Round($usage,4)
            working_set_mib=$work
            private_mib=$privateMb
            threads=$threads
            dedicated_gpu_mib=$memory
            max_gpu_engine_pct=$overall
            max_3d_pct=$render
            max_video_encode_pct=$encoder
            exe_bytes=$size
            sha256=$hash
        } | Export-Csv -LiteralPath $OutFile -NoTypeInformation -Encoding UTF8 -Append
    }
} finally {
    $proc.Dispose()
}
Write-Output $OutFile
