# Checks, tests and builds Bloodbox: out\Bloodbox.exe, with its icon. It never copies the program anywhere else.
#   tools\build.ps1              everything
#   tools\build.ps1 -NoTests     only check and build
param([switch]$NoTests)
$ErrorActionPreference = 'Stop'
$bb = Split-Path $PSScriptRoot
$scratch = "$bb\.tmp\test-data"
New-Item -ItemType Directory -Force $scratch, "$bb\out" | Out-Null

# Runs bb.ps1 until it gets its turn (exit code 75: the PC was busy and nothing ran).
function Invoke-Blood([string]$Name, [string[]]$Words) {
  "== $Name"
  do { & powershell -NoProfile -ExecutionPolicy Bypass -File "$PSScriptRoot\bb.ps1" @Words } while ($LASTEXITCODE -eq 75)
  if ($LASTEXITCODE -ne 0) { throw "$Name failed" }
}

$saved = @{}
# Tests keep away from the real settings, and make their files in our own folder.
$vars = @{ BLOODBOX_DATA = $scratch; GLASSBOX_TEST_SCRATCH = "$bb\.tmp" }
foreach ($k in $vars.Keys) { $saved[$k] = [Environment]::GetEnvironmentVariable($k); [Environment]::SetEnvironmentVariable($k, $vars[$k]) }
# One call of these costs 1 MB of memory in every thread. app\os\disk.blood has what the program needs instead.
$heavy = Get-ChildItem "$bb\app" -Recurse -Filter '*.blood' | Where-Object { $_.Name -notlike '*_tests.blood' -and $_.Name -ne 'lab.blood' } |
  Select-String 'std\.sys\.(Fs|Random)\.(?!Live)\w' | Where-Object { $_.Line -notmatch '^\s*///?' }
if ($heavy) { $heavy | ForEach-Object { "$($_.Path):$($_.LineNumber): $($_.Line.Trim())" }; throw 'Use os.read_file and the others in app\os\disk.blood instead of std.sys.Fs and std.sys.Random' }
try {
  Invoke-Blood 'check' @('check')
  if (-not $NoTests) {
    $files = Get-ChildItem "$bb\app" -Recurse -Filter '*_tests.blood' | ForEach-Object { $_.FullName.Substring("$bb\app\".Length).Replace('\', '/') } | Sort-Object
    # In three parts: one alone would need too much memory on a busy PC.
    foreach ($part in 'mcp|shell', 'gui|net|gpu|glass|collector|demo|desk|demand|fmt|lab|main', '') {
      $now = @($files | Where-Object { $part -eq '' -or $_ -match "^($part)" })
      $files = @($files | Where-Object { $now -notcontains $_ })
      if ($now) { Invoke-Blood "test ($($now.Count) files)" (@('test') + $now) }
    }
  }
  Invoke-Blood 'build' @('build', 'app.main', '--release', '--opt', 's', '-o', "$bb\out\Bloodbox.exe")
} finally {
  foreach ($k in $saved.Keys) { [Environment]::SetEnvironmentVariable($k, $saved[$k]) }
}
$exe = Get-Item "$bb\out\Bloodbox.exe"
'{0}  {1:N0} bytes  SHA256 {2}' -f $exe.FullName, $exe.Length, (Get-FileHash $exe.FullName).Hash
