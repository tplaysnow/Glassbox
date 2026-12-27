# Builds the reference: today's Glassbox with a made-up PC and a clock that tools\side.py sets, so that every run gives the same pictures.
#   build.ps1          copies ..\..\src to build\, adds lab\ and hooks.patch, and builds build\target\lab\glassbox.exe
#   build.ps1 -Save    writes lab\ and hooks.patch again from build\, after you changed them there
# If hooks.patch no longer fits because Glassbox has changed: put the refused parts (build\**\*.rej) in by hand, then use -Save.
param([switch]$Save)
$ErrorActionPreference = 'Stop'
$here = $PSScriptRoot; $repo = Split-Path (Split-Path $here); $build = Join-Path $here 'build'
$top = 'Cargo.toml', 'Cargo.lock', 'build.rs'
$old = Get-Location
$env:GIT_CEILING_DIRECTORIES = $here -replace '\\', '/'   # the patch's paths start at build\, not at the repository
try {
    if ($Save) {
        # a\ is Glassbox as it is, b\ the reference; the names give the patch its paths.
        $work = Join-Path $here 'build\diff'
        if (Test-Path $work) { Remove-Item $work -Recurse -Force }
        foreach ($side in @('a', $repo), @('b', $build)) {
            $to = New-Item -ItemType Directory -Force (Join-Path $work $side[0])
            foreach ($f in $top) { Copy-Item (Join-Path $side[1] $f) $to }
            Copy-Item (Join-Path $side[1] 'src') $to -Recurse
        }
        Remove-Item (Join-Path $work 'b\src\lab') -Recurse -Force
        Set-Location $work
        cmd /c "git -c core.autocrlf=false -c core.safecrlf=false diff --no-index --no-prefix --no-color -U2 --output=..\..\hooks.patch a b"
        if ($LASTEXITCODE -gt 1) { throw 'git could not write hooks.patch' }
        Set-Location $here
        Remove-Item $work -Recurse -Force
        Remove-Item (Join-Path $here 'lab') -Recurse -Force
        Copy-Item (Join-Path $build 'src\lab') (Join-Path $here 'lab') -Recurse
        'Saved lab\ and hooks.patch.'
        return
    }
    New-Item -ItemType Directory -Force $build | Out-Null
    if (Test-Path "$build\src") { Remove-Item "$build\src" -Recurse -Force }
    foreach ($f in $top) { Copy-Item (Join-Path $repo $f) $build -Force }
    Copy-Item (Join-Path $repo 'src') $build -Recurse
    Copy-Item (Join-Path $here 'lab') "$build\src\lab" -Recurse
    Set-Location $build
    cmd /c "git apply -p1 --reject --whitespace=nowarn ..\hooks.patch 2>&1"
    if ($LASTEXITCODE) { throw 'hooks.patch no longer fits: see the .rej files in reference\build' }
    . (Join-Path $repo 'env.ps1')
    $env:CARGO_TARGET_DIR = "$build\target"
    Set-Location $build
    cmd /c "cargo build --profile lab --locked 2>&1"
    if ($LASTEXITCODE) { throw 'The reference did not build' }
    "Built $build\target\lab\glassbox.exe"
} finally { Set-Location $old }
