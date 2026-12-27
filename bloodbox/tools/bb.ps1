# Runs Blood with everything set up. tools\build.ps1 does it all; this is for single steps.
#   tools\bb.ps1 check
#   tools\bb.ps1 test glass_tests.blood
#   tools\bb.ps1 lab            builds app.lab.main as out\lab.exe, for side.py. It calls itself Glassbox, like the program it is compared with
#   tools\bb.ps1 lab -Quick     the same without optimizing, much sooner
#   tools\bb.ps1 build app.main --release --opt s -o <exe>     the real program, with its icon
#   tools\bb.ps1 -In <name> ...  the same in a working copy that tools\sandbox.ps1 made (.agents\<name>)
# Only two run at a time, because each can take 700 MB of memory.
# Exit code 75: too busy just now, nothing was run. Do something else and try again.
param([string]$In, [switch]$Quick, [Alias('o')][string]$Out, [Parameter(Mandatory, Position=0)][string]$What, [Parameter(ValueFromRemainingArguments)][string[]]$Rest)
if (-not $env:BLOOD_JOBS) { $env:BLOOD_JOBS = '2' }
. "$PSScriptRoot\..\env.ps1"
$home_ = if ($In) { "$bb\.agents\$In" } else { $bb }
if (-not (Test-Path "$home_\app")) { throw "No sandbox at $home_" }
# -o alone would be ambiguous to PowerShell, so it is a parameter here and goes on to the compiler.
if ($Out) { $Rest = @($Rest) + '-o', $Out }
$turn = $null; $end = (Get-Date).AddSeconds(40)
while (-not $turn) {
  # An open file is the turn: Windows gives it back even if this script is stopped.
  if ((Get-CimInstance Win32_OperatingSystem).FreePhysicalMemory -gt 1300000) {
    foreach ($i in 1..2) { try { $turn = [IO.File]::Open("$bb\.tmp\turn$i", 'OpenOrCreate', 'ReadWrite', 'None'); break } catch {} }
  }
  if (-not $turn) { if ((Get-Date) -gt $end) { 'The PC is busy: nothing was run. Try again in a minute.'; exit 75 }; Start-Sleep 2 }
}
$app = "$home_\app"
if ($What -eq 'lab') {
  # The name is in the pictures, so the lab is built from a copy that has the other one.
  $app = "$bb\.tmp\lab-$(if ($In) { $In } else { 'main' })\app"
  robocopy "$home_\app" $app /MIR /NFL /NDL /NJH /NJS /NP | Out-Null
  if ($LASTEXITCODE -ge 8) { $turn.Dispose(); throw "Couldn't copy app to $app" }
  $brand = [IO.File]::ReadAllText("$app\brand.blood")
  [IO.File]::WriteAllText("$app\brand.blood", $brand.Replace('NAME: str = "Bloodbox"', 'NAME: str = "Glassbox"').Replace('EXE: str = "Bloodbox.exe"', 'EXE: str = "Glassbox.exe"'))
}
Set-Location $app
# While the PC is busy, the compiler sometimes stops for good, and would keep its turn. So a watcher ends it, and only it (a child of
# this script), when for 90 s it read and wrote nothing, had no program of its own running and used under 2 % of a core.
$watch = [hashtable]::Synchronized(@{ me = $PID; ended = 0; done = $false })
$watcher = [powershell]::Create().AddScript({
  param($w)
  $seen = @{}
  while (-not $w.done) {
    Start-Sleep 5
    foreach ($p in Get-CimInstance Win32_Process -Filter "ParentProcessId=$($w.me) and Name='blood.exe'") {
      $now = @{ at = Get-Date; cpu = ($p.KernelModeTime + $p.UserModeTime) / 1e7; io = $p.ReadOperationCount + $p.WriteOperationCount }
      $was = $seen[$p.ProcessId]
      $time = if ($was) { ($now.at - $was.at).TotalSeconds } else { 0 }
      if (-not $was -or $now.io -ne $was.io -or ($now.cpu - $was.cpu) -gt 0.3 + 0.02 * $time) { $seen[$p.ProcessId] = $now; continue }
      if ($time -lt 90) { continue }
      if (Get-CimInstance Win32_Process -Filter "ParentProcessId=$($p.ProcessId)") { $seen[$p.ProcessId] = $now; continue }
      $w.ended++
      Stop-Process -Id $p.ProcessId -Force -ErrorAction SilentlyContinue
    }
  }
}).AddArgument($watch)
$null = $watcher.BeginInvoke()
foreach ($try in 1..3) {
  $before = $watch.ended
  if ($What -eq 'lab') {
    New-Item -ItemType Directory -Force "$home_\out" | Out-Null
    if ($Quick) { blood build app.lab.main -o "$home_\out\lab.exe" } else { blood build app.lab.main --release --opt s -o "$home_\out\lab.exe" }
  } else { blood $What @Rest }
  $code = $LASTEXITCODE
  if ($watch.ended -eq $before) { break }
  "(the compiler stood still for 90 s and was ended: try $try of 3)"
}
$watch.done = $true
$turn.Dispose()
# The real program gets its icon, version and manifest right away.
if ($What -eq 'build' -and $code -eq 0 -and $Rest -contains 'app.main') {
  $exe = $null
  for ($i = 0; $i -lt $Rest.Count; $i++) { if ($Rest[$i] -eq '-o') { $exe = $Rest[$i + 1] } elseif ($Rest[$i] -like '-o=*') { $exe = $Rest[$i].Substring(3) } }
  if ($exe) { & "$PSScriptRoot\resources.ps1" -Exe $exe } else { 'No -o: run tools\resources.ps1 on the exe yourself, or it has no icon.' }
}
exit $code
