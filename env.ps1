# Keeps everything cargo writes in this folder: downloads, build output and temporary files. Optional; dot-source it first:  . .\env.ps1
$env:CARGO_HOME       = "$PSScriptRoot\.cargo-home"
$env:CARGO_TARGET_DIR = "$PSScriptRoot\target"
$env:TEMP             = "$PSScriptRoot\.tmp"
$env:TMP              = "$PSScriptRoot\.tmp"
# Rust writes the paths of source files into the program, for its error messages. Without this, the exe would tell everyone the name of
# your Windows account.
$rust = try { & rustc --print sysroot } catch {}
# Put Microsoft's C runtime into the program. Otherwise the exe wouldn't start on a PC that doesn't have it.
$static = '-Ctarget-feature=+crt-static'
$env:CARGO_ENCODED_RUSTFLAGS = @($(if ($rust) { "--remap-path-prefix=$rust=rust" }), "--remap-path-prefix=$PSScriptRoot=glassbox", $static | Where-Object { $_ }) -join [char]0x1f
New-Item -ItemType Directory -Force $env:TEMP | Out-Null
Set-Location $PSScriptRoot
