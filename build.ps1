<#
.SYNOPSIS
Builds the engine and the programs that load it.

.DESCRIPTION
The build runs the engine, launcher and runtime modules as separate Cargo projects.
The workspace layout isolates their build graphs and output directories; this script
builds them in order and then assembles the matching runtime files.

Building anything out of order leaves a program linking a stale `engine.dll`, which
does not fail loudly — it resolves symbols against different code and misbehaves in
ways that look like bugs in the module. So the engine is always first, and the modules
are copied next to the launcher afterwards.

The modules each build into their own `target`, so they are copied rather than assumed
to be in place. That is also what makes the engine copy matter: a module with no
`engine.dll` beside it cannot be loaded at all.

.PARAMETER Release
Build optimised instead of debug.

.PARAMETER SkipTests
Build without running the test suite.

.EXAMPLE
./build.ps1
./build.ps1 -Release
#>
[CmdletBinding()]
param(
    [switch] $Release,
    [switch] $SkipTests
)

$ErrorActionPreference = 'Stop'

$root = $PSScriptRoot
$cargo = Join-Path $env:USERPROFILE '.cargo\bin\cargo.exe'
$rustc = Join-Path $env:USERPROFILE '.cargo\bin\rustc.exe'
if (-not (Test-Path $cargo)) {
    # Fall back to whatever is on PATH, which is how a CI image usually has it.
    $cargo = 'cargo'
}
if (-not (Test-Path $rustc)) {
    $rustc = 'rustc'
}

$profileName = if ($Release) { 'release' } else { 'debug' }
$releaseFlag = if ($Release) { '--release' } else { @() }
$out = Join-Path $root "crates\launcher\target\$profileName"

function Show-Output {
    param([string] $Directory)

    Write-Host ''
    Write-Host 'Built:' -ForegroundColor Green
    Get-ChildItem -Path $Directory -File -ErrorAction SilentlyContinue |
        Where-Object { $_.Extension -in '.dll', '.exe' } |
        Sort-Object Name |
        ForEach-Object { '  {0,-26} {1,6} KB' -f $_.Name, [math]::Round($_.Length / 1KB) }
}

function Invoke-Cargo {
    param([string] $Directory, [string[]] $Arguments)

    Push-Location $Directory
    try {
        Write-Host "==> cargo $($Arguments -join ' ')" -ForegroundColor DarkGray
        & $cargo @Arguments
        if ($LASTEXITCODE -ne 0) {
            throw "cargo $($Arguments -join ' ') failed in $Directory"
        }
    }
    finally {
        Pop-Location
    }
}

# Windows holds a loaded DLL open, so a running game or editor keeps the file locked
# and the copies below fail. Closing them is friendlier than a bare "cannot overwrite",
# and the game has to be restarted anyway to pick up a new engine.
Get-Process -Name 'real_engine_launcher', 'real_engine_server', 'map_editor', 'frame_stats' `
    -ErrorAction SilentlyContinue |
    Stop-Process -Force -ErrorAction SilentlyContinue

# 1. The engine, first, because everything else links against it.
Invoke-Cargo -Directory $root -Arguments (@('build') + $releaseFlag)

# 2. The launcher and the two runtime modules, each its own workspace root.
Invoke-Cargo -Directory (Join-Path $root 'crates\launcher') -Arguments (@('build') + $releaseFlag)
Invoke-Cargo -Directory (Join-Path $root 'crates\client') -Arguments (@('build') + $releaseFlag)
Invoke-Cargo -Directory (Join-Path $root 'crates\server') -Arguments (@('build') + $releaseFlag)

# 3. Put the three loadable files where the game looks for them.
#
# The engine that ships is the launcher's own build of it, not the one in the root
# target. They are not interchangeable: Cargo compiles a `dylib` dependency with a
# different metadata hash in each workspace, so the launcher imports symbols only the
# copy built alongside it exports. Copying the root build over this one is what makes
# the launcher die at startup with "entry point not found".
$engineBuilt = Join-Path $out 'engine.dll'
New-Item -ItemType Directory -Path $out -Force | Out-Null

# The dynamic `std` that a `dylib` engine drags in, named in every module's import
# table. Cargo leaves it in the toolchain rather than copying it next to the output, so
# without this a module fails to load with error 126 — "the module could not be found" —
# for a DLL that is plainly sitting right there.
#
# This is the price of a `dylib` engine on Windows and the reason it is worth saying
# out loud: the engine is not self-contained, it needs its Rust runtime beside it.
$toolchain = (& $rustc --print sysroot).Trim()
$stdDll = Get-ChildItem -Path (Join-Path $toolchain 'lib\rustlib\x86_64-pc-windows-msvc\lib') `
    -Filter 'std-*.dll' -File -ErrorAction SilentlyContinue |
    Sort-Object LastWriteTime -Descending |
    Select-Object -First 1

foreach ($module in @('client', 'server')) {
    $built = Join-Path $root "crates\$module\target\$profileName\$module.dll"
    if (Test-Path $built) {
        Copy-Item -LiteralPath $built -Destination (Join-Path $out "$module.dll") -Force
    }
    # The engine beside the module as well: the launcher's tests load `client.dll` from
    # the module's own build directory, and it will not load with no engine next to it.
    $beside = Join-Path $root "crates\$module\target\$profileName"
    if ((Test-Path $beside) -and (Test-Path $engineBuilt)) {
        Copy-Item -LiteralPath $engineBuilt -Destination (Join-Path $beside 'engine.dll') -Force
    }
    if ((Test-Path $beside) -and $stdDll) {
        Copy-Item -LiteralPath $stdDll.FullName -Destination (Join-Path $beside $stdDll.Name) -Force
    }
}

# A test binary lives in `deps`; keep the matching modules and engine beside it so
# dynamic loading resolves the same runtime files as the launcher.
$deps = Join-Path $out 'deps'
if (Test-Path $deps) {
    $toDeps = @()
    foreach ($module in @('client', 'server')) {
        $built = Join-Path $root "crates\$module\target\$profileName\$module.dll"
        if (Test-Path $built) {
            $toDeps += ,@($built, (Join-Path $deps "$module.dll"))
        }
    }
    if (Test-Path $engineBuilt) {
        $toDeps += ,@($engineBuilt, (Join-Path $deps 'engine.dll'))
    }
    if ($stdDll) {
        $toDeps += ,@($stdDll.FullName, (Join-Path $deps $stdDll.Name))
    }
    foreach ($pair in $toDeps) {
        # A stale copy can still be mapped by a test binary that has only just
        # exited, and overwriting a mapped image fails. Removing it first lets the
        # copy succeed as soon as the handle is gone.
        Remove-Item -LiteralPath $pair[1] -Force -ErrorAction SilentlyContinue
        Copy-Item -LiteralPath $pair[0] -Destination $pair[1] -Force
    }
}

if ($stdDll) {
    Copy-Item -LiteralPath $stdDll.FullName -Destination (Join-Path $out $stdDll.Name) -Force
}

# 3b. Keep `dist` in step with what was built, if the folder exists.
#
# `dist` is a hand-assembled launch directory and nothing builds it by default, so
# it is easy for its copies to lag behind the sources. A launcher from one day next
# to an engine.dll from another dies at startup with "entry point not found": the
# launcher's import table names generic symbols by metadata hash, and a rebuild
# renames them. Every executable and every loadable module here was built by the
# same workspaces in this run, so the copies agree by construction.
if (Test-Path (Join-Path $root 'dist')) {
    $dist = Join-Path $root 'dist'
    # The Source-style tree keeps the game executable at the root, beside the
    # content directories, and the modules and tools in `bin/`. That is the same
    # layout Source installs use: `hl2.exe` at the top, `engine.dll` in `bin/`.
    $distBin = Join-Path $dist 'bin'
    New-Item -ItemType Directory -Force -Path $distBin | Out-Null
    Copy-Item -LiteralPath (Join-Path $out 'real_engine_launcher.exe') -Destination (Join-Path $dist 'real_engine_launcher.exe') -Force
    # The launcher's import table names `engine.dll` and the dynamic Rust `std`, and
    # Windows resolves an executable's imports beside the executable - it does not
    # look in `bin/`. Keep those two at the root with the game exe; `bin/` keeps its
    # own copies because the tools there load the same engine directly.
    Copy-Item -LiteralPath (Join-Path $out 'engine.dll') -Destination (Join-Path $dist 'engine.dll') -Force
    if ($stdDll) {
        Copy-Item -LiteralPath $stdDll.FullName -Destination (Join-Path $dist $stdDll.Name) -Force
    }
    # A launcher left in `bin/` from an older layout would be a second, stale copy.
    Remove-Item -LiteralPath (Join-Path $distBin 'real_engine_launcher.exe') -ErrorAction SilentlyContinue
    foreach ($name in @(
        'real_engine_server.exe', 'map_editor.exe',
        'network_test.exe', 'frame_stats.exe', 'convert_map.exe', 'engine.dll'
    )) {
        Copy-Item -LiteralPath (Join-Path $out $name) -Destination (Join-Path $distBin $name) -Force
    }
    # Source keeps a mod's game DLLs inside the mod, not in the engine's `bin/`:
    # `tf/bin/client.dll`, `hl2/bin/server.dll`. The launcher searches the active
    # game's `bin` for exactly that reason, so the copies belong here.
    $gameBin = Join-Path $dist 'real_engine\bin'
    New-Item -ItemType Directory -Force -Path $gameBin | Out-Null
    foreach ($module in @('client', 'server')) {
        $built = Join-Path $root "crates\$module\target\$profileName\$module.dll"
        if (Test-Path $built) {
            Copy-Item -LiteralPath $built -Destination (Join-Path $gameBin "$module.dll") -Force
        }
        # An older build may have left one in the engine bin; it would be a stale
        # second copy, and the loader would pick whichever it found first.
        Remove-Item -LiteralPath (Join-Path $distBin "$module.dll") -ErrorAction SilentlyContinue
    }
    # Subsystem DLLs live beside the engine modules. They are loaded by the
    # launcher at startup and are part of the SDK's runtime, not tools.
    foreach ($subsystem in @('physics', 'render')) {
        $built = Join-Path $root "crates\$subsystem\target\$profileName\$subsystem.dll"
        if (Test-Path $built) {
            Copy-Item -LiteralPath $built -Destination (Join-Path $distBin "$subsystem.dll") -Force
        }
    }
    if ($stdDll) {
        Copy-Item -LiteralPath $stdDll.FullName -Destination (Join-Path $distBin $stdDll.Name) -Force
    }
}

if ($SkipTests) {
    Show-Output $out
    return
}

# The test suite checks real map assets. Fail here with an actionable message instead
# of creating a junction to a missing directory and reporting unrelated file errors.
$requiredMaps = @(
    (Join-Path $root 'maps\test_lab.map'),
    (Join-Path $root 'maps\test_lab_vmf.vmf'),
    (Join-Path $root 'maps\test_hall.map')
)
$missingMaps = @($requiredMaps | Where-Object { -not (Test-Path -LiteralPath $_ -PathType Leaf) })
if ($missingMaps.Count -gt 0) {
    $missingList = ($missingMaps | ForEach-Object { '  - ' + $_ }) -join [Environment]::NewLine
    throw "Required test map assets are missing:`n$missingList`nRestore the maps folder or run .\build.ps1 -SkipTests to build without tests."
}

# 4. Tests, from each package's own workspace root.
#
# The test-only package compiles the same engine source as an rlib for the test
# harness, while the runtime package remains configured as a dylib.
Invoke-Cargo -Directory (Join-Path $root 'engine-test') -Arguments (@('test') + $releaseFlag)

# The launcher's tests, single-threaded. The allocation target counts a
# process-wide allocator, and the engine allocates lazily on whichever thread first
# reaches a cold path, which in an optimised build is not always the thread under
# measurement. Nothing else is affected either way.
Write-Host '==> launcher tests (single-threaded, for the allocation counters)' -ForegroundColor DarkGray
$manifest = Join-Path $root 'crates\launcher\Cargo.toml'
# Cargo runs a package's tests with that package's directory as the working
# directory, and one test reads `maps/test_hall.map` by that relative name. A
# junction puts the shared map folder where the test looks without copying it.
$mapsLink = Join-Path $root 'crates\launcher\maps'
$createdLink = -not (Test-Path $mapsLink)
if ($createdLink) {
    New-Item -ItemType Junction -Path $mapsLink -Target (Join-Path $root 'maps') | Out-Null
}
try {
    $testArgs = @('test', '--manifest-path', $manifest) + $releaseFlag + @('--', '--test-threads=1')
    & $cargo @testArgs
    if ($LASTEXITCODE -ne 0) {
        throw 'launcher tests failed'
    }
}
finally {
    if ($createdLink -and (Test-Path $mapsLink)) {
        Remove-Item -LiteralPath $mapsLink -Force -Recurse
    }
}

Invoke-Cargo -Directory (Join-Path $root 'crates\client') -Arguments (@('test') + $releaseFlag)
Invoke-Cargo -Directory (Join-Path $root 'crates\server') -Arguments (@('test') + $releaseFlag)

Show-Output $out
