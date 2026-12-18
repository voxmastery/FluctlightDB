# (Re)start Swarm Bus v2 on Windows: the Rust daemon (127.0.0.1, address in bus.sock) + the Python
# persistence sidecar (FluctlightDB brain + HTTP API on 127.0.0.1:$SWARM_PORT). Idempotent.
#
#   SWARM_ROOT          bus directory (default: %TEMP%\fluctlight-swarm)
#   SWARM_BUSD          swarm-busd.exe (default: on PATH, then the workspace target\release)
#   SWARM_SIDECAR       fluctlight-swarm-sidecar.exe (default: on PATH)
#   SWARM_NO_SIDECAR=1  start only the daemon
$ErrorActionPreference = 'Stop'
$root = if ($env:SWARM_ROOT) { $env:SWARM_ROOT.TrimEnd('\', '/') } else { Join-Path $env:TEMP 'fluctlight-swarm' }
$env:SWARM_ROOT = $root
New-Item -ItemType Directory -Force -Path $root | Out-Null

function Find-Exe($envName, $name, $fallback) {
  $v = [Environment]::GetEnvironmentVariable($envName)
  if ($v) { return $v }
  $c = Get-Command $name -ErrorAction SilentlyContinue
  if ($c) { return $c.Source }
  if ($fallback -and (Test-Path $fallback)) { return (Resolve-Path $fallback).Path }
  return $null
}
# a pid file only counts if it names a live process running the expected program
function Test-Ours($pidFile, $exeName) {
  if (-not (Test-Path $pidFile)) { return $false }
  $p = Get-Process -Id ([int](Get-Content $pidFile -Raw)) -ErrorAction SilentlyContinue
  return ($null -ne $p -and $p.ProcessName -eq $exeName)
}
# clean stop of a process we just launched that never became ready: ask with its stop file, wait
# briefly, then force-stop it if it is still alive, so a failed start never leaves it running
function Stop-Started($proc, $stopFile, $waitSec) {
  if ($proc.HasExited) { return }
  Set-Content -Path $stopFile -Value 'stop'
  if (-not $proc.WaitForExit($waitSec * 1000)) {
    Stop-Process -Id $proc.Id -Force -ErrorAction SilentlyContinue
    [void]$proc.WaitForExit(5000)
  }
}

$busd = Find-Exe 'SWARM_BUSD' 'swarm-busd.exe' (Join-Path $PSScriptRoot '..\..\..\target\release\swarm-busd.exe')
if (-not $busd) { Write-Error 'swarm-busd.exe not found: cargo build --release -p fluctlight-swarm, or set SWARM_BUSD'; exit 1 }

$dpid = Join-Path $root 'daemon.pid'
if (Test-Ours $dpid 'swarm-busd') { Write-Output "swarm-busd already running pid $(Get-Content $dpid -Raw)" } else {
  Remove-Item -Force -ErrorAction SilentlyContinue $dpid, (Join-Path $root 'busd.stop')
  $p = Start-Process -FilePath $busd -WindowStyle Hidden -PassThru `
        -RedirectStandardError (Join-Path $root 'daemon.log') -RedirectStandardOutput (Join-Path $root 'daemon.out.log')
  Set-Content -NoNewline -Path $dpid -Value $p.Id
  $sock = if ($env:SWARM_BUS_SOCK) { $env:SWARM_BUS_SOCK } else { Join-Path $root 'bus.sock' }
  $dstop = Join-Path $root 'busd.stop'
  for ($i = 0; $i -lt 100 -and -not (Test-Path $sock) -and -not $p.HasExited; $i++) { Start-Sleep -Milliseconds 50 }
  if ($p.HasExited -or -not (Test-Path $sock)) {
    Stop-Started $p $dstop 5
    Remove-Item -Force -ErrorAction SilentlyContinue $dpid, $dstop
    Write-Error "swarm-busd failed to start; see $root\daemon.log"; exit 1
  }
  Write-Output "started swarm-busd pid $($p.Id) on $(Get-Content $sock -Raw)"
}
if ($env:SWARM_NO_SIDECAR -eq '1') { exit 0 }

$side = Find-Exe 'SWARM_SIDECAR' 'fluctlight-swarm-sidecar.exe' $null
if (-not $side) { Write-Error 'fluctlight-swarm-sidecar.exe not found: pip install fluctlightdb[native], or set SWARM_SIDECAR'; exit 1 }
$spid = Join-Path $root 'sidecar.pid'
if (Test-Ours $spid 'fluctlight-swarm-sidecar') { Write-Output "sidecar already running pid $(Get-Content $spid -Raw)" } else {
  Remove-Item -Force -ErrorAction SilentlyContinue $spid, (Join-Path $root 'sidecar.stop')
  $p = Start-Process -FilePath $side -WindowStyle Hidden -PassThru `
        -RedirectStandardError (Join-Path $root 'sidecar.log') -RedirectStandardOutput (Join-Path $root 'sidecar.out.log')
  Set-Content -NoNewline -Path $spid -Value $p.Id
  $port = if ($env:SWARM_PORT) { [int]$env:SWARM_PORT } else { 8765 }
  $sstop = Join-Path $root 'sidecar.stop'
  $ok = $false
  for ($i = 0; $i -lt 300 -and -not $p.HasExited; $i++) {
    # ready only if the sidecar answering on $port is the one we just launched: another swarm's
    # sidecar on the same SWARM_PORT must not count while ours fails to bind and exits
    try {
      $h = Invoke-RestMethod -TimeoutSec 1 "http://127.0.0.1:$port/health"
      if ($h.pid -eq $p.Id -or $h.ppid -eq $p.Id) { $ok = $true; break }
    } catch { }
    Start-Sleep -Milliseconds 100
  }
  if (-not $ok) {
    Stop-Started $p $sstop 30
    Remove-Item -Force -ErrorAction SilentlyContinue $spid, $sstop
    Write-Error "sidecar failed to start; see $root\sidecar.log"; exit 1
  }
  Write-Output "started sidecar pid $($p.Id) on http://127.0.0.1:$port"
}
