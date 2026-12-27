# What Glassbox (Rust) and Bloodbox cost, side by side: both run off-screen at the same time, so a busy PC is as busy for both.
#   tools\compare.ps1                                 every tab, 60 s each after 20 s to settle
#   tools\compare.ps1 -Tabs processes,gpu -Seconds 30
# It starts its own copies and stops only those. They serve no AI apps and save nothing. The Storage tab asks every drive a little.
param([string[]]$Tabs = @('processes', 'network', 'storage', 'gpu', 'ai'), [int]$Warmup = 20, [int]$Seconds = 60,
      [string]$Glassbox = "$PSScriptRoot\..\..\target\release\glassbox.exe", [string]$Bloodbox = "$PSScriptRoot\..\out\Bloodbox.exe")
$ErrorActionPreference = 'Stop'
$dir = Join-Path (Split-Path $PSScriptRoot) '.tmp\compare'
New-Item -ItemType Directory -Force $dir | Out-Null
$programs = [ordered]@{ Glassbox = (Resolve-Path $Glassbox).Path; Bloodbox = (Resolve-Path $Bloodbox).Path }
foreach ($tab in $Tabs) {
  $runs = @()
  try {
    foreach ($name in $programs.Keys) {
      $log = "$dir\$name-frames.txt"
      Remove-Item $log -ErrorAction SilentlyContinue
      # A fresh start for both: the look and the device names come from an empty folder.
      $vars = @{ GLASSBOX_OFFSCREEN = '-6000,60'; GLASSBOX_SIZE = '1200,780'; GLASSBOX_TAB = $tab; GLASSBOX_FPSLOG = $log
                 APPDATA = $dir; BLOODBOX_DATA = "$dir\Bloodbox"; GLASSBOX_SNAPSHOT = $null; GLASSBOX_MCP_DIR = $null; GLASSBOX_POINTER = $null }
      $saved = @{}
      foreach ($k in $vars.Keys) { $saved[$k] = [Environment]::GetEnvironmentVariable($k); [Environment]::SetEnvironmentVariable($k, $vars[$k]) }
      try { $p = Start-Process $programs[$name] -PassThru } finally { foreach ($k in $saved.Keys) { [Environment]::SetEnvironmentVariable($k, $saved[$k]) } }
      $runs += [pscustomobject]@{ Name = $name; Process = $p; Log = $log; Cpu = 0.0 }
    }
    Start-Sleep $Warmup
    foreach ($r in $runs) { $r.Process.Refresh(); if ($r.Process.HasExited) { throw "$($r.Name) ended by itself" }; $r.Cpu = $r.Process.TotalProcessorTime.TotalSeconds }
    $clock = [Diagnostics.Stopwatch]::StartNew()
    Start-Sleep $Seconds
    foreach ($r in $runs) {
      $p = $r.Process; $p.Refresh()
      if ($p.HasExited) { throw "$($r.Name) ended by itself" }
      $own = (Get-CimInstance Win32_PerfFormattedData_PerfProc_Process -Filter "IDProcess=$($p.Id)").WorkingSetPrivate
      $frames = Get-Content $r.Log -ErrorAction SilentlyContinue | Select-Object -Last ([math]::Max(1, [int]($Seconds / 5))) |
        ForEach-Object { if ($_ -match '^(\d+) frames in ([\d.]+)') { 5 * [double]$Matches[1] / [double]$Matches[2] } } | Measure-Object -Average
      [pscustomobject]@{
        Tab = $tab; Program = $r.Name; 'CPU % of a core' = [math]::Round(100 * ($p.TotalProcessorTime.TotalSeconds - $r.Cpu) / $clock.Elapsed.TotalSeconds, 2)
        'Frames per 5 s' = [math]::Round($frames.Average, 1); 'Working set MB' = [math]::Round($p.WorkingSet64 / 1MB, 1)
        'of it private' = [math]::Round($own / 1MB, 1); 'Private MB' = [math]::Round($p.PrivateMemorySize64 / 1MB, 1)
        Threads = $p.Threads.Count; Handles = $p.HandleCount; 'Exe MB' = [math]::Round((Get-Item $programs[$r.Name]).Length / 1MB, 2)
      }
    }
  } finally {
    foreach ($r in $runs) { if (-not $r.Process.HasExited) { Stop-Process -Id $r.Process.Id } }
  }
}
