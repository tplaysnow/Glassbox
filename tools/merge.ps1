# Only needed when several people or programs work on copies of src at the same time.
# Copies files from a working copy of src (.agents\<name>\src) into this one and reports line counts.
# Usage: merge.ps1 -Agent scan -Files net/probe.rs,net/scan.rs
param([Parameter(Mandatory)] [string]$Agent, [Parameter(Mandatory)] [string[]]$Files)
$root = Split-Path $PSScriptRoot
$src = "$root\.agents\$Agent\src"
foreach ($rel in $Files) {
  $rel = $rel.Trim().Replace('/', '\').TrimStart('\')
  if ($rel.StartsWith('src\')) { $rel = $rel.Substring(4) }
  $from = Join-Path $src $rel
  $to = Join-Path "$root\src" $rel
  if (-not (Test-Path $from)) { Write-Warning "${Agent}: missing $rel"; continue }
  New-Item -ItemType Directory -Force (Split-Path $to) | Out-Null
  Copy-Item $from $to -Force
  "{0,-12} {1,-28} {2,6} lines" -f $Agent, $rel, (Get-Content $to).Count
}
