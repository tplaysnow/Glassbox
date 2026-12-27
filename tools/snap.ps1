# Renders Glassbox into a PNG via its built-in self-screenshot (no DWM, works off-screen).
# Usage: snap.ps1 -Exe <glassbox.exe> -Out <file.png> [-Tab network] [-Page devices] [-After 8] [-Size '1200,780'] [-Extra @{GLASSBOX_SELECT='x'}]
param(
  [Parameter(Mandatory)] [string]$Exe,
  [Parameter(Mandatory)] [string]$Out,
  [string]$Tab = '',
  [string]$Page = '',
  [double]$After = 6,
  [string]$Size = '',
  [hashtable]$Extra = @{}
)
$vars = @{ GLASSBOX_OFFSCREEN = '-6000,60'; GLASSBOX_SNAPSHOT = $Out; GLASSBOX_SNAPSHOT_AFTER = "$After"; GLASSBOX_SNAPSHOT_EXIT = '1' }
if ($Tab) { $vars.GLASSBOX_TAB = $Tab }
if ($Page) { $vars.GLASSBOX_NETPAGE = $Page }
if ($Size) { $vars.GLASSBOX_SIZE = $Size }
foreach ($k in $Extra.Keys) { $vars[$k] = [string]$Extra[$k] }
$saved = @{}
foreach ($k in $vars.Keys) { $saved[$k] = [Environment]::GetEnvironmentVariable($k); [Environment]::SetEnvironmentVariable($k, $vars[$k]) }
if (Test-Path $Out) { Remove-Item $Out }
try {
  $p = Start-Process $Exe -PassThru
  if (-not $p.WaitForExit([int](($After + 20) * 1000))) { Stop-Process -Id $p.Id -Force; throw "Glassbox did not exit (PID $($p.Id) stopped)" }
} finally {
  foreach ($k in $saved.Keys) { [Environment]::SetEnvironmentVariable($k, $saved[$k]) }
}
if (Test-Path $Out) { "saved $Out" } else { throw "no snapshot written" }
