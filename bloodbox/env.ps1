# Everything Bloodbox builds with, kept in this folder. Dot-source it first:  . .\env.ps1
# Set BLOOD_CC to use another clang, BLOOD_HOME for a Blood 0.0.23 in another folder.
$bb = $PSScriptRoot
foreach ($folder in '.tmp','.cache','out') {
  New-Item -ItemType Directory -Force -Path (Join-Path $bb $folder) | Out-Null
}
$env:BLOOD_CACHE_DIR = "$bb\.cache"          # Blood's stores and compiled objects (default: %LOCALAPPDATA%)
$env:BLOOD_CACHE_MAX_GB = '12'
if (-not $env:BLOOD_JOBS) { $env:BLOOD_JOBS = '4' }   # leave the rest of the PC to its user
# Blood's default needs a processor with AVX2, which not every PC with Windows 11 has. This one is just as fast here, and draws the same.
if (-not $env:BLOOD_CPU) { $env:BLOOD_CPU = 'x86-64-v2' }
$env:TEMP = "$bb\.tmp"; $env:TMP = "$bb\.tmp"

# Blood 0.0.23: the extracted archive in .blood\toolchain, in BLOOD_HOME, or in Downloads, or the one on the PATH.
$bloodBin = "$bb\.blood\toolchain\bin", "$env:BLOOD_HOME\bin", "$env:USERPROFILE\Downloads\blood-0.0.23-windows-x86_64\bin" |
  Where-Object { Test-Path -LiteralPath "$_\blood.exe" } | Select-Object -First 1
if (-not $bloodBin) { $bloodBin = Split-Path (Get-Command blood.exe -ErrorAction SilentlyContinue).Source -ErrorAction SilentlyContinue }
if (-not $bloodBin) { throw 'Blood 0.0.23 was not found. Extract it to bloodbox\.blood\toolchain, or set BLOOD_HOME.' }

if (-not $env:BLOOD_CC) {
  $env:BLOOD_CC = "$env:ProgramFiles\LLVM\bin\clang.exe", (Get-Command clang.exe -ErrorAction SilentlyContinue).Source |
    Where-Object { $_ -and (Test-Path -LiteralPath $_) } | Select-Object -First 1
}
if (-not $env:BLOOD_CC) { throw 'clang was not found. Install LLVM, or set BLOOD_CC.' }

# clang may pick a Visual Studio without the C++ tools by itself, so point it at one that has them.
$programs = ${env:ProgramFiles(x86)}
$vs = & "$programs\Microsoft Visual Studio\Installer\vswhere.exe" -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
$msvc = $vs | ForEach-Object { Get-ChildItem "$_\VC\Tools\MSVC" -Directory -ErrorAction SilentlyContinue } |
  Where-Object { Test-Path "$($_.FullName)\lib\x64\msvcrt.lib" } | Sort-Object { [version]$_.Name } | Select-Object -Last 1
$kits = (Get-ItemProperty 'HKLM:\SOFTWARE\WOW6432Node\Microsoft\Windows Kits\Installed Roots' -ErrorAction SilentlyContinue).KitsRoot10
$kits = if ($kits) { $kits.TrimEnd('\') } else { "$programs\Windows Kits\10" }
$sdk = Get-ChildItem "$kits\Lib" -Directory -ErrorAction SilentlyContinue |
  Where-Object { Test-Path "$($_.FullName)\um\x64\user32.lib" } | Sort-Object { [version]$_.Name } | Select-Object -Last 1
if (-not $msvc -or -not $sdk) { throw 'Visual Studio C++ tools (x64) or the Windows SDK were not found.' }
$env:VCToolsInstallDir = "$($msvc.FullName)\"
$env:WindowsSdkDir = "$kits\"
$env:UniversalCRTSdkDir = "$kits\"
$env:WindowsSDKVersion = "$($sdk.Name)\"
$env:LIB = "$($msvc.FullName)\lib\x64;$($sdk.FullName)\ucrt\x64;$($sdk.FullName)\um\x64"
$env:INCLUDE = "$($msvc.FullName)\include;" + (('ucrt', 'shared', 'um', 'winrt' | ForEach-Object { "$kits\Include\$($sdk.Name)\$_" }) -join ';')

# Blood refuses a cache inside the checkout it builds. An empty .git folder makes app\ its own checkout (Git ignores it).
if (-not (Test-Path "$bb\app\.git")) { New-Item -ItemType Directory -Force "$bb\app\.git" | Out-Null }

# The linker reads this: put the part of Microsoft's C runtime that Windows doesn't bring along into the program, so that it starts on
# every PC. The rest (ucrt) belongs to Windows.
$env:LINK = 'libvcruntime.lib'

$env:PATH = "$bloodBin;$(Split-Path $env:BLOOD_CC);$env:PATH"
Set-Location $bb
