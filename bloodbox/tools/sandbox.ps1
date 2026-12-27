# Makes (or refreshes) a private copy of the project for one part of the port, or merges its files back.
#   tools\sandbox.ps1 -Name net-core                       new sandbox
#   tools\sandbox.ps1 -Name net-core -Merge net,os\net.blood   copies those files or folders back into app\
param([Parameter(Mandatory)][string]$Name, [string[]]$Merge)
$bb = Split-Path $PSScriptRoot
$box = "$bb\.agents\$Name\app"
if ($Merge) {
  foreach ($m in $Merge) {
    $src = Join-Path $box $m
    if (-not (Test-Path $src)) { throw "Nothing at $src" }
    if ((Get-Item $src).PSIsContainer) {
      Get-ChildItem $src -Recurse -File | ForEach-Object {
        $to = Join-Path "$bb\app" $_.FullName.Substring($box.Length + 1)
        New-Item -ItemType Directory -Force (Split-Path $to) | Out-Null
        Copy-Item $_.FullName $to -Force; $to.Substring($bb.Length + 1)
      }
    } else {
      $to = Join-Path "$bb\app" $m
      New-Item -ItemType Directory -Force (Split-Path $to) | Out-Null
      Copy-Item $src $to -Force; $to.Substring($bb.Length + 1)
    }
  }
  return
}
New-Item -ItemType Directory -Force $box | Out-Null
robocopy "$bb\app" $box /E /XD .git /NFL /NDL /NJH /NJS /NP | Out-Null
if ($LASTEXITCODE -ge 8) { throw "robocopy failed with $LASTEXITCODE" }
New-Item -ItemType Directory -Force "$box\.git" | Out-Null
$global:LASTEXITCODE = 0
"Sandbox ready: $box"