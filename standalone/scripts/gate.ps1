# Full verification gate: check, test, clippy -D warnings. Prints a summary.
# Usage: powershell -File scripts\gate.ps1
$ErrorActionPreference = 'Continue'
Set-Location (Split-Path $PSScriptRoot -Parent)
$log = Join-Path $env:TEMP 'bw_gate.log'
$results = @()
$failedSteps = 0
foreach ($step in @(
    @('check',  @('check', '--workspace', '--all-targets')),
    @('test',   @('test', '--workspace', '--no-fail-fast')),
    @('clippy', @('clippy', '--workspace', '--all-targets', '--', '-D', 'warnings'))
)) {
    $name = $step[0]; $args2 = $step[1]
    $out = & cargo @args2 2>&1 | ForEach-Object { "$_" }
    $code = $LASTEXITCODE
    $out | Out-File -FilePath $log -Append -Encoding utf8
    $results += "{0,-7} exit={1}" -f $name, $code
    if ($code -ne 0) {
        $script:failedSteps++
        Write-Output "---- $name output (errors/warnings) ----"
        $out | Where-Object { $_ -match '^(error|warning)|-->|^\s+\|' } | Select-Object -First 80
    }
    if ($name -eq 'test') {
        $passed = ($out | Select-String 'test result: ok\. (\d+) passed' | ForEach-Object { [int]$_.Matches[0].Groups[1].Value } | Measure-Object -Sum).Sum
        $failed = ($out | Select-String 'test result: FAILED' ).Count
        $results += "tests passed=$passed failed_suites=$failed"
        $out | Select-String -CaseSensitive 'FAILED|panicked' | Select-Object -First 20 | ForEach-Object { "  $_" }
    }
}
$results
# Non-zero when any step failed (CI relies on it).
exit $failedSteps
