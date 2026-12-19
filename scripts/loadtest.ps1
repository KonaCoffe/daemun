# Equipment-log load test on Windows (docs/LOADTEST.md §9): the same run as scripts/loadtest.sh,
# with equipment, Daemun and analysts on one Windows machine. Run it in an elevated PowerShell.
#
#   scripts\loadtest.ps1 -Equip 40 -Users 15 -PerUser 10 -Duration 120
#   scripts\loadtest.ps1 -Stages "40:15:10 40:60:10" -Duration 20      # a ladder, one table
#
# The control pipe is one per machine (\\.\pipe\daemun-ctl), so an installed Daemun service must
# be stopped first, or the CLI calls here would change the service instead (-StopService stops
# it and starts it again at the end).
param(
  [int]$Equip = 40, [int]$Users = 15, [int]$PerUser = 10, [int]$Duration = 120,
  [int]$IntervalMs = 300, [int]$Lines = 3,
  [ValidateSet('ftps', 'sftp')][string]$Proto = 'ftps',
  [ValidateSet('reopen', 'handle')][string]$Mode = 'reopen',
  [ValidateSet('on', 'off')][string]$Mlst = 'on',
  [string]$ListCache = '0s', [int]$MaxConn = 4, [int]$SftpConn = 1,
  [int]$MemLimitMB = 700, [int]$DiskLimitMB = 1024, [int]$LimitMs = 1000,
  [int]$SshPort = 22990, [int]$BasePort = 20990,
  [string]$Stages = '', [switch]$KeepGoing, [switch]$StopService,
  [string]$Daemun = "$env:ProgramFiles\Daemun\daemun.exe",
  [string]$Bench = "$PSScriptRoot\equipment_bench.exe",
  [string]$Work = ''
)
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'

function Stage([int]$e, [int]$u, [int]$k, [string]$work) {
  $data = Join-Path $work 'data'
  New-Item -ItemType Directory -Force (Join-Path $work 'home'), $data | Out-Null
  $env:DAEMUN_DATA_DIR = $data
  # Equipment logs roll over by size; both generations stay within a third of the disk limit.
  $capKb = [math]::Min(4096, [math]::Floor($DiskLimitMB * 1024 / 3 / $e / 2))
  @"
[server]
listen_addr = "127.0.0.1"
port = $SshPort
max_connections = 4096
max_connections_per_ip = 4096

[firewall]
manage = false

[web]
enabled = false

[retention]
audit_days = 7
audit_max_mb = 100
log_days = 7
log_max_mb = 100
log_file_max_mb = 20
"@ | Set-Content -Encoding ascii (Join-Path $data 'config.toml')

  $procs = @()
  try {
    $eq = Start-Process $Bench -PassThru -NoNewWindow -RedirectStandardOutput "$work\equip.out" -RedirectStandardError "$work\equip.err" -ArgumentList @(
      'serve', '--count', $e, '--base-port', $BasePort, '--dir', "$work\equip", '--interval-ms', $IntervalMs,
      '--lines', $Lines, '--cap-kb', $capKb, '--mlst', $Mlst, '--proto', $Proto)
    $procs += $eq
    $keyFile = if ($Proto -eq 'sftp') { "$work\equip\hostkey.txt" } else { "$work\equip\pin.txt" }
    for ($i = 0; $i -lt 100 -and -not ((Test-Path $keyFile) -and (Get-Item $keyFile).Length)) { Start-Sleep -Milliseconds 100 }
    $pin = (Get-Content $keyFile -Raw).Trim()

    for ($i = 0; $i -lt $e; $i++) {
      $n = 'eq{0:d3}' -f $i
      $addr = "127.0.0.1:$($BasePort + $i)"
      if ($Proto -eq 'sftp') {
        'equip-pw' | & $Daemun share add $n --sftp $addr --user eq --password-stdin --opt "host_key=$pin" --opt "max_connections=$SftpConn" | Out-Null
      } else {
        'equip-pw' | & $Daemun share add $n --ftp $addr --user eq --password-stdin --opt tls=implicit --opt "pin_sha256=$pin" --opt "list_cache=$ListCache" --opt "max_connections=$MaxConn" | Out-Null
      }
      if ($LASTEXITCODE) { throw "share add $n failed" }
    }
    $pw = -join ((1..24) | ForEach-Object { '{0:x}' -f (Get-Random -Maximum 16) })
    Set-Content -Encoding ascii "$work\pw.txt" $pw
    $csv = [System.Collections.Generic.List[string]]::new()
    $csv.Add('user,path,share,sub,perm')
    for ($x = 1; $x -le $u; $x++) {
      $name = 'analyst{0:d2}' -f $x
      $pw | & $Daemun user add $name --home "$work\home" --perm r --password-stdin | Out-Null
      if ($LASTEXITCODE) { throw "user add $name failed" }
      for ($i = 0; $i -lt $e; $i++) { $n = 'eq{0:d3}' -f $i; $csv.Add("$name,/$n,$n,,r") }
    }
    Set-Content -Encoding ascii "$work\mounts.csv" $csv
    & $Daemun user mount import "$work\mounts.csv" | Out-Null
    if ($LASTEXITCODE) { throw 'mount import failed' }

    $dm = Start-Process $Daemun -PassThru -NoNewWindow -ArgumentList 'run' -RedirectStandardOutput "$work\daemun.out" -RedirectStandardError "$work\daemun.err"
    $procs += $dm
    # Windows PowerShell turns a native program's redirected stderr into an error; asking until
    # the server answers expects a few of those.
    for ($i = 0; $i -lt 50; $i++) {
      $ErrorActionPreference = 'Continue'; & $Daemun status *> $null; $ok = -not $LASTEXITCODE; $ErrorActionPreference = 'Stop'
      if ($ok) { break }; Start-Sleep -Milliseconds 200
    }

    $tl = Start-Process $Bench -PassThru -NoNewWindow -RedirectStandardOutput "$work\tail.out" -RedirectStandardError "$work\tail.err" -ArgumentList @(
      'tail', '--users', $u, '--equipment', $e, '--per-user', $k, '--port', $SshPort, '--password-file', "$work\pw.txt",
      '--interval-ms', $IntervalMs, '--duration-s', $Duration, '--report-s', 10, '--mode', $Mode)
    $procs += $tl

    $peakDm = 0; $peakAll = 0; $peakDisk = 0; $reason = ''
    $cpu0 = $dm.TotalProcessorTime.TotalSeconds; $eq0 = $eq.TotalProcessorTime.TotalSeconds; $tl0 = $tl.TotalProcessorTime.TotalSeconds
    $t0 = [DateTime]::UtcNow
    while (-not $tl.HasExited) {
      Start-Sleep 1
      $rss = foreach ($p in $procs) { $p.Refresh(); if (-not $p.HasExited) { $p.WorkingSet64 } }
      $all = ($rss | Measure-Object -Sum).Sum / 1MB
      $dmMb = if ($dm.HasExited) { 0 } else { $dm.WorkingSet64 / 1MB }
      $disk = (Get-ChildItem $work -Recurse -File -Force -EA 0 | Measure-Object Length -Sum).Sum / 1MB
      $peakDm = [math]::Max($peakDm, $dmMb); $peakAll = [math]::Max($peakAll, $all); $peakDisk = [math]::Max($peakDisk, $disk)
      if ($all -gt $MemLimitMB) { $reason = "memory $([int]$all) MB > $MemLimitMB MB"; break }
      if ($disk -gt $DiskLimitMB) { $reason = "disk $([int]$disk) MB > $DiskLimitMB MB"; break }
      if ($dm.HasExited) { $reason = 'daemun exited'; break }
    }
    # CPU as ps shows it, 100% is one core: Daemun, and the equipment and analysts sharing the machine.
    $secs = ([DateTime]::UtcNow - $t0).TotalSeconds
    $cpu = if ($dm.HasExited) { 0 } else { ($dm.TotalProcessorTime.TotalSeconds - $cpu0) / $secs * 100 }
    $eqCpu = if ($eq.HasExited) { 0 } else { ($eq.TotalProcessorTime.TotalSeconds - $eq0) / $secs * 100 }
    # The analysts have usually finished by now; an exited process still reports its CPU time.
    $tlCpu = ($tl.TotalProcessorTime.TotalSeconds - $tl0) / $secs * 100
  } finally {
    foreach ($p in $procs) { if (-not $p.HasExited) { Stop-Process -Id $p.Id -Force -EA 0 } }
  }

  $out = Get-Content "$work\tail.out" -EA 0
  # A List, not a pipeline result: one report row would otherwise unroll into its fields.
  $rows = [System.Collections.Generic.List[object]]::new()
  foreach ($l in $out) {
    $f = $l.Trim() -split '\s+'
    if ($l -notmatch 'users' -and $f.Count -eq 12 -and $f[0] -match '^\d+$') { $rows.Add($f) }
  }
  $ls = if ($rows.Count) { ($rows | ForEach-Object { [double]$_[1] } | Measure-Object -Average).Average } else { 0 }
  $p99 = if ($rows.Count) { ($rows | ForEach-Object { [int]$_[6] } | Measure-Object -Maximum).Maximum } else { 0 }
  $poll = if ($rows.Count) { ($rows | ForEach-Object { [int]$_[8] } | Measure-Object -Maximum).Maximum } else { 0 }
  $total = ($out | Where-Object { $_ -match '^total:' } | Select-Object -Last 1)
  $gaps = 0; $errs = 0
  if ($total) { $f = $total.Trim() -split '\s+'; $gaps = [int]$f[3]; $errs = [int]$f[5] }
  $warnLines = @(Get-Content "$work\daemun.out", "$work\daemun.err" -EA 0 | Where-Object { $_ -match ' (WARN|ERROR) ' })
  $warn = $warnLines.Count
  $firstWarn = if ($warn) { $warnLines[0] -replace '^\S+\s+', '' } else { '' }
  $res = if ($reason) { 'stopped' } elseif (-not $total) { 'failed' } elseif ($gaps -or $errs) { 'errors' } elseif ($p99 -gt $LimitMs) { 'slow' } else { 'ok' }
  [pscustomobject]@{
    equip = $e; users = $u; 'per-user' = $k; 'lines/s' = [int]$ls; p99ms = $p99; poll99ms = $poll; gaps = $gaps; errors = $errs
    daemunMB = [int]$peakDm; daemunCPU = "$([int]$cpu)%"; equipCPU = "$([int]$eqCpu)%"; tailCPU = "$([int]$tlCpu)%"; allMB = [int]$peakAll; diskMB = [int]$peakDisk; warnings = $warn
    firstWarning = $firstWarn
    result = if ($reason) { "$res ($reason)" } else { $res }
  }
}

if (-not (Test-Path $Daemun)) { throw "no daemun.exe at $Daemun" }
if (-not (Test-Path $Bench)) { throw "no equipment_bench.exe at $Bench (cargo build --release -p daemun-server --example equipment_bench)" }
$svc = Get-Service daemun -EA 0
$restart = $false
if ($svc -and $svc.Status -eq 'Running') {
  if (-not $StopService) { throw 'the daemun service is running and owns the control pipe; pass -StopService' }
  Stop-Service daemun; $restart = $true
}
$header = $false
try {
  $list = if ($Stages) { $Stages -split '\s+' | Where-Object { $_ } } else { , "${Equip}:${Users}:${PerUser}" }
  foreach ($st in $list) {
    $e, $u, $k = $st -split ':' | ForEach-Object { [int]$_ }
    $w = if ($Work -and $list.Count -eq 1) { $Work } else { Join-Path $env:TEMP ("daemun-load-" + [guid]::NewGuid().ToString('n').Substring(0, 8)) }
    $row = Stage $e $u $k $w
    if (-not $header) { $header = $true; '{0,6} {1,6} {2,8} {3,8} {4,7} {5,8} {6,5} {7,6} {8,8} {9,9} {10,8} {11,7} {12,6} {13,6} {14,5}  {15}' -f 'equip', 'users', 'per-user', 'lines/s', 'p99ms', 'poll99ms', 'gaps', 'errors', 'daemunMB', 'daemunCPU', 'equipCPU', 'tailCPU', 'allMB', 'diskMB', 'warn', 'result' }
    '{0,6} {1,6} {2,8} {3,8} {4,7} {5,8} {6,5} {7,6} {8,8} {9,9} {10,8} {11,7} {12,6} {13,6} {14,5}  {15}' -f $row.equip, $row.users, $row.'per-user', $row.'lines/s', $row.p99ms, $row.poll99ms, $row.gaps, $row.errors, $row.daemunMB, $row.daemunCPU, $row.equipCPU, $row.tailCPU, $row.allMB, $row.diskMB, $row.warnings, $row.result
    if ($row.firstWarning) { "        first warning: $($row.firstWarning)" }
    if (-not $Work) { Remove-Item -Recurse -Force $w -EA 0 }
    if ($row.result -ne 'ok' -and -not $KeepGoing) { break }
  }
} finally {
  Remove-Item Env:DAEMUN_DATA_DIR -EA 0
  if ($restart) { Start-Service daemun }
}
