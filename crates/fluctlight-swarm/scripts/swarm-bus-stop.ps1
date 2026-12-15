# Stop Swarm Bus v2 on Windows cleanly: ask the sidecar and the daemon to stop with stop files (they
# persist, checkpoint and fsync first), wait, and only force-stop a process that does not exit.
$root = if ($env:SWARM_ROOT) { $env:SWARM_ROOT.TrimEnd('\', '/') } else { Join-Path $env:TEMP 'fluctlight-swarm' }
foreach ($part in @(@('sidecar', 'fluctlight-swarm-sidecar', 30), @('daemon', 'swarm-busd', 5))) {
  $name, $exe, $wait = $part
  $pidFile = Join-Path $root "$name.pid"
  if (-not (Test-Path $pidFile)) { Write-Output "$name not running"; continue }
  $p = Get-Process -Id ([int](Get-Content $pidFile -Raw)) -ErrorAction SilentlyContinue
  if ($null -eq $p -or $p.ProcessName -ne $exe) { Remove-Item -Force $pidFile; Write-Output "$name not running"; continue }
  $stop = if ($name -eq 'daemon') { 'busd.stop' } else { 'sidecar.stop' }
  Set-Content -Path (Join-Path $root $stop) -Value 'stop'
  if (-not $p.WaitForExit($wait * 1000)) { Stop-Process -Id $p.Id -Force; Write-Output "$name pid $($p.Id) force-stopped" }
  else { Write-Output "$name pid $($p.Id) stopped" }
  Remove-Item -Force -ErrorAction SilentlyContinue $pidFile, (Join-Path $root $stop)
}
